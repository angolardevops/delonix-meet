//! Contrato da leitura da acta e dos convidados de uma reunião.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;
use uuid::Uuid;

/// A acta (MoM) e a transcrição de uma reunião.
#[derive(Serialize, utoipa::ToSchema)]
pub struct MeetingMinutes {
    pub id: Uuid,
    pub title: String,
    /// Acta (MoM). Vazia enquanto ninguém a gravar.
    pub minutes: String,
    /// Transcrição bruta.
    pub transcript: String,
    /// Presente quando a acta já é a versão final do LLM local.
    pub minutes_ai_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoomNotes {
    pub title: String,
    pub minutes: String,
    pub transcript: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct InviteeResponse {
    pub user_id: Uuid,
    pub username: String,
    /// `pending` | `accepted` | `declined` | `tentative`.
    pub status: String,
    pub decline_reason: String,
    pub responded_at: Option<DateTime<Utc>>,
}

/// Um convidado externo de uma reunião: um endereço, sem conta aqui.
#[derive(Serialize, utoipa::ToSchema)]
pub struct ExternalInvitee {
    pub email: String,
    pub created_at: DateTime<Utc>,
}

/// `#[public]` quer dizer «sem permissão de organização»: o que decide é o
/// lugar de `user_id`, já autenticado, na reunião. Quem não tem nenhum recebe
/// «não encontrada».
#[facade(version = "v1")]
pub trait MeetingReading {
    /// Anfitrião ou convidado.
    #[public]
    async fn minutes(&self, user_id: Uuid, meeting_id: Uuid)
        -> Result<MeetingMinutes, DomainError>;

    /// A acta da última reunião de uma sala, para quem lá esteve. Vazia se a
    /// sala não tiver reunião.
    #[public]
    async fn room_notes(&self, user_id: Uuid, room_code: &str) -> Result<RoomNotes, DomainError>;

    /// Só o anfitrião vê as respostas.
    #[public]
    async fn invitees(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
    ) -> Result<Vec<InviteeResponse>, DomainError>;

    /// Só o anfitrião.
    #[public]
    async fn external_invitees(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
    ) -> Result<Vec<ExternalInvitee>, DomainError>;
}
