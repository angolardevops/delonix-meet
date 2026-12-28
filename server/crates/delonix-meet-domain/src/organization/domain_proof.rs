//! A prova, por um registo DNS TXT, de que uma organização controla o domínio
//! de email que diz ser dela.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// `_delonix-challenge.<domínio>`: o prefixo `_` é o das provas deste género
/// (`_acme-challenge`) e não colide com um registo a sério do cliente.
const RECORD_PREFIX: &str = "_delonix-challenge";

/// O estado da prova. `domain` pode vir vazio, e `token` só existe depois de
/// alguém o pedir.
#[derive(Debug, Clone)]
pub struct Claim {
    pub domain: String,
    pub token: Option<String>,
    pub verified_at: Option<DateTime<Utc>>,
}

#[must_use]
pub fn record_name(domain: &str) -> String {
    format!("{RECORD_PREFIX}.{domain}")
}

#[must_use]
pub fn expected_value(token: &str) -> String {
    format!("delonix-domain-verification={token}")
}

#[must_use]
pub fn no_domain() -> DomainError {
    DomainError::precondition(
        "org.no_email_domain",
        "esta organização ainda não tem domínio de email -- regista-te ou \
         converte a conta com um email desse domínio primeiro",
    )
}

#[async_trait]
pub trait ClaimRepository: Send + Sync {
    async fn find(&self, org_id: Uuid) -> Result<Option<Claim>, DomainError>;
    async fn save_token(&self, org_id: Uuid, token: &str) -> Result<(), DomainError>;
    async fn mark_verified(&self, org_id: Uuid) -> Result<(), DomainError>;
}

#[async_trait]
pub trait TxtLookup: Send + Sync {
    /// O registo TXT `name` tem o valor `expected`? Não o encontrar é `false`,
    /// que é o estado normal de quem ainda não o publicou.
    async fn publishes(&self, name: &str, expected: &str) -> Result<bool, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_name_has_the_challenge_prefix() {
        assert_eq!(record_name("empresa.ao"), "_delonix-challenge.empresa.ao");
    }

    #[test]
    fn expected_value_embeds_the_token() {
        assert_eq!(
            expected_value("abc123"),
            "delonix-domain-verification=abc123"
        );
    }
}
