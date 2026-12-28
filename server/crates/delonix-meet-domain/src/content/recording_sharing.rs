//! Mostrar uma gravação a outrem: partilhas com pessoas e o link público.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::recording::{require_file, ProcessingFacts};

/// Uma gravação que a pessoa pode mostrar a outrem.
#[derive(Debug, Clone)]
pub struct Showable {
    pub status: String,
}

impl Showable {
    /// A compor ou falhada não há o que mostrar.
    pub fn ensure_file(&self) -> Result<(), DomainError> {
        require_file(ProcessingFacts {
            status: &self.status,
            ..Default::default()
        })
    }
}

pub fn ensure_someone_else(target: Uuid, me: Uuid) -> Result<(), DomainError> {
    match target == me {
        true => Err(DomainError::invalid(
            "invalid_argument",
            "cannot share with yourself",
        )),
        false => Ok(()),
    }
}

#[derive(Debug, Clone)]
pub struct Person {
    pub id: Uuid,
    pub email: String,
    pub username: String,
    pub created_at: DateTime<Utc>,
    pub locale: String,
}

/// O link público, sem o hash da palavra-passe.
#[derive(Debug, Clone)]
pub struct PublicLink {
    pub id: Uuid,
    pub recording_id: Uuid,
    pub token: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewLink {
    pub recording_id: Uuid,
    pub token: String,
    pub password_hash: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_by: Uuid,
}

#[async_trait]
pub trait ShowingGate: Send + Sync {
    /// O dono activo, ou quem tem `recordings.publish` sobre um colega. Quem
    /// não vê a gravação recebe «não encontrada»; quem só a vê, a recusa.
    async fn showable(&self, recording_id: Uuid, user_id: Uuid) -> Result<Showable, DomainError>;
}

/// Guardar a palavra-passe de um link.
pub trait LinkPasswords: Send + Sync {
    fn hash(&self, password: &str) -> Result<String, DomainError>;
}

/// **Não autoriza nada**: é de quem chama, com [`ShowingGate`].
#[async_trait]
pub trait SharingRepository: Send + Sync {
    async fn person(&self, user_id: Uuid) -> Result<Option<Person>, DomainError>;
    /// Por nome.
    async fn shared_with(&self, recording_id: Uuid) -> Result<Vec<Person>, DomainError>;
    /// `false` = já estava partilhada.
    async fn share(&self, recording_id: Uuid, with: Uuid, by: Uuid) -> Result<bool, DomainError>;
    /// `false` = não estava.
    async fn unshare(&self, recording_id: Uuid, with: Uuid) -> Result<bool, DomainError>;
    async fn link(&self, recording_id: Uuid) -> Result<Option<PublicLink>, DomainError>;
    /// Uma gravação tem UM link: o anterior deixa de funcionar.
    async fn replace_link(&self, new: &NewLink) -> Result<PublicLink, DomainError>;
    /// `false` = não havia.
    async fn revoke_link(&self, recording_id: Uuid) -> Result<bool, DomainError>;
}
