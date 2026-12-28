//! Contrato do envio de uma gravação a partir do browser.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;
use uuid::Uuid;

/// A gravação acabada de carregar (`POST /api/rooms/{room_code}/recordings`);
/// a resposta do upload junta-lhe `kind`, `status`, a media medida e
/// `has_thumbnail`. As LEITURAS — a biblioteca, o recurso e a lista da sala —
/// devolvem `RecordingLibraryItem`.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Recording {
    pub id: Uuid,
    pub room_id: Uuid,
    pub uploader_id: Uuid,
    pub filename: String,
    pub size_bytes: i64,
    pub created_at: DateTime<Utc>,
}

/// A gravação e o que o servidor mediu no ficheiro.
#[derive(Debug, Serialize)]
pub struct UploadResp {
    #[serde(flatten)]
    pub recording: Recording,
    pub kind: String,
    pub status: String,
    pub duration_ms: Option<i64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub fps: Option<f32>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub has_thumbnail: bool,
}

/// O que acompanha o ficheiro.
#[derive(Debug, Default)]
pub struct UploadMeta {
    pub name: Option<String>,
    pub kind: Option<String>,
}

#[facade(version = "v1")]
pub trait RecordingUpload {
    /// Só quem participou na sala. O ficheiro tem de caber na quota das
    /// organizações de quem o carrega.
    #[public]
    async fn upload(
        &self,
        uploader: Uuid,
        room_code: &str,
        meta: UploadMeta,
        content: &[u8],
    ) -> Result<UploadResp, DomainError>;
}
