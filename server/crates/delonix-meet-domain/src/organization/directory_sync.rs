//! O directório da empresa escreve os membros (é o que o SCIM fala).
//!
//! Diz quem PERTENCE; não muda papéis nem o endereço de uma conta.

use async_trait::async_trait;
use delonix_meet_core::{crypto, DomainError, ErrorKind};
use uuid::Uuid;

pub use crate::identity::api_key::RepositoryError;
use crate::identity::validation;

/// Prefixo do token desta superfície: um token emitido para outra não a abre
/// (R142).
pub const TOKEN_PREFIX: &str = "dlxs_";
const VISIBLE_PREFIX: usize = 12;
const MAX_NAME: usize = 80;

/// Quem age quando é o directório, e não uma pessoa.
pub const DIRECTORY_ACTOR: Uuid = Uuid::nil();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedMember {
    pub id: Uuid,
    pub email: String,
    pub username: String,
    pub external_id: Option<String>,
    /// A pertença NESTA organização está activa.
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct Enrolment {
    pub org_id: Uuid,
    pub email: String,
    pub name: String,
    pub external_id: Option<String>,
}

pub struct SyncToken {
    pub token: String,
    pub hash: String,
    pub prefix: String,
}

impl SyncToken {
    #[must_use]
    pub fn generate() -> Self {
        let token = crypto::prefixed_token(TOKEN_PREFIX);
        Self {
            hash: crypto::sha256_hex(&token),
            prefix: token.chars().take(VISIBLE_PREFIX).collect(),
            token,
        }
    }
}

/// O hash de um token desta superfície; `None` se for de outra.
#[must_use]
pub fn token_hash(raw: &str) -> Option<String> {
    raw.starts_with(TOKEN_PREFIX)
        .then(|| crypto::sha256_hex(raw))
}

pub fn validate_email(raw: &str) -> Result<String, DomainError> {
    let email = validation::normalize_email(raw);
    validation::validate_email(&email)
        .map_err(|m| DomainError::invalid("directory_sync.invalid_email", m))?;
    Ok(email)
}

/// O nome a gravar; vazio não muda nada.
#[must_use]
pub fn clean_name(raw: &str) -> Option<String> {
    let name: String = raw.trim().chars().take(MAX_NAME).collect();
    (!name.is_empty()).then_some(name)
}

/// Saber o endereço de alguém não o traz para dentro (R142).
#[must_use]
pub fn foreign_account() -> DomainError {
    DomainError::conflict(
        "directory_sync.foreign_account",
        "existe uma conta com este endereço que não pertence a esta organização",
    )
}

#[must_use]
pub fn not_found() -> DomainError {
    DomainError::not_found("directory_sync.member_not_found")
}

/// Uma recusa de regra ao readmitir (tecto de lugares, saída de outra
/// autoridade) explica-se; uma avaria não.
#[must_use]
pub fn readmission_refused(e: DomainError) -> DomainError {
    if e.kind == ErrorKind::Internal {
        return e;
    }
    DomainError::conflict(
        "directory_sync.readmission_refused",
        "não foi possível readmitir: a saída não foi feita por este directório, ou a organização está no limite de lugares",
    )
}

/// A pertença, vista pelo directório. As regras vivem em quem a implementa.
#[async_trait]
pub trait SyncedMembership: Send + Sync {
    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<SyncedMember>, DomainError>;
    async fn page(
        &self,
        org_id: Uuid,
        email: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<SyncedMember>, DomainError>;
    /// Conta o mesmo conjunto que o `page` alcança, sem página.
    async fn total(&self, org_id: Uuid, email: Option<&str>) -> Result<i64, DomainError>;
    /// Cria a conta e a pertença, ou adopta quem já é desta organização. Uma
    /// conta de fora é [`foreign_account`].
    async fn enrol(&self, member: &Enrolment) -> Result<Uuid, DomainError>;
    /// `false`: já estava suspenso.
    async fn suspend(&self, org_id: Uuid, id: Uuid) -> Result<bool, DomainError>;
    /// Só desfaz uma saída que este directório fez. `false`: já estava activo.
    async fn readmit(&self, org_id: Uuid, id: Uuid) -> Result<bool, DomainError>;
}

#[async_trait]
pub trait DirectorySyncRepository: Send + Sync {
    /// A organização do token, se a sincronização estiver ligada. Regista que o
    /// directório falou.
    async fn organization_of(&self, token_hash: &str) -> Result<Option<Uuid>, RepositoryError>;
    /// Troca o token e LIGA a superfície: um token numa organização desligada
    /// nunca autenticava.
    async fn store_token(&self, org_id: Uuid, token: &SyncToken) -> Result<(), RepositoryError>;
    async fn rename(&self, user_id: Uuid, name: &str) -> Result<(), RepositoryError>;
}

#[async_trait]
pub trait SessionEnder: Send + Sync {
    async fn end_all(&self, user_id: Uuid);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_of_another_surface_does_not_open_this_one() {
        let own = SyncToken::generate();
        assert_eq!(token_hash(&own.token), Some(own.hash));
        assert_eq!(own.prefix.len(), 12);
        for other in ["dlx_abc", "dlxo_abc", ""] {
            assert!(token_hash(other).is_none());
        }
    }

    #[test]
    fn a_failure_is_not_told_as_a_refusal() {
        let down = readmission_refused(DomainError::internal("sem ligação"));
        assert_eq!(down.kind, ErrorKind::Internal);
        let full = DomainError::precondition("seats.limit_reached", "sem lugares");
        assert_eq!(readmission_refused(full).kind, ErrorKind::Conflict);
    }
}
