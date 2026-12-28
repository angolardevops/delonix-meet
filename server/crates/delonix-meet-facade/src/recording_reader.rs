//! Contrato do leitor de gravações.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::recording_library::RecordingItem;

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PublishReq {
    /// Só `org` por agora: publicar para a organização do autor.
    #[serde(default = "default_visibility")]
    pub visibility: String,
}

fn default_visibility() -> String {
    "org".into()
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Participant {
    pub user_id: Uuid,
    pub username: String,
    pub joined_at: DateTime<Utc>,
}

/// Página de participantes — o `Page<Participant>` com nome, para o contrato
/// poder referir a forma em vez de a descrever em prosa.
///
/// `next_page_token` NÃO leva `skip_serializing_if`, ao contrário do
/// `TrunkPage`: o `Page<T>` serializa-o sempre, e na última página sai `null`.
/// Tirá-lo mudava o fio para quem já lê estas duas rotas.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ParticipantPage {
    pub items: Vec<Participant>,
    /// Cursor da página seguinte; `null` na última.
    pub next_page_token: Option<String>,
}

/// Um segmento da transcrição (forma guardada pelo ai-worker, migração 0054).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, utoipa::ToSchema)]
pub struct Segment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    #[serde(default)]
    pub confidence: Option<f32>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Transcript {
    pub recording_id: Uuid,
    /// `none` | `transcribing` | `ready` | `failed`.
    pub status: String,
    pub progress_pct: Option<i16>,
    pub language: Option<String>,
    pub confidence: Option<f32>,
    pub transcribed_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub text: String,
    pub segments: Vec<Segment>,
}

/// Que página se quer. Sem nada, a primeira.
#[derive(Debug, Clone, Default)]
pub struct PageWanted {
    pub page_size: Option<i64>,
    pub page_token: Option<String>,
}

/// `#[public]` quer dizer «sem permissão de organização»: o que decide é a
/// relação de `user_id`, já autenticado, com a gravação ou com a sala. O que
/// não lhe chega não existe.
#[facade(version = "v1")]
pub trait RecordingReader {
    /// Mostra-a à organização do autor. Só o dono activo ou quem tem
    /// `recordings.publish` sobre um colega.
    #[public]
    async fn publish(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        publication: PublishReq,
    ) -> Result<RecordingItem, DomainError>;

    /// Volta a privada. Basta gerir a gravação: retirar exposição não pode ser
    /// mais difícil do que criá-la.
    #[public]
    async fn unpublish(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
    ) -> Result<RecordingItem, DomainError>;

    #[public]
    async fn count_view(&self, user_id: Uuid, recording_id: Uuid) -> Result<(), DomainError>;

    /// Quem esteve na sala da gravação. Ela estar publicada não chega.
    #[public]
    async fn participants(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        page: PageWanted,
    ) -> Result<ParticipantPage, DomainError>;

    /// Só para quem esteve na sala.
    #[public]
    async fn room_participants(
        &self,
        user_id: Uuid,
        room_code: &str,
        page: PageWanted,
    ) -> Result<ParticipantPage, DomainError>;

    /// Ela estar publicada não chega.
    #[public]
    async fn transcript(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
    ) -> Result<Transcript, DomainError>;
}
