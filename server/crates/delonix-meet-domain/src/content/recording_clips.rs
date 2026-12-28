//! Os recortes de uma gravação: o que se guarda de cada um, e os portos. Os
//! limites e a política de tentativas vivem em [`super::clip`].

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::clip::{ensure_downloadable, Focus, Kind, Request, Status};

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

/// Um recorte levado da fila, para compor.
#[derive(Debug, Clone)]
pub struct RenderJob {
    pub id: Uuid,
    pub recording_id: Uuid,
    pub created_by: Uuid,
    pub kind: Kind,
    pub focus: Focus,
    pub start_ms: i64,
    pub end_ms: i64,
    pub captions_lang: Option<String>,
    /// A marca desta posse: quem fecha tem de a apresentar. Uma posse velha
    /// nunca fecha um render que já é de outra.
    pub mark: DateTime<Utc>,
}

impl RenderJob {
    pub fn duration_ms(&self) -> i64 {
        self.end_ms - self.start_ms
    }
}

/// Como ficou o fecho de um recorte composto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    Done,
    /// A posse já é de outra volta: o ficheiro é dela.
    TakenOver,
    /// O recorte foi apagado entretanto: o ficheiro não tem dono.
    Gone,
}

#[async_trait]
pub trait RenderQueue: Send + Sync {
    /// Leva os próximos e conta uma tentativa a cada um.
    async fn claim(&self) -> Result<Vec<RenderJob>, DomainError>;
    async fn finish(&self, job: &RenderJob, size_bytes: i64) -> Result<Finish, DomainError>;
    /// Volta à fila com espera; na última tentativa fica falhado, com `code`.
    async fn fail(&self, job: &RenderJob, code: &'static str) -> Result<(), DomainError>;
}

/// Produz os ficheiros de um recorte.
#[async_trait]
pub trait ClipRenderer: Send + Sync {
    /// O tamanho do vídeo, ou o código ESTÁVEL do erro (o texto não sai: traz
    /// caminhos do servidor).
    async fn render(&self, job: &RenderJob) -> Result<i64, &'static str>;
    /// Tira do disco um vídeo por acabar.
    async fn drop_partial(&self, id: Uuid);
}
