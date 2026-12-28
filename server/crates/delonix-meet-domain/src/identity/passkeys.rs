//! Chaves de acesso (WebAuthn) como segundo factor (ADR-0011): limites, nome e
//! portos. A criptografia é de uma biblioteca, atrás do porto
//! [`Authenticator`]; as credenciais e o estado das cerimónias passam por aqui
//! como JSON opaco.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use serde_json::Value;
use uuid::Uuid;

pub use super::api_key::RepositoryError;

pub const CEREMONY_TTL_SECS: i64 = 5 * 60;
pub const NAME_MAX: usize = 60;
/// Tecto de chaves por conta (a lista vai inteira no desafio de login).
pub const MAX_PASSKEYS: i64 = 20;

/// O nome, sem espaços à volta, se servir para a pessoa reconhecer a chave.
pub fn validate_name(name: &str) -> Result<&str, DomainError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX || name.chars().any(|c| c.is_control()) {
        return Err(DomainError::invalid(
            "passkeys.invalid_name",
            format!("o nome da chave tem de ter 1-{NAME_MAX} caracteres"),
        ));
    }
    Ok(name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passkey {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

/// A credencial tal como a biblioteca a entende.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredCredential {
    pub id: Uuid,
    pub credential: Value,
}

#[derive(Clone, Debug)]
pub struct NewPasskey {
    pub user_id: Uuid,
    pub credential_id: String,
    pub credential: Value,
    pub name: String,
}

/// Como a conta aparece no autenticador da pessoa.
#[derive(Clone, Debug)]
pub struct AccountLabel {
    pub email: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CeremonyKind {
    Registration,
    Authentication,
}

impl CeremonyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Registration => "registration",
            Self::Authentication => "authentication",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InsertError {
    #[error("credencial já registada")]
    AlreadyRegistered,
    #[error(transparent)]
    Repository(#[from] RepositoryError),
}

#[async_trait]
pub trait PasskeyRepository: Send + Sync {
    async fn list(&self, user_id: Uuid) -> Result<Vec<Passkey>, RepositoryError>;
    async fn find(&self, user_id: Uuid, id: Uuid) -> Result<Option<Passkey>, RepositoryError>;
    async fn credentials(&self, user_id: Uuid) -> Result<Vec<StoredCredential>, RepositoryError>;
    async fn account_label(&self, user_id: Uuid) -> Result<Option<AccountLabel>, RepositoryError>;
    async fn insert(&self, new: &NewPasskey) -> Result<Passkey, InsertError>;
    async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<(), RepositoryError>;
    /// Grava a credencial como ficou depois de responder (o contador avança).
    async fn record_use(
        &self,
        user_id: Uuid,
        credential: &StoredCredential,
    ) -> Result<(), RepositoryError>;

    /// Devolve o id e até quando vale.
    async fn save_ceremony(
        &self,
        user_id: Uuid,
        kind: CeremonyKind,
        state: Value,
    ) -> Result<(Uuid, DateTime<Utc>), RepositoryError>;
    /// Consome a cerimónia, UMA vez só. Uma cerimónia de outra pessoa, de outro
    /// tipo ou vencida é o mesmo que inexistente.
    async fn take_ceremony(
        &self,
        id: Uuid,
        user_id: Uuid,
        kind: CeremonyKind,
    ) -> Result<Option<Value>, RepositoryError>;
}

/// O começo de uma cerimónia: o que vai para o browser, e o que fica cá.
#[derive(Clone, Debug)]
pub struct Challenge {
    pub options: Value,
    pub state: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthenticatorError {
    /// O que veio do browser nem tem a forma de uma credencial.
    #[error("credencial ilegível: {0}")]
    Malformed(String),
    /// A assinatura, a origem ou o desafio não batem.
    #[error("credencial recusada: {0}")]
    Refused(String),
    #[error("avaria: {0}")]
    Broken(String),
}

/// A criptografia do WebAuthn.
pub trait Authenticator: Send + Sync {
    fn start_registration(
        &self,
        user_id: Uuid,
        account: &AccountLabel,
        existing: &[StoredCredential],
    ) -> Result<Challenge, AuthenticatorError>;
    /// Devolve o id público da credencial e a credencial a gravar.
    fn verify_registration(
        &self,
        state: Value,
        response: Value,
    ) -> Result<(String, Value), AuthenticatorError>;
    fn start_authentication(
        &self,
        existing: &[StoredCredential],
    ) -> Result<Challenge, AuthenticatorError>;
    /// Devolve as credenciais que responderam, já com o contador novo.
    fn verify_authentication(
        &self,
        state: Value,
        response: Value,
        existing: &[StoredCredential],
    ) -> Result<Vec<StoredCredential>, AuthenticatorError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_trimmed_short_and_printable() {
        assert_eq!(validate_name("  Telemóvel ").unwrap(), "Telemóvel");
        assert!(validate_name(&"é".repeat(NAME_MAX)).is_ok());
        for bad in ["", "   ", "a\u{7}b", &"a".repeat(NAME_MAX + 1)] {
            assert_eq!(
                validate_name(bad).unwrap_err().code,
                "passkeys.invalid_name"
            );
        }
    }
}
