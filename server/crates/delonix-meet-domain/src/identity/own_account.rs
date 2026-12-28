//! Os dados da própria conta, e as pessoas que ela alcança.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{DomainError, ErrorKind};
use uuid::Uuid;

use super::profile::FIELD_MANAGED_BY_ODOO;

pub use super::api_key::RepositoryError;

const MAX_USERNAME_BYTES: usize = 40;
const MIN_SEARCH_BYTES: usize = 2;

#[derive(Debug, Clone)]
pub struct PublicAccount {
    pub id: Uuid,
    pub email: String,
    pub username: String,
    pub created_at: DateTime<Utc>,
    pub locale: String,
}

pub fn validate_username(raw: &str) -> Result<&str, DomainError> {
    let username = raw.trim();
    if username.is_empty() || username.len() > MAX_USERNAME_BYTES {
        return Err(DomainError::invalid(
            "invalid_argument",
            "username deve ter 1-40 caracteres",
        ));
    }
    Ok(username)
}

/// Um hash local numa conta do Odoo seria sobrescrito no próximo login, e até lá
/// abria a conta com uma palavra-passe que o Odoo não conhece.
pub fn ensure_local_password(external: bool) -> Result<(), DomainError> {
    if !external {
        return Ok(());
    }
    Err(DomainError::conflict(
        FIELD_MANAGED_BY_ODOO,
        "a password desta conta é a do Odoo: altere-a no Odoo",
    ))
}

/// O termo a procurar; curto demais não procura nada.
#[must_use]
pub fn search_term(raw: &str) -> Option<String> {
    let term = raw.trim();
    (term.len() >= MIN_SEARCH_BYTES).then(|| term.to_lowercase())
}

#[must_use]
pub fn not_found() -> DomainError {
    DomainError::new(ErrorKind::NotFound, "not_found", "not found")
}

#[async_trait]
pub trait OwnAccountRepository: Send + Sync {
    async fn find(&self, user_id: Uuid) -> Result<Option<PublicAccount>, RepositoryError>;
    async fn set_username(&self, user_id: Uuid, username: &str) -> Result<(), RepositoryError>;
    async fn set_password_hash(&self, user_id: Uuid, hash: &str) -> Result<(), RepositoryError>;
    async fn set_locale(&self, user_id: Uuid, locale: &str) -> Result<(), RepositoryError>;
}

/// O que a mudança da palavra-passe pergunta às sessões e às provas.
#[async_trait]
pub trait PasswordChange: Send + Sync {
    async fn is_external(&self, user_id: Uuid) -> Result<bool, DomainError>;
    async fn prove(&self, user_id: Uuid, current: &str) -> Result<(), DomainError>;
    async fn end_other_sessions(
        &self,
        user_id: Uuid,
        keep: Option<Uuid>,
    ) -> Result<u64, DomainError>;
}

/// Pessoas que partilham uma organização ACTIVA com quem pesquisa. Nunca
/// alcança o directório de outra empresa.
#[async_trait]
pub trait Colleagues: Send + Sync {
    async fn search(&self, user_id: Uuid, term: &str) -> Result<Vec<PublicAccount>, DomainError>;
}
