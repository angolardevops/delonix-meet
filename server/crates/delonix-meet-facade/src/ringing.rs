//! Contrato do toque: convidar para uma sala em curso e as chamadas perdidas.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
pub struct InviteReq {
    /// 1–50 utilizadores. Só contam colegas activos de organização (o próprio
    /// e estranhos são filtrados em silêncio).
    pub targets: Vec<Uuid>,
    /// `video` | `voice` (omissão `video`).
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct InviteResp {
    /// Destinatários com dispositivo ligado, a tocar.
    pub ringing: Vec<Uuid>,
    /// Destinatários sem ligação: ficam com chamada perdida.
    pub offline: Vec<Uuid>,
}

/// Uma chamada que ninguém atendeu, entregue ao voltar a ligar-se.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissedCall {
    pub id: Uuid,
    pub room_code: String,
    pub caller_id: Uuid,
    pub caller_name: String,
    pub kind: String,
    pub created_at: DateTime<Utc>,
}

/// Resposta do acknowledge (a mesma forma do `mark-all-read` das notificações).
#[derive(Serialize, ToSchema)]
pub struct MissedCallsAck {
    /// Quantas passaram de não vistas a vistas.
    pub updated: u64,
}
