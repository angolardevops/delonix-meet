//! Contrato da escrita da acta de uma reunião e do pedido do seu resumo.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
pub struct MinutesReq {
    #[serde(default)]
    pub minutes: String,
    #[serde(default)]
    pub transcript: String,
    /// Se dado, associa/cria pela sala em vez do id da reunião.
    #[serde(default)]
    pub room_code: Option<String>,
}

/// O estado do resumo da acta pelo LLM, devolvido no `202` de
/// `POST …/minutes/summary`: é a «operação a consultar» que a checklist da
/// `delonix-meet-api` pede para trabalho assíncrono.
#[derive(Serialize, utoipa::ToSchema)]
pub struct MomSummaryState {
    /// Quando o pedido entrou na fila.
    pub queued_at: Option<DateTime<Utc>>,
    /// Quantas tentativas já foram gastas (tecto de 3).
    pub attempts: i32,
    /// Quando a próxima tentativa pode correr. `null` = pronta já.
    pub next_attempt_at: Option<DateTime<Utc>>,
    /// Preenchido quando o resumo FICOU. É o que o Odoo lê para saber que a
    /// ata é a versão final.
    pub summarized_at: Option<DateTime<Utc>>,
}

/// `#[public]` quer dizer «sem permissão de organização»: decide o lugar de
/// `user_id`, já autenticado, na reunião. Anfitrião e convidados escrevem.
#[facade(version = "v1")]
pub trait MinutesWriting {
    #[public]
    async fn save(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        request: MinutesReq,
    ) -> Result<(), DomainError>;

    /// A acta é da última reunião da sala que arrancou. «Não há reunião» e
    /// «não é tua» respondem o mesmo.
    #[public]
    async fn save_for_room(
        &self,
        user_id: Uuid,
        room_code: &str,
        request: MinutesReq,
    ) -> Result<(), DomainError>;

    /// Põe na fila o resumo pelo LLM local. Repetir é seguro.
    #[public]
    async fn request_summary(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
    ) -> Result<MomSummaryState, DomainError>;
}
