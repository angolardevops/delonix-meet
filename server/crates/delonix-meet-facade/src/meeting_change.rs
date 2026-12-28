//! Contrato de remarcar e de cancelar uma reunião.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RescheduleMeetingReq {
    /// A hora nova. Tem de estar no futuro.
    pub starts_at: DateTime<Utc>,
    /// Nova duração em minutos (5–1440). Omissa = mantém a que está.
    #[serde(default)]
    pub duration_min: Option<i32>,
}

/// `#[public]` quer dizer «sem permissão de organização»: só o anfitrião,
/// `user_id` já autenticado, remarca e cancela.
#[facade(version = "v1")]
pub trait MeetingChanges {
    /// Nem uma série, nem uma reunião que já começou.
    #[public]
    async fn reschedule(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        request: RescheduleMeetingReq,
    ) -> Result<(), DomainError>;

    /// Apaga a reunião e avisa quem ia. A quem não é o anfitrião responde «não
    /// encontrada».
    #[public]
    async fn cancel(&self, user_id: Uuid, meeting_id: Uuid) -> Result<(), DomainError>;
}
