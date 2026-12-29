//! Contrato das chamadas que uma organização faz para fora.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OutboundCall {
    pub id: Uuid,
    /// `quick_test` | `room_invite`.
    pub purpose: String,
    pub room_code: Option<String>,
    /// Mascarado (`+244 923 ***108`).
    pub to_masked: String,
    /// `dialing` → `ringing` → `answered` (fica, com `finished_at` no fim) |
    /// `no_answer` | `busy` | `failed`.
    pub status: String,
    /// Troncos tentados, por ordem.
    pub trunk_ids: Vec<Uuid>,
    pub rule_position: Option<i32>,
    pub record: bool,
    pub emergency: bool,
    /// Do pedido ao atendimento, medido no ESL. `null` se não atendeu.
    pub answer_latency_ms: Option<i64>,
    /// Causa Q.850 do FreeSWITCH.
    pub hangup_cause: Option<String>,
    /// Porque falhou antes de chegar à operadora (media server em baixo…).
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
    /// Segundos falados, quando a chamada acabou atendida.
    pub billsec: Option<i32>,
    /// Fim da chamada (ou da tentativa). `null` enquanto decorre.
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize, ToSchema)]
pub struct TestCallReq {
    pub number: String,
}

#[derive(Serialize, ToSchema)]
pub struct OutboundCallPage {
    pub items: Vec<OutboundCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}
