//! Contrato da segregação de funções de uma organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Serialize, utoipa::ToSchema)]
pub struct SodRule {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub description: String,
    pub capabilities: Vec<String>,
    pub exempt_role_ids: Vec<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SodRulePage {
    pub items: Vec<SodRule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct SodRuleReq {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// ≥ 2 códigos do catálogo.
    pub capabilities: Vec<String>,
    /// Papéis isentos; ausente = o Proprietário.
    #[serde(default)]
    pub exempt_role_ids: Option<Vec<Uuid>>,
}

#[derive(Deserialize, Default, utoipa::ToSchema)]
pub struct UpdateSodRuleReq {
    pub name: Option<String>,
    pub description: Option<String>,
    pub capabilities: Option<Vec<String>>,
    pub exempt_role_ids: Option<Vec<Uuid>>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RiskAcceptance {
    pub rule_id: Uuid,
    pub user_id: Uuid,
    pub role_id: Uuid,
    pub justification: String,
    pub accepted_by: Option<Uuid>,
    pub accepted_by_name: Option<String>,
    pub accepted_at: DateTime<Utc>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SodViolation {
    pub rule_id: Uuid,
    pub rule_name: String,
    pub user_id: Uuid,
    pub username: String,
    pub email: String,
    pub role_id: Uuid,
    pub role_name: String,
    /// Aceitação válida (a pessoa tem o mesmo papel de quando foi aceite).
    pub accepted: Option<RiskAcceptance>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SodViolationPage {
    pub items: Vec<SodViolation>,
    pub total: usize,
    pub unaccepted: usize,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SodViolationQuery {
    pub rule_id: Option<Uuid>,
    /// Só pessoas com este papel («Ver as três»).
    pub role_id: Option<Uuid>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct RiskAcceptanceReq {
    pub user_id: Uuid,
    /// Obrigatória, ≥ 10 caracteres.
    pub justification: String,
}

#[facade(version = "v1")]
pub trait SegregationOfDuties {
    #[requires("admin.manage_roles")]
    async fn list(&self, caller: &Caller, page: PageRequest) -> Result<SodRulePage, DomainError>;

    #[requires("admin.manage_roles")]
    async fn create(&self, caller: &Caller, cmd: SodRuleReq) -> Result<SodRule, DomainError>;

    #[requires("admin.manage_roles")]
    async fn get(&self, caller: &Caller, rule_id: Uuid) -> Result<SodRule, DomainError>;

    #[requires("admin.manage_roles")]
    async fn update(
        &self,
        caller: &Caller,
        rule_id: Uuid,
        cmd: UpdateSodRuleReq,
    ) -> Result<SodRule, DomainError>;

    #[requires("admin.manage_roles")]
    async fn delete(&self, caller: &Caller, rule_id: Uuid) -> Result<(), DomainError>;

    #[requires("admin.manage_roles")]
    async fn violations(
        &self,
        caller: &Caller,
        query: SodViolationQuery,
    ) -> Result<SodViolationPage, DomainError>;

    #[requires("admin.manage_roles")]
    async fn accept_risk(
        &self,
        caller: &Caller,
        rule_id: Uuid,
        cmd: RiskAcceptanceReq,
    ) -> Result<RiskAcceptance, DomainError>;
}
