//! Contrato dos papéis e permissões de uma organização.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Serialize, utoipa::ToSchema)]
pub struct CapabilityCatalog {
    pub catalog_version: u32,
    pub values: Vec<&'static str>,
    pub items: Vec<CapabilityItem>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CapabilityItem {
    pub code: &'static str,
    pub group: &'static str,
    pub group_label: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    /// Se `false`, o servidor ainda não a impõe e a matriz só aceita o valor por omissão.
    pub enforced: bool,
    pub enforced_at: Vec<&'static str>,
    /// Só papéis de sistema.
    pub system_only: bool,
    pub approval_supported: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RoleScopeDto {
    /// `organization` | `department`.
    pub kind: String,
    pub department_id: Option<Uuid>,
    pub department_name: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct LimitDto {
    /// O valor escrito no papel (`null` = herda ou sem limite).
    pub value: Option<i32>,
    /// O valor que vale (herança resolvida). `null` = sem limite.
    pub effective: Option<i32>,
    pub enforced: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RoleLimitsDto {
    pub max_simultaneous_destinations: LimitDto,
    pub max_external_guests_per_month: LimitDto,
    /// Não imposto: nunca gravável (`role.limit_not_enforced`).
    pub max_session_minutes: LimitDto,
    /// Não imposto: nunca gravável (`role.limit_not_enforced`).
    pub max_resolution_p: LimitDto,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OdooSyncDto {
    pub group: String,
    /// Pessoas activas que o Odoo diz estarem no grupo.
    pub total: i64,
    /// Dessas, as que têm este papel.
    pub synced: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Role {
    pub id: Uuid,
    /// `owner` | `admin` | `member` | `external_guest`; `null` num personalizado.
    pub key: Option<String>,
    pub name: String,
    pub description: String,
    /// Papel de sistema: não se altera nem se apaga.
    pub system: bool,
    pub inherits_from: Option<Uuid>,
    pub scope: RoleScopeDto,
    pub limits: RoleLimitsDto,
    pub odoo_group: Option<String>,
    /// Só quando há `odoo_group`.
    pub odoo_sync: Option<OdooSyncDto>,
    pub member_count: i64,
    pub updated_at: DateTime<Utc>,
    pub updated_by_name: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RolePage {
    pub items: Vec<Role>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RoleWithWarnings {
    #[serde(flatten)]
    pub role: Role,
    /// Regras de segregação de funções que este papel, sozinho, já viola.
    pub warnings: Vec<SodWarning>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SodWarning {
    pub code: &'static str,
    pub rule_id: Uuid,
    pub rule_name: String,
}

#[derive(Deserialize, Default, utoipa::ToSchema)]
pub struct ScopeReq {
    /// `organization` | `department`.
    pub kind: String,
    #[serde(default)]
    pub department_id: Option<Uuid>,
}

#[derive(Deserialize, Default, utoipa::ToSchema)]
pub struct LimitsReq {
    #[serde(default)]
    pub max_simultaneous_destinations: Option<i32>,
    #[serde(default)]
    pub max_external_guests_per_month: Option<i32>,
    /// Recusado se não for `null` (ainda não imposto).
    #[serde(default)]
    pub max_session_minutes: Option<i32>,
    /// Recusado se não for `null` (ainda não imposto).
    #[serde(default)]
    pub max_resolution_p: Option<i32>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateRoleReq {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Por omissão, o `member` de sistema.
    #[serde(default)]
    pub inherits_from: Option<Uuid>,
    #[serde(default)]
    pub scope: Option<ScopeReq>,
    #[serde(default)]
    pub limits: Option<LimitsReq>,
    #[serde(default)]
    pub odoo_group: Option<String>,
    /// Código → `allow` | `deny` | `inherit` | `requires_approval`. Ausente = `inherit`.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub capabilities: BTreeMap<String, String>,
}

#[derive(Deserialize, Default, utoipa::ToSchema)]
pub struct UpdateRoleReq {
    pub name: Option<String>,
    pub description: Option<String>,
    pub inherits_from: Option<Uuid>,
    pub scope: Option<ScopeReq>,
    /// Substitui os limites todos.
    pub limits: Option<LimitsReq>,
    /// `""` retira o grupo.
    pub odoo_group: Option<String>,
}

#[derive(Deserialize, Default, utoipa::ToSchema)]
pub struct DuplicateRoleReq {
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DeleteRoleQuery {
    /// Papel para onde passam as pessoas (obrigatório se o papel tiver pessoas).
    pub reassign_to: Option<Uuid>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RoleCapabilityRow {
    pub capability: &'static str,
    /// O valor gravado neste papel.
    pub value: &'static str,
    /// Decisão efectiva para um recurso da organização.
    pub organization: &'static str,
    /// Decisão efectiva para um recurso do departamento da pessoa.
    pub own_department: &'static str,
    /// Não se pode mudar (papel de sistema, não imposta, ou só de sistema).
    pub locked: bool,
    /// `system_role` | `not_enforced` | `system_only` | `null`.
    pub locked_reason: Option<&'static str>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RoleCapabilities {
    pub role_id: Uuid,
    pub catalog_version: u32,
    pub items: Vec<RoleCapabilityRow>,
    pub warnings: Vec<SodWarning>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PutCapabilitiesReq {
    /// A coluna inteira: código → valor. Ausente = `inherit`.
    #[schema(value_type = Object)]
    pub values: BTreeMap<String, String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct MatrixRole {
    pub id: Uuid,
    pub key: Option<String>,
    pub name: String,
    pub member_count: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct MatrixRow {
    pub capability: &'static str,
    pub group: &'static str,
    pub group_label: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    pub enforced: bool,
    /// `role_id` → valor gravado.
    #[schema(value_type = Object)]
    pub values: BTreeMap<Uuid, &'static str>,
    /// `role_id` → decisão efectiva (âmbito organização).
    #[schema(value_type = Object)]
    pub effective: BTreeMap<Uuid, &'static str>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PermissionMatrix {
    pub catalog_version: u32,
    pub roles: Vec<MatrixRole>,
    pub rows: Vec<MatrixRow>,
    pub member_total: i64,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MatrixQuery {
    /// `json` (omissão) | `csv`.
    pub format: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct EvaluationReq {
    pub user_id: Uuid,
    /// Uma capacidade; ausente = todas.
    #[serde(default)]
    pub capability: Option<String>,
    /// Âmbito do recurso; ausente = organização.
    #[serde(default)]
    pub department_id: Option<Uuid>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RoleRef {
    pub id: Uuid,
    pub name: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct EvaluationItem {
    pub capability: &'static str,
    /// `allow` | `deny` | `requires_approval`.
    pub decision: &'static str,
    /// `role_value` | `inherited` | `out_of_scope_member` | `not_granted`.
    pub reason: &'static str,
    pub via_role: Option<RoleRef>,
    pub chain: Vec<RoleRef>,
    pub enforced: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct EvaluationResult {
    pub user_id: Uuid,
    pub role: RoleRef,
    pub member_department_id: Option<Uuid>,
    /// `organization` | `department`.
    pub resource_scope: &'static str,
    pub resource_department_id: Option<Uuid>,
    pub items: Vec<EvaluationItem>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct MyCapability {
    pub capability: String,
    pub organization: String,
    pub own_department: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct MyCapabilities {
    pub role_id: Uuid,
    pub role_key: Option<String>,
    pub department_id: Option<Uuid>,
    pub catalog_version: u32,
    pub items: Vec<MyCapability>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct AssignRoleReq {
    pub role_id: Uuid,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RoleAssignment {
    pub user_id: Uuid,
    pub role_id: Uuid,
    pub role_name: String,
    pub changed: bool,
}

/// Ler os papéis, a matriz e o que cada pessoa pode.
#[facade(version = "v1")]
pub trait Roles {
    #[requires("admin.manage_roles")]
    async fn list(&self, caller: &Caller, page: PageRequest) -> Result<RolePage, DomainError>;

    #[requires("admin.manage_roles")]
    async fn get(&self, caller: &Caller, role_id: Uuid) -> Result<Role, DomainError>;

    #[requires("admin.manage_roles")]
    async fn capabilities(
        &self,
        caller: &Caller,
        role_id: Uuid,
    ) -> Result<RoleCapabilities, DomainError>;

    #[requires("admin.manage_roles")]
    async fn matrix(&self, caller: &Caller) -> Result<PermissionMatrix, DomainError>;

    /// A mesma matriz para uma folha de cálculo; fica no registo de auditoria.
    #[requires("admin.manage_roles")]
    async fn matrix_csv(&self, caller: &Caller) -> Result<String, DomainError>;

    /// Só leitura: nunca emite sessão nem executa em nome de ninguém.
    #[requires("admin.manage_roles")]
    async fn evaluate(
        &self,
        caller: &Caller,
        cmd: EvaluationReq,
    ) -> Result<EvaluationResult, DomainError>;

    /// As de quem pede. Quem não é membro activo recebe «não encontrado».
    #[public]
    async fn own_capabilities(
        &self,
        org_id: Uuid,
        user_id: Uuid,
    ) -> Result<MyCapabilities, DomainError>;
}

/// Escrever os papéis personalizados. Os de sistema não se alteram nem se
/// apagam, e ninguém dá a um papel o que não tem.
#[facade(version = "v1")]
pub trait RolesAdmin {
    #[requires("admin.manage_roles")]
    async fn create(
        &self,
        caller: &Caller,
        cmd: CreateRoleReq,
    ) -> Result<RoleWithWarnings, DomainError>;

    #[requires("admin.manage_roles")]
    async fn update(
        &self,
        caller: &Caller,
        role_id: Uuid,
        cmd: UpdateRoleReq,
    ) -> Result<RoleWithWarnings, DomainError>;

    /// Com pessoas ou convites pendentes, só com `reassign_to`.
    #[requires("admin.manage_roles")]
    async fn delete(
        &self,
        caller: &Caller,
        role_id: Uuid,
        query: DeleteRoleQuery,
    ) -> Result<(), DomainError>;

    #[requires("admin.manage_roles")]
    async fn duplicate(
        &self,
        caller: &Caller,
        role_id: Uuid,
        cmd: DuplicateRoleReq,
    ) -> Result<RoleWithWarnings, DomainError>;

    #[requires("admin.manage_roles")]
    async fn put_capabilities(
        &self,
        caller: &Caller,
        role_id: Uuid,
        cmd: PutCapabilitiesReq,
    ) -> Result<RoleCapabilities, DomainError>;
}

/// Atribuir papéis a pessoas. Quem chama já confirmou que quem pede gere as
/// contas do departamento da pessoa.
#[facade(version = "v1")]
pub trait RoleAssignments {
    #[requires("admin.manage_accounts")]
    async fn assign(
        &self,
        caller: &Caller,
        user_id: Uuid,
        cmd: AssignRoleReq,
    ) -> Result<RoleAssignment, DomainError>;
}
