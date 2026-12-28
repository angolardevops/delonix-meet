//! Contrato da verificação de sobreposições antes de agendar.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

fn default_duration() -> i32 {
    30
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ParticipantConflict {
    pub user_id: Uuid,
    pub username: String,
    pub meeting_id: Uuid,
    /// Vazio quando quem pergunta não participa na reunião.
    pub meeting_title: String,
    pub starts_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoomConflict {
    pub meeting_id: Uuid,
    /// Vazio quando quem pergunta não participa na reunião.
    pub meeting_title: String,
    pub starts_at: DateTime<Utc>,
}

/// Sobreposições encontradas. As de participantes só avisam; as de sala
/// física bloqueiam a criação. Só as de colegas e de salas das organizações de
/// quem pergunta.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Conflicts {
    pub participants: Vec<ParticipantConflict>,
    pub room: Vec<RoomConflict>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ConflictCheckReq {
    pub starts_at: DateTime<Utc>,
    #[serde(default = "default_duration")]
    #[schema(default = 30)]
    pub duration_min: i32,
    #[serde(default)]
    pub invitee_ids: Vec<Uuid>,
    #[serde(default)]
    pub room_ref: Option<Uuid>,
}

/// `#[public]` quer dizer «sem permissão de organização»: pergunta uma pessoa já
/// autenticada, e a agenda dela entra sempre na conta.
#[facade(version = "v1")]
pub trait Availability {
    #[public]
    async fn check(
        &self,
        user_id: Uuid,
        request: ConflictCheckReq,
    ) -> Result<Conflicts, DomainError>;
}
