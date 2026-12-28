//! Contrato dos convites de uma reunião: responder, e convidar de fora.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::meeting_reading::InviteeResponse;

#[derive(Deserialize, utoipa::ToSchema)]
pub struct RespondReq {
    /// `accepted` | `declined` | `tentative`.
    pub status: String,
    /// Obrigatório quando `status` é `declined`.
    #[serde(default)]
    pub reason: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ExternalInviteeReq {
    /// O endereço a convidar. Normalizado e validado como em qualquer outro
    /// sítio da casa (`identity::validation`).
    pub email: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ExternalInviteeResp {
    pub email: String,
    /// `email` se o convite entrou na fila do correio, `manual` se não há por
    /// onde sair (sem relay ou sem `PUBLIC_URL`) — e aí o anfitrião entrega o
    /// link à mão, como no convite de organização.
    pub delivery_channel: String,
}

/// `#[public]` quer dizer «sem permissão de organização»: decide o lugar de
/// `user_id`, já autenticado, na reunião.
#[facade(version = "v1")]
pub trait MeetingInvitations {
    /// Só quem foi convidado responde. Devolve a resposta como ficou.
    #[public]
    async fn respond(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        request: RespondReq,
    ) -> Result<InviteeResponse, DomainError>;

    /// Só o anfitrião.
    #[public]
    async fn invite_external(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        email: &str,
    ) -> Result<ExternalInviteeResp, DomainError>;

    /// Só o anfitrião. Tirar quem não está não é erro.
    #[public]
    async fn remove_external(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        email: &str,
    ) -> Result<(), DomainError>;
}
