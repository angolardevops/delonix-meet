//! Contrato dos gateways de SMS de uma organização.

use crate::{call_log::MoneyDto, Caller};
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct OperatorInfo {
    pub operator: &'static str,
    pub label: &'static str,
    pub prefixes: Vec<&'static str>,
    pub configured: bool,
}

#[derive(Serialize, ToSchema)]
pub struct GatewayInfo {
    pub id: Uuid,
    pub name: String,
    pub prefix: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub online: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateGatewayReq {
    #[serde(default)]
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub struct CreatedGateway {
    pub id: Uuid,
    pub name: String,
    pub prefix: String,
    /// Só devolvido AGORA; guarda-se o SHA-256.
    pub token: String,
}

#[derive(Serialize, ToSchema)]
pub struct DeviceInfo {
    pub id: Uuid,
    pub gateway_id: Uuid,
    pub gateway_name: String,
    pub device_key: String,
    pub vendor_id: String,
    pub product_id: String,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial: Option<String>,
    pub kind: String,
    pub transport: String,
    pub port: Option<String>,
    pub capable: bool,
    pub reason: Option<String>,
    pub operator_name: Option<String>,
    pub signal_percent: Option<i32>,
    pub last_seen_at: DateTime<Utc>,
    pub online: bool,
    pub selected: bool,
}

#[derive(Serialize, ToSchema)]
pub struct RouteInfo {
    pub device_id: Option<Uuid>,
    pub operators: Vec<OperatorInfo>,
}

#[derive(Deserialize, ToSchema)]
pub struct PutRouteReq {
    pub device_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct SmsChannel {
    /// `usb_modem` | `phone_gateway` | `operator_api`.
    pub kind: &'static str,
    /// Dispositivo (`usb_modem`/`phone_gateway`); `null` para `operator_api`.
    pub device_id: Option<Uuid>,
    /// `Huawei E3372`, nome do gateway, ou o operador.
    pub name: String,
    pub gateway_name: Option<String>,
    /// Operador do SIM, como o modem o reporta; ou o operador da ligação SMPP.
    pub operator_name: Option<String>,
    /// `active` | `offline` | `not_capable` | `not_configured`.
    pub state: &'static str,
    pub reason: Option<String>,
    /// É o ponto de envio seleccionado da org.
    pub selected: bool,
    pub sent_today: i64,
    pub failed_today: i64,
    /// `null` quando o agente não a reporta (`battery_reason`).
    pub battery_percent: Option<i32>,
    pub battery_reason: Option<&'static str>,
    /// Saldo como o agente o reportou pela última vez; `null` sem relatório.
    pub balance: Option<MoneyDto>,
    pub balance_at: Option<DateTime<Utc>>,
    /// `not_reported_by_gateway` | `not_reported_by_operator`.
    pub balance_reason: Option<&'static str>,
}

#[derive(Serialize, ToSchema)]
pub struct SmsTotals {
    pub sent_today: i64,
    pub failed_today: i64,
    pub queued: i64,
}

#[derive(Serialize, ToSchema)]
pub struct SmsOverview {
    /// Início do dia usado nas contagens (fuso `Africa/Luanda`).
    pub day_start: DateTime<Utc>,
    pub channels: Vec<SmsChannel>,
    pub totals: SmsTotals,
}

#[facade(version = "v1")]
pub trait SmsGateways {
    #[requires("org.administer")]
    async fn gateways(&self, caller: &Caller) -> Result<Vec<GatewayInfo>, DomainError>;

    /// O token sai nesta resposta e em mais nenhuma.
    #[requires("org.administer")]
    async fn create(
        &self,
        caller: &Caller,
        req: CreateGatewayReq,
    ) -> Result<CreatedGateway, DomainError>;

    #[requires("org.administer")]
    async fn revoke(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError>;

    #[requires("org.administer")]
    async fn devices(&self, caller: &Caller) -> Result<Vec<DeviceInfo>, DomainError>;

    #[requires("org.administer")]
    async fn route(&self, caller: &Caller) -> Result<RouteInfo, DomainError>;

    /// Escolhe o ponto de envio; `null` deixa a organização sem nenhum.
    #[requires("org.administer")]
    async fn set_route(&self, caller: &Caller, req: PutRouteReq) -> Result<RouteInfo, DomainError>;

    /// Os canais e as contagens do dia. Nada estimado.
    #[requires("org.administer")]
    async fn overview(&self, caller: &Caller) -> Result<SmsOverview, DomainError>;
}
