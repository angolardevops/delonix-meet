//! Contrato de arrancar uma reunião agendada.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;
use uuid::Uuid;

/// Resposta de `POST /api/meetings/{id}/start`.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct StartResp {
    /// Código da sala a que o cliente se liga.
    pub code: String,
    /// `video` | `voice`.
    pub kind: String,
    /// `meeting` | `training` | `broadcast` | `hybrid` (migração 0059).
    pub format: String,
    pub waiting_room: bool,
    pub auto_record: bool,
    /// `2160p` | `1080p` | `720p` | `audio`.
    pub record_quality: String,
}

/// `#[public]` quer dizer «sem permissão de organização»: decide o lugar de
/// `user_id`, já autenticado, na reunião.
#[facade(version = "v1")]
pub trait MeetingStart {
    /// O anfitrião arranca; o convidado recebe a sala, mas não antes da hora.
    #[public]
    async fn start(&self, user_id: Uuid, meeting_id: Uuid) -> Result<StartResp, DomainError>;
}
