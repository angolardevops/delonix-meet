//! Contrato das operadoras de uma organização (ADR-0009 §2).

use crate::{call_log::MoneyDto, telephony_pricing::PriceInput, Caller};
use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Estado de um tronco, MEDIDO — nada aqui é declarado pelo cliente.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TrunkStatus {
    /// `up` | `degraded` | `down` | `unknown`.
    pub state: String,
    /// Porquê, legível por máquina: `sip_not_configured`, `registration_failed`,
    /// `options_ping_failed`, `low_asr`, `registering`, `no_measurement`,
    /// `not_loaded_on_media_server`, `sip_status_unavailable`, `disabled`.
    pub reasons: Vec<String>,
    /// Registo no media server: `registered` | `trying` | `failed` |
    /// `not_required` | `unknown`; `null` sem medida.
    pub registration: Option<String>,
    /// Canais em uso agora (contador do FreeSWITCH); `null` sem medida.
    pub channels_in_use: Option<u32>,
    pub channels_max: i32,
    /// Answer-seizure ratio em `[0,1]` nas últimas `asr_window_hours`, das
    /// chamadas de saída ingeridas. `null` sem tentativas (`asr_reason`).
    pub asr: Option<f64>,
    pub asr_attempts: i64,
    pub asr_answered: i64,
    pub asr_window_hours: i64,
    pub asr_reason: Option<String>,
    pub measured_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Trunk {
    pub id: Uuid,
    pub name: String,
    pub short_code: String,
    /// `national` | `international`.
    pub scope: String,
    pub host: String,
    pub port: i32,
    /// `udp` | `tcp` | `tls`.
    pub transport: String,
    /// `mandatory` | `optional` | `off`.
    pub srtp: String,
    pub register: bool,
    pub username: String,
    /// A password nunca sai; só se diz se existe.
    pub password_configured: bool,
    pub prefixes: Vec<String>,
    pub max_channels: i32,
    /// Posição de encaminhamento (0 = primeira).
    pub position: i32,
    /// `primary` | `reserve` | `international` — derivado da ordem.
    pub role: String,
    /// Para `reserve`: 1, 2, …
    pub reserve_rank: Option<usize>,
    pub enabled: bool,
    /// Preço por minuto em vigor agora; `null` sem preço.
    pub current_price_per_min: Option<MoneyDto>,
    /// Nome do gateway no FreeSWITCH.
    pub gateway_name: String,
    pub status: TrunkStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TrunkPage {
    pub items: Vec<Trunk>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateTrunkReq {
    pub name: String,
    pub short_code: String,
    /// `national` (omissão) | `international`.
    #[serde(default = "national")]
    pub scope: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: i32,
    /// `tls` (omissão) | `tcp` | `udp`.
    #[serde(default = "tls")]
    pub transport: String,
    /// `mandatory` (omissão) | `optional` | `off`. Diferente de `off` exige `tls`.
    #[serde(default = "mandatory")]
    pub srtp: String,
    #[serde(default = "yes")]
    pub register: bool,
    #[serde(default)]
    pub username: String,
    /// Write-only: cifrada em repouso e nunca devolvida.
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub prefixes: Vec<String>,
    pub max_channels: i32,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Preço inicial, em vigor a partir de agora.
    #[serde(default)]
    pub price_per_min: Option<PriceInput>,
}
fn national() -> String {
    "national".into()
}
fn default_port() -> i32 {
    5061
}
fn tls() -> String {
    "tls".into()
}
fn mandatory() -> String {
    "mandatory".into()
}
fn yes() -> bool {
    true
}

#[derive(Deserialize, Default, utoipa::ToSchema)]
pub struct UpdateTrunkReq {
    pub name: Option<String>,
    pub short_code: Option<String>,
    pub scope: Option<String>,
    pub host: Option<String>,
    pub port: Option<i32>,
    pub transport: Option<String>,
    pub srtp: Option<String>,
    pub register: Option<bool>,
    pub username: Option<String>,
    /// `""` apaga a password; ausente não mexe.
    pub password: Option<String>,
    pub prefixes: Option<Vec<String>>,
    pub max_channels: Option<i32>,
    pub enabled: Option<bool>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct TrunkOrderReq {
    /// TODOS os troncos da org, pela ordem nova.
    pub trunk_ids: Vec<Uuid>,
}

/// `window_hours` é a janela do ASR (1-720, omissão 24).
#[facade(version = "v1")]
pub trait TelephonyTrunks {
    /// Pela ordem de encaminhamento, com o estado medido.
    #[requires("org.administer")]
    async fn list(
        &self,
        caller: &Caller,
        page: PageRequest,
        window_hours: Option<i64>,
    ) -> Result<TrunkPage, DomainError>;

    #[requires("org.administer")]
    async fn get(
        &self,
        caller: &Caller,
        id: Uuid,
        window_hours: Option<i64>,
    ) -> Result<Trunk, DomainError>;

    /// Entra no fim da ordem.
    #[requires("org.administer")]
    async fn create(&self, caller: &Caller, req: CreateTrunkReq) -> Result<Trunk, DomainError>;

    #[requires("org.administer")]
    async fn update(
        &self,
        caller: &Caller,
        id: Uuid,
        req: UpdateTrunkReq,
    ) -> Result<Trunk, DomainError>;

    #[requires("org.administer")]
    async fn delete(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError>;

    /// A ordem INTEIRA; devolve os troncos por ela.
    #[requires("org.administer")]
    async fn reorder(&self, caller: &Caller, order: Vec<Uuid>) -> Result<TrunkPage, DomainError>;
}
