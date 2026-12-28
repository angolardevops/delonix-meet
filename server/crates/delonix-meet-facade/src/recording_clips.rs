//! Contrato dos recortes de uma gravação.

use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, utoipa::ToSchema)]
pub struct Clip {
    pub id: Uuid,
    pub recording_id: Uuid,
    pub created_by: Uuid,
    /// `clip` ou `short`.
    pub kind: String,
    pub label: String,
    pub start_ms: i64,
    pub end_ms: i64,
    /// Enquadramento do *short*: `center`, `left` ou `right`.
    pub focus: String,
    /// Língua do WebVTT que sai ao lado, quando se pediu.
    pub captions_lang: Option<String>,
    /// `queued`, `processing`, `ready` ou `failed`.
    pub status: String,
    /// 0 a 1. Lido do `-progress` do ffmpeg.
    pub progress: f64,
    pub attempts: i32,
    /// Tamanho do ficheiro, quando está pronto.
    pub size_bytes: Option<i64>,
    pub duration_ms: Option<i64>,
    /// Código ESTÁVEL da falha (contrato), p. ex. `clip.ffmpeg_failed`.
    pub error_code: Option<String>,
    pub created_at: DateTime<Utc>,
    pub ready_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateClipReq {
    /// `clip` (até 15 min) ou `short` (vertical 9:16, até 3 min).
    pub kind: String,
    pub label: String,
    pub start_ms: i64,
    pub end_ms: i64,
    /// Só do *short*: que parte da largura fica. Omissão: `center`.
    #[serde(default)]
    pub focus: Option<String>,
    /// Produz um WebVTT ao lado, nesta língua. **Não queima** nada na imagem.
    #[serde(default)]
    pub captions_lang: Option<String>,
}

/// Uma página de recortes.
#[derive(Serialize, utoipa::ToSchema)]
pub struct ClipPage {
    pub items: Vec<Clip>,
    pub next_page_token: Option<String>,
}

/// `#[public]` quer dizer «sem permissão de organização»: o que decide é a
/// relação de `user_id`, já autenticado, com a gravação. Um recorte herda-lhe a
/// visibilidade: não há uma segunda porta (R304).
#[facade(version = "v1")]
pub trait RecordingClips {
    /// Só quem gere a gravação. A composição é em segundo plano.
    #[public]
    async fn request(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        wanted: CreateClipReq,
    ) -> Result<Clip, DomainError>;

    /// Mais recentes primeiro.
    #[public]
    async fn all(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        page: PageRequest,
    ) -> Result<ClipPage, DomainError>;

    #[public]
    async fn one(&self, user_id: Uuid, recording_id: Uuid, id: Uuid) -> Result<Clip, DomainError>;

    /// O WebVTT, se se pediu e já existe.
    #[public]
    async fn captions(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        id: Uuid,
    ) -> Result<String, DomainError>;

    /// Só quem gere a gravação. Leva os ficheiros.
    #[public]
    async fn delete(&self, user_id: Uuid, recording_id: Uuid, id: Uuid) -> Result<(), DomainError>;
}
