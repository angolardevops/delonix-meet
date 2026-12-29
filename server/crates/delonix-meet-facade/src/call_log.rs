//! Contrato do registo das chamadas externas e do consumo de um mês.

use crate::Caller;
use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::Serialize;
use uuid::Uuid;

/// Dinheiro na API: texto decimal + moeda (nunca um número JSON).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct MoneyDto {
    /// Decimal com 4 casas, p.ex. `"9.4000"`.
    pub amount: String,
    /// `AOA` | `USD`.
    pub currency: String,
}

/// Que chamadas interessam; o que for omisso não filtra.
#[derive(Debug, Clone, Default)]
pub struct CallRecordSearch {
    pub direction: Option<String>,
    pub trunk_id: Option<Uuid>,
    pub outcome: Option<String>,
    /// Inclusive.
    pub since: Option<DateTime<Utc>>,
    /// Exclusivo.
    pub until: Option<DateTime<Utc>>,
    pub room_code: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CallRecord {
    pub id: Uuid,
    /// `inbound` | `outbound`.
    pub direction: String,
    /// Mascarado (`+244 923 ***108`).
    pub from_number: String,
    /// Mascarado.
    pub to_number: String,
    pub trunk_id: Option<Uuid>,
    pub trunk_name: Option<String>,
    pub room_code: Option<String>,
    pub destination_label: Option<String>,
    /// `answered` | `no_answer` | `busy` | `failed` | `wrong_pin` | `waiting_room` | `forwarded`.
    pub outcome: String,
    pub hangup_cause: Option<String>,
    pub started_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
    pub ended_at: DateTime<Utc>,
    pub duration_secs: i32,
    pub billsec: i32,
    pub recorded: bool,
    pub emergency: bool,
    pub cost: Option<MoneyDto>,
    /// Porque o custo é `null`: `inbound_not_billed` | `no_trunk` | `no_price_in_force`.
    pub cost_reason: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CallRecordPage {
    pub items: Vec<CallRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct UsageByTrunk {
    pub trunk_id: Option<Uuid>,
    /// `null` para chamadas sem tronco (ex.: sem preço/tronco).
    pub trunk_name: Option<String>,
    pub calls: i64,
    pub minutes: i64,
    /// Na moeda do tronco, por moeda.
    pub cost: Vec<MoneyDto>,
    /// Convertido para Kz com a taxa em vigor em cada chamada; `null` se falta
    /// uma taxa.
    pub cost_aoa: Option<MoneyDto>,
    /// Percentagem do total em Kz (0-100); `null` sem total em Kz.
    pub share_pct: Option<f64>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Usage {
    /// `AAAA-MM`.
    pub month: String,
    /// Fuso usado para os limites do mês.
    pub timezone: String,
    pub calls: i64,
    /// Minutos taxados (por começo de minuto) das chamadas atendidas de saída.
    pub minutes: i64,
    pub totals: Vec<MoneyDto>,
    /// Total em Kz; `null` quando falta uma taxa de câmbio (`total_aoa_reason`).
    pub total_aoa: Option<MoneyDto>,
    /// `missing_exchange_rate`.
    pub total_aoa_reason: Option<String>,
    /// Chamadas de saída atendidas sem custo (sem preço em vigor), que NÃO
    /// entram nos totais.
    pub unpriced_calls: i64,
    pub by_trunk: Vec<UsageByTrunk>,
}

#[facade(version = "v1")]
pub trait CallHistory {
    /// Da mais recente para a mais antiga, com os números mascarados.
    #[requires("org.administer")]
    async fn records(
        &self,
        caller: &Caller,
        search: CallRecordSearch,
        page: PageRequest,
    ) -> Result<CallRecordPage, DomainError>;

    /// `month` é `AAAA-MM`; omisso, o mês corrente.
    #[requires("org.administer")]
    async fn usage(&self, caller: &Caller, month: Option<String>) -> Result<Usage, DomainError>;
}
