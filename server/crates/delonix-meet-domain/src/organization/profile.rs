//! Uma organização vista por quem lhe pertence, e as definições que o
//! administrador muda.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::structure::validate_name;

/// Travão ao abuso: ninguém cria organizações sem limite.
const MAX_CREATED: i64 = 20;
const MAX_RETENTION_DAYS: i32 = 3650;
const MAX_DOMAIN_BYTES: usize = 253;

#[derive(Debug, Clone)]
pub struct Organization {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
}

/// A organização com o papel de quem pede.
#[derive(Debug, Clone)]
pub struct Profile {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub role: String,
    pub member_count: i64,
    pub domain: String,
    pub retention_days: i32,
    pub chat_retention_days: Option<i32>,
    pub max_groups: Option<i32>,
    pub max_rooms: Option<i32>,
    pub max_meetings: Option<i32>,
    pub role_id: Uuid,
    pub role_name: String,
    pub role_key: Option<String>,
    pub owner_missing: bool,
    pub sms_send_policy: String,
    pub allow_web_speech: bool,
}

/// O que fica gravado. `None` nas duas últimas mantém o valor actual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub domain: String,
    pub retention_days: i32,
    pub chat_retention_days: Option<i32>,
    pub require_mfa: Option<bool>,
    pub allow_web_speech: Option<bool>,
}

impl Settings {
    /// Deixa o domínio sem esquema nem barra final, em minúsculas, e a
    /// retenção dentro dos limites. Uma retenção do chat fora deles conta como
    /// omissa, em vez de recusar o pedido inteiro por um campo opcional (G9).
    pub fn normalized(mut self) -> Result<Self, DomainError> {
        let domain = self.domain.trim();
        let domain = domain
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_lowercase();
        if domain.len() > MAX_DOMAIN_BYTES || domain.contains(' ') {
            return Err(DomainError::invalid("invalid_argument", "domínio inválido"));
        }
        self.domain = domain;
        self.retention_days = self.retention_days.clamp(0, MAX_RETENTION_DAYS);
        self.chat_retention_days = self
            .chat_retention_days
            .filter(|n| (0..=MAX_RETENTION_DAYS).contains(n));
        Ok(self)
    }

    /// Os registos de auditoria com nome próprio: exigir o segundo factor e
    /// deixar sair o áudio para fora são decisões que não se escondem num
    /// «definições alteradas».
    #[must_use]
    pub fn named_decisions(&self) -> Vec<&'static str> {
        let speech = self.allow_web_speech.map(|on| match on {
            true => "org.web_speech_allowed",
            false => "org.web_speech_forbidden",
        });
        let mfa = self.require_mfa.map(|on| match on {
            true => "org.require_mfa_enabled",
            false => "org.require_mfa_disabled",
        });
        speech.into_iter().chain(mfa).collect()
    }
}

/// Tenancy `single` (ADR-0006 §2): a instalação tem UMA organização, criada
/// pelo primeiro registo.
#[must_use]
pub fn single_tenancy() -> DomainError {
    DomainError::precondition(
        "organization.single_tenancy",
        "esta instalação tem uma só organização",
    )
}

pub fn new_name(raw: &str) -> Result<&str, DomainError> {
    validate_name(raw, "da organização")
}

pub fn ensure_can_create(created: i64) -> Result<(), DomainError> {
    if created >= MAX_CREATED {
        return Err(DomainError::conflict(
            "conflict",
            "limite de organizações por utilizador atingido",
        ));
    }
    Ok(())
}

#[async_trait]
pub trait ProfileRepository: Send + Sync {
    /// As organizações de que `user_id` é membro ACTIVO; com `org_id`, só essa.
    async fn of(&self, user_id: Uuid, org_id: Option<Uuid>) -> Result<Vec<Profile>, DomainError>;
    async fn created_by(&self, user_id: Uuid) -> Result<i64, DomainError>;
    /// Cria-a com quem cria como administrador.
    async fn create(&self, user_id: Uuid, name: &str) -> Result<Organization, DomainError>;
    /// Aplica `registration::upgrade_to_company` com o domínio do email de quem
    /// converte, uma conversão de cada vez. Devolve o domínio.
    async fn convert(&self, org_id: Uuid, by: Uuid, name: &str) -> Result<String, DomainError>;
    async fn save_settings(&self, org_id: Uuid, settings: &Settings) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(domain: &str, retention_days: i32, chat: Option<i32>) -> Settings {
        Settings {
            domain: domain.into(),
            retention_days,
            chat_retention_days: chat,
            require_mfa: None,
            allow_web_speech: None,
        }
    }

    #[test]
    fn settings_are_normalized_before_they_are_saved() {
        let got = settings(" https://Meet.Acme.com/ ", 9999, Some(-1)).normalized();
        assert_eq!(got.unwrap(), settings("meet.acme.com", 3650, None));
        assert!(settings("meet acme", 0, None).normalized().is_err());
        assert!(settings(&"a".repeat(254), 0, None).normalized().is_err());
    }

    #[test]
    fn the_sensitive_decisions_are_audited_by_name() {
        let mut s = settings("", 0, None);
        assert!(s.named_decisions().is_empty());
        s.allow_web_speech = Some(false);
        s.require_mfa = Some(true);
        let names = ["org.web_speech_forbidden", "org.require_mfa_enabled"];
        assert_eq!(s.named_decisions(), names);
    }
}
