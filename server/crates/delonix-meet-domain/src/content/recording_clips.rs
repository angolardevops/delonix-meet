//! Os recortes de uma gravação: o que se guarda de cada um, e os portos. Os
//! limites e a política de tentativas vivem em [`super::clip`].

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::clip::{ensure_downloadable, Request, Status};

#[derive(Debug, Clone)]
pub struct Clip {
    pub id: Uuid,
    pub recording_id: Uuid,
    pub created_by: Uuid,
    pub kind: String,
    pub label: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub focus: String,
    pub captions_lang: Option<String>,
    pub status: String,
    pub progress: f64,
    pub attempts: i32,
    pub size_bytes: Option<i64>,
    pub duration_ms: Option<i64>,
    pub error_code: Option<String>,
    pub created_at: DateTime<Utc>,
    pub ready_at: Option<DateTime<Utc>>,
}

impl Clip {
    pub fn ensure_downloadable(&self) -> Result<(), DomainError> {
        let status = Status::parse(&self.status).ok_or_else(|| {
            DomainError::internal(format!("estado de recorte desconhecido: {}", self.status))
        })?;
        ensure_downloadable(status)
    }
}

/// A posição na lista: criação, id.
pub type ClipPosition = (DateTime<Utc>, Uuid);

/// **Não autoriza nada**: é de quem chama.
#[async_trait]
pub trait ClipRepository: Send + Sync {
    /// Entra na fila de composição.
    async fn request(
        &self,
        recording_id: Uuid,
        by: Uuid,
        wanted: &Request,
    ) -> Result<Clip, DomainError>;
    /// Mais recentes primeiro, a seguir a `after`.
    async fn list(
        &self,
        recording_id: Uuid,
        after: Option<ClipPosition>,
        limit: i64,
    ) -> Result<Vec<Clip>, DomainError>;
    async fn find(&self, recording_id: Uuid, id: Uuid) -> Result<Option<Clip>, DomainError>;
    /// `false` = não havia.
    async fn remove(&self, recording_id: Uuid, id: Uuid) -> Result<bool, DomainError>;
}

/// Os ficheiros de um recorte.
#[async_trait]
pub trait ClipFiles: Send + Sync {
    async fn video(&self, id: Uuid) -> Option<Vec<u8>>;
    async fn subtitles(&self, id: Uuid) -> Option<String>;
    /// O vídeo e as legendas. O que não se conseguir apagar fica registado,
    /// para a purga da gravação o levar.
    async fn discard(&self, id: Uuid);
}
