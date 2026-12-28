//! A configuração do SSO (OIDC) de uma organização.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Como se lê. O segredo não está aqui: só se sabe se existe.
#[derive(Debug, Clone)]
pub struct SsoSettings {
    pub org_id: Uuid,
    pub issuer_url: String,
    pub client_id: String,
    pub enforce_sso: bool,
    pub has_client_secret: bool,
}

/// O que se grava. `sealed_secret` já vem cifrado; `None` mantém o que houver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsoChange {
    pub issuer_url: String,
    pub client_id: String,
    pub enforce_sso: bool,
    pub sealed_secret: Option<String>,
}

fn invalid(message: &str) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

/// `issuer_url` e `client_id` sem espaços à volta; o emissor só por HTTPS.
pub fn validate<'a>(
    issuer_url: &'a str,
    client_id: &'a str,
) -> Result<(&'a str, &'a str), DomainError> {
    let (issuer_url, client_id) = (issuer_url.trim(), client_id.trim());
    if issuer_url.is_empty() || client_id.is_empty() {
        return Err(invalid("issuer_url e client_id são obrigatórios"));
    }
    if !issuer_url.starts_with("https://") {
        return Err(invalid("issuer_url deve começar por https://"));
    }
    Ok((issuer_url, client_id))
}

#[async_trait]
pub trait SsoSettingsRepository: Send + Sync {
    async fn find(&self, org_id: Uuid) -> Result<Option<SsoSettings>, DomainError>;
    async fn save(&self, org_id: Uuid, change: &SsoChange) -> Result<(), DomainError>;
    /// `false` = não havia.
    async fn delete(&self, org_id: Uuid) -> Result<bool, DomainError>;
}

/// O que o servidor garante antes de gravar.
#[async_trait]
pub trait SsoSafeguards: Send + Sync {
    /// O servidor vai buscar a descoberta OIDC a este URL: um endereço interno
    /// recusa-se já ao gravar (SSRF).
    async fn check_issuer(&self, url: &str) -> Result<(), DomainError>;
    /// Cifra o segredo desta organização. Sem chaves configuradas, recusa.
    fn seal(&self, org_id: Uuid, secret: &str) -> Result<String, DomainError>;
}
