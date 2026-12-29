//! Contrato das chamadas que uma sala faz sair.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
pub struct CreateDialOutReq {
    /// O ramal a fazer tocar (um ramal activo de uma organização do anfitrião, com `sessions.dial_out`).
    pub extension_id: Uuid,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DialOutView {
    pub id: Uuid,
    pub room_code: String,
    pub extension_id: Option<Uuid>,
    /// O número curto do ramal, quando ainda existe.
    pub extension: Option<String>,
    pub display_name: Option<String>,
    /// `queued` | `dialing` | `ringing` | `in_call` | `ended` | `declined` |
    /// `no_answer` | `failed` | `cancelled`.
    pub status: String,
    /// Causa estável quando falhou (`USER_NOT_REGISTERED`, `stale`…).
    pub failure_code: Option<String>,
    pub created_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub billsec: Option<i32>,
}

#[derive(Serialize, ToSchema)]
pub struct DialOutPage {
    pub items: Vec<DialOutView>,
    pub next_page_token: Option<String>,
}
