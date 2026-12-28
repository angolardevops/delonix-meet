//! Quem pode entrar numa organização, e por quanto tempo.

use std::collections::BTreeSet;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub use crate::identity::api_key::RepositoryError;

const MAX_DOMAINS: usize = 50;
const MAX_DOMAIN_LEN: usize = 253;
/// Um ano.
const MAX_GUEST_HOURS: i32 = 8760;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRules {
    pub create_account_on_first_login: bool,
    pub approved_domains: Vec<String>,
    pub suspend_on_odoo_exit: bool,
    pub external_guest_ttl_hours: i32,
    pub updated_at: Option<DateTime<Utc>>,
}

/// As regras de quem ainda não escolheu nenhumas.
impl Default for EntryRules {
    fn default() -> Self {
        Self {
            create_account_on_first_login: true,
            approved_domains: Vec::new(),
            suspend_on_odoo_exit: false,
            external_guest_ttl_hours: 24,
            updated_at: None,
        }
    }
}

pub fn validate_guest_hours(hours: i32) -> Result<(), DomainError> {
    if (1..=MAX_GUEST_HOURS).contains(&hours) {
        return Ok(());
    }
    Err(DomainError::invalid(
        "entry_rules.invalid_ttl",
        "external_guest_ttl_hours é 1–8760",
    )
    .with_field("external_guest_ttl_hours", "1–8760"))
}

/// Domínios sem repetições, em minúsculas e por ordem.
pub fn approved_domains(raw: &[String]) -> Result<Vec<String>, DomainError> {
    let label = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let mut domains = BTreeSet::new();
    for d in raw {
        let d = d.trim().trim_start_matches('@').to_lowercase();
        if d.len() > MAX_DOMAIN_LEN || !d.contains('.') || !d.split('.').all(label) {
            return Err(DomainError::invalid(
                "entry_rules.invalid_domain",
                format!("domínio inválido: {d}"),
            )
            .with_field("approved_domains", "domínios como empresa.co.ao"));
        }
        domains.insert(d);
    }
    if domains.len() > MAX_DOMAINS {
        return Err(
            DomainError::invalid("entry_rules.invalid_domain", "no máximo 50 domínios")
                .with_field("approved_domains", "≤ 50"),
        );
    }
    Ok(domains.into_iter().collect())
}

/// O correio pode ser convidado como pessoa da org (não externa)?
#[must_use]
pub fn domain_allowed(email: &str, approved: &[String], org_domain: &str) -> bool {
    let domain = email.rsplit('@').next().unwrap_or("").to_lowercase();
    if approved.is_empty() && org_domain.is_empty() {
        return true;
    }
    approved.iter().any(|d| d.eq_ignore_ascii_case(&domain))
        || (!org_domain.is_empty() && org_domain == domain)
}

#[async_trait]
pub trait EntryRulesRepository: Send + Sync {
    /// As gravadas, ou as de omissão.
    async fn load(&self, org_id: Uuid) -> Result<EntryRules, RepositoryError>;
    async fn save(&self, org_id: Uuid, by: Uuid, rules: &EntryRules)
        -> Result<(), RepositoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_rule() {
        assert!(
            domain_allowed("a@x.ao", &[], ""),
            "sem regra: qualquer domínio"
        );
        assert!(domain_allowed("a@x.ao", &[], "x.ao"));
        assert!(!domain_allowed("a@y.ao", &[], "x.ao"));
        assert!(domain_allowed("a@y.ao", &["y.ao".into()], "x.ao"));
        assert!(!domain_allowed("a@z.ao", &["y.ao".into()], ""));
    }

    #[test]
    fn domains_are_cleaned_and_checked() {
        let raw = |d: &[&str]| d.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let ok = approved_domains(&raw(&[" @Kaeso.AO", "b.co", "kaeso.ao"])).unwrap();
        assert_eq!(ok, ["b.co", "kaeso.ao"]);
        for bad in ["kaeso", "a..ao", "a b.ao", ""] {
            assert!(approved_domains(&raw(&[bad])).is_err(), "{bad}");
        }
        let many: Vec<String> = (0..51).map(|i| format!("d{i}.ao")).collect();
        assert!(approved_domains(&many).is_err());
        assert!(approved_domains(&many[..50]).is_ok());
    }

    #[test]
    fn a_guest_stays_between_an_hour_and_a_year() {
        assert!(validate_guest_hours(1).is_ok() && validate_guest_hours(8760).is_ok());
        assert!(validate_guest_hours(0).is_err() && validate_guest_hours(8761).is_err());
    }
}
