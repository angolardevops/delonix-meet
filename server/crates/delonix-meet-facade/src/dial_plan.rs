//! Contrato do plano de marcação de uma organização (ADR-0009 §3).

use crate::{call_log::MoneyDto, Caller};
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DialRuleDto {
    /// `9XXXXXXXX`, `00X.`, `1XX`, `112,113,115`. X=0-9, Z=1-9, N=2-9,
    /// `[1-5]`, `.` (1+ dígitos, no fim), `!` (0+ dígitos, no fim).
    pub pattern: String,
    /// `Móvel nacional`, `Sala por PIN — entra na sessão`.
    pub description: String,
    /// `external` | `room_pin` | `extension` | `block`.
    pub action: String,
    /// Operadora (só `external`).
    #[serde(default)]
    pub trunk_id: Option<Uuid>,
    /// Reserva (só `external`, diferente da operadora).
    #[serde(default)]
    pub fallback_trunk_id: Option<Uuid>,
    /// Gravar. Sempre `false` numa regra de emergência (recusado se `true`).
    #[serde(default)]
    pub record: bool,
    /// Regra de emergência: nunca gravada, nunca bloqueada.
    #[serde(default)]
    pub emergency: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DialPlan {
    /// Por ordem: a primeira que casar vale.
    pub rules: Vec<DialRuleDto>,
    /// Números de emergência desta instalação (sempre resolvidos primeiro).
    pub emergency_numbers: Vec<String>,
    /// Incrementa a cada gravação; `0` = nunca gravado.
    pub version: i64,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PutDialPlanReq {
    pub rules: Vec<DialRuleDto>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct TestNumberReq {
    pub number: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct MatchedRule {
    /// 0-based.
    pub position: usize,
    pub pattern: String,
    pub description: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TestNumberResp {
    /// Os dígitos contra os quais o plano casou.
    pub dialed: String,
    /// `+244…` quando é um número público; `null` para curtos/internos.
    pub e164: Option<String>,
    /// `route` | `internal` | `blocked` | `no_match` | `no_available_trunk`.
    pub outcome: String,
    pub matched_rule: Option<MatchedRule>,
    /// `external` | `room_pin` | `extension` | `block`.
    pub action: Option<String>,
    /// Operadora principal (a primeira activa).
    pub trunk: Option<TrunkSummary>,
    /// Reservas, pela ordem de tentativa.
    pub fallbacks: Vec<TrunkSummary>,
    pub recorded: bool,
    pub emergency: bool,
    /// Numa emergência: a regra que teria casado primeiro e foi ultrapassada.
    pub overridden_rule_position: Option<usize>,
    /// Preço por minuto em vigor AGORA na operadora principal. `null` sem preço.
    pub estimated_price_per_min: Option<MoneyDto>,
    /// Porque o preço é `null`: `not_external` | `no_price_in_force`.
    pub price_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TrunkSummary {
    pub id: Uuid,
    pub name: String,
    pub short_code: String,
}

#[facade(version = "v1")]
pub trait DialPlans {
    #[requires("org.administer")]
    async fn get(&self, caller: &Caller) -> Result<DialPlan, DomainError>;

    /// Troca o plano inteiro: a ordem é o significado.
    #[requires("org.administer")]
    async fn put(&self, caller: &Caller, req: PutDialPlanReq) -> Result<DialPlan, DomainError>;

    /// O que aconteceria a este número. Não liga.
    #[requires("org.administer")]
    async fn test(&self, caller: &Caller, number: String) -> Result<TestNumberResp, DomainError>;
}
