//! Contrato das legendas de uma gravação.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CaptionMeta {
    pub recording_id: Uuid,
    pub lang: String,
    /// `upload` | `transcript` | `translation`.
    pub source: String,
    /// `generating` | `draft` | `published` | `failed`.
    pub status: String,
    pub progress_pct: Option<i16>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub published_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CaptionFull {
    #[serde(flatten)]
    pub meta: CaptionMeta,
    pub vtt: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PutCaptionReq {
    pub vtt: String,
    /// Publicar já (por omissão fica rascunho).
    #[serde(default)]
    pub publish: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PatchCaptionReq {
    /// `draft` | `published`.
    pub status: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct GenerateCaptionReq {
    /// Língua pedida. Omitida = a da transcrição.
    #[serde(default)]
    pub lang: Option<String>,
}

/// `#[public]` quer dizer «sem permissão de organização»: o que decide é a
/// relação de `user_id`, já autenticado, com a gravação. Quem só a vê lê as
/// legendas publicadas; rascunhos, falhadas e por acabar são de quem a gere.
#[facade(version = "v1")]
pub trait RecordingCaptions {
    #[public]
    async fn all(&self, user_id: Uuid, recording_id: Uuid)
        -> Result<Vec<CaptionMeta>, DomainError>;

    #[public]
    async fn one(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        lang: &str,
    ) -> Result<CaptionFull, DomainError>;

    /// O WebVTT, se já tiver conteúdo.
    #[public]
    async fn content(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        lang: &str,
    ) -> Result<String, DomainError>;

    /// Envia ou substitui.
    #[public]
    async fn put(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        lang: &str,
        caption: PutCaptionReq,
    ) -> Result<CaptionMeta, DomainError>;

    /// Publica ou despublica.
    #[public]
    async fn publish(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        lang: &str,
        change: PatchCaptionReq,
    ) -> Result<CaptionMeta, DomainError>;

    #[public]
    async fn delete(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        lang: &str,
    ) -> Result<(), DomainError>;
}
