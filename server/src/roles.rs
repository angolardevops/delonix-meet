//! Papéis e permissões (ADR-0008) — adaptador HTTP + Postgres do ecrã
//! «Papéis e permissões». A regra está em
//! `delonix_meet_domain::identity::authorization`; a imposição e tudo o que
//! toca `org_members` está em `org.rs`.
//!
//! - `GET    /api/capabilities`                                    catálogo estático
//! - `GET    /api/orgs/{org_id}/roles`                             lista (com contagem de pessoas)
//! - `POST   /api/orgs/{org_id}/roles`                             `201` + `Location`
//! - `GET    /api/orgs/{org_id}/roles/{role_id}`
//! - `PATCH  /api/orgs/{org_id}/roles/{role_id}`                   nome, descrição, herança, âmbito, limites, grupo Odoo
//! - `DELETE /api/orgs/{org_id}/roles/{role_id}?reassign_to=`      `204`
//! - `POST   /api/orgs/{org_id}/roles/{role_id}/duplicate`         `201`
//! - `GET    /api/orgs/{org_id}/roles/{role_id}/capabilities`      a coluna da matriz
//! - `PUT    /api/orgs/{org_id}/roles/{role_id}/capabilities`      substitui a coluna
//! - `GET    /api/orgs/{org_id}/permission-matrix[?format=csv]`    a matriz inteira / CSV
//! - `POST   /api/orgs/{org_id}/authorization/evaluations`         simular (só leitura)
//! - `GET    /api/orgs/{org_id}/members/me/capabilities`           as minhas
//! - `PUT    /api/orgs/{org_id}/members/{user_id}/role`            atribuir papel
//! - `…/sod-rules`, `…/sod-violations`, `…/sod-rules/{rule_id}/risk-acceptances`
//! - `…/role-conflicts`, `…/role-conflicts/{conflict_id}/resolve`
//!
//! Escritas de papéis recalculam `org_role_effective_capabilities` na mesma
//! transacção (`recompute_effective_tx`).

use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use delonix_meet_application::{
    role::RoleService, role_admin::RoleAdminService, role_conflict::RoleConflictService,
    segregation::SegregationService,
};
use delonix_meet_core::{page::PageRequest, DomainError};
use delonix_meet_domain::identity::authorization::{
    self as authz, Capability, ResourceScope, RoleSet, Subject, SystemRole,
};
use delonix_meet_domain::identity::role::RoleRepository;
use delonix_meet_domain::identity::role_conflict::RoleGrants;
use delonix_meet_domain::identity::segregation as rules;
use delonix_meet_facade::role::{
    AssignRoleReq, CapabilityCatalog, CapabilityItem, CreateRoleReq, DeleteRoleQuery,
    DuplicateRoleReq, EvaluationItem, EvaluationReq, EvaluationResult, LimitDto, LimitsReq,
    MatrixQuery, MatrixRole, MatrixRow, MyCapabilities, MyCapability, OdooSyncDto,
    PermissionMatrix, PutCapabilitiesReq, Role, RoleAssignment, RoleCapabilities,
    RoleCapabilityRow, RoleLimitsDto, RolePage, RoleRef, RoleScopeDto, RoleWithWarnings, Roles,
    RolesAdmin, ScopeReq, SodWarning, UpdateRoleReq,
};
use delonix_meet_facade::role_conflict::{
    ConflictQuery, ResolveConflictReq, RoleConflict, RoleConflictPage, RoleConflicts,
};
use delonix_meet_facade::segregation::{
    RiskAcceptance, RiskAcceptanceReq, SegregationOfDuties, SodRule, SodRulePage, SodRuleReq,
    SodViolation, SodViolationPage, SodViolationQuery, UpdateSodRuleReq,
};
use delonix_meet_facade::Caller;
use delonix_meet_store::identity::{
    role::{self as role_store, PgRoles},
    role_conflict::PgRoleConflicts,
    role_write::PgRoleWriter,
    segregation::PgSegregation,
};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    auth::AuthUser, error::ApiError, seiva_ports::AuditTrail, sessions::to_domain, AppState,
};

// ---------------------------------------------------------------------------
//  Store
// ---------------------------------------------------------------------------

/// Os papéis da org para a policy, dentro de uma transacção de quem chama.
pub(crate) async fn role_set_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org_id: Uuid,
) -> Result<RoleSet, ApiError> {
    Ok(role_store::load(tx, org_id).await?.set)
}

async fn load_role_set_db(state: &AppState, org_id: Uuid) -> Result<RoleSet, ApiError> {
    Ok(PgRoles::new(state.db.clone()).load(org_id).await?.set)
}

type RolesOfOrg = RoleService<PgRoles, crate::org::PgRoleHolders, PgSegregation, AuditTrail>;

fn roles(state: &Arc<AppState>) -> RolesOfOrg {
    RoleService {
        repository: PgRoles::new(state.db.clone()),
        holders: crate::org::PgRoleHolders(state.clone()),
        segregation: PgSegregation::new(state.db.clone()),
        audit: AuditTrail::new(state.db.clone()),
    }
}

fn roles_admin(
    state: &Arc<AppState>,
) -> RoleAdminService<
    PgRoles,
    crate::org::PgRoleHolders,
    PgSegregation,
    AuditTrail,
    PgRoleWriter<crate::org::PgRoleMembers>,
> {
    RoleAdminService {
        roles: roles(state),
        writer: PgRoleWriter::new(state.db.clone(), crate::org::PgRoleMembers),
    }
}

/// Sujeito de quem pede (ou 404).
async fn actor_subject(state: &AppState, org_id: Uuid, user: Uuid) -> Result<Subject, ApiError> {
    let (role_id, department_id) = crate::org::member_subject(&state.db, org_id, user)
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Subject {
        role_id,
        department_id,
    })
}

/// Sem escalada ao atribuir `role_id` (ADR-0008 §5).
pub(crate) async fn ensure_can_assign(
    state: &AppState,
    org_id: Uuid,
    actor: Uuid,
    role_id: Uuid,
) -> Result<(), ApiError> {
    let subject = actor_subject(state, org_id, actor).await?;
    let set = load_role_set_db(state, org_id).await?;
    authz::validate_assignment(&set, role_id, subject)?;
    Ok(())
}

pub(crate) async fn ensure_can_assign_system(
    state: &AppState,
    org_id: Uuid,
    actor: Uuid,
    role: SystemRole,
) -> Result<(), ApiError> {
    let role_id: Uuid =
        sqlx::query_scalar("SELECT id FROM org_roles WHERE org_id = $1 AND system_key = $2")
            .bind(org_id)
            .bind(role.key())
            .fetch_one(&state.db)
            .await?;
    ensure_can_assign(state, org_id, actor, role_id).await
}

async fn require_roles(
    state: &AppState,
    org_id: Uuid,
    user: Uuid,
) -> Result<crate::org::Grant, ApiError> {
    crate::org::require_capability(
        state,
        org_id,
        user,
        Capability::AdminManageRoles,
        ResourceScope::Organization,
    )
    .await
}

// ---------------------------------------------------------------------------
//  DTOs
// ---------------------------------------------------------------------------

fn audit_json(v: serde_json::Value) -> String {
    v.to_string()
}

// ---------------------------------------------------------------------------
//  Handlers — catálogo, papéis, matriz
// ---------------------------------------------------------------------------

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        catalog,
        list_roles,
        create_role,
        get_role,
        update_role,
        delete_role,
        duplicate_role,
        get_capabilities,
        put_capabilities,
        matrix,
        evaluate,
        my_capabilities,
        assign_role,
        list_sod_rules,
        create_sod_rule,
        get_sod_rule,
        update_sod_rule,
        delete_sod_rule,
        sod_violations,
        accept_risk,
        list_role_conflicts,
        resolve_role_conflict,
    ),
    components(schemas(
        CapabilityCatalog,
        CapabilityItem,
        Role,
        RolePage,
        RoleWithWarnings,
        RoleScopeDto,
        LimitDto,
        RoleLimitsDto,
        OdooSyncDto,
        SodWarning,
        ScopeReq,
        LimitsReq,
        CreateRoleReq,
        UpdateRoleReq,
        DuplicateRoleReq,
        RoleCapabilityRow,
        RoleCapabilities,
        PutCapabilitiesReq,
        MatrixRole,
        MatrixRow,
        PermissionMatrix,
        EvaluationReq,
        RoleRef,
        EvaluationItem,
        EvaluationResult,
        MyCapability,
        MyCapabilities,
        AssignRoleReq,
        RoleAssignment,
        SodRule,
        SodRulePage,
        SodRuleReq,
        UpdateSodRuleReq,
        SodViolation,
        SodViolationPage,
        RiskAcceptance,
        RiskAcceptanceReq,
        RoleConflict,
        RoleConflictPage,
        ResolveConflictReq,
    ))
)]
pub struct ApiDoc;

/// O catálogo fechado de capacidades (estático, igual para todas as orgs).
#[utoipa::path(
    get, path = "/api/capabilities", tag = "authorization",
    security(("session" = [])),
    responses((status = 200, body = CapabilityCatalog), (status = 401, body = crate::openapi::ErrorBody))
)]
pub async fn catalog(_auth: AuthUser) -> Json<CapabilityCatalog> {
    Json(CapabilityCatalog {
        catalog_version: authz::CATALOG_VERSION,
        values: vec!["allow", "deny", "inherit", "requires_approval"],
        items: Capability::ALL
            .into_iter()
            .map(|c| {
                let i = c.info();
                CapabilityItem {
                    code: i.code,
                    group: i.group,
                    group_label: i.group_label,
                    label: i.label,
                    hint: i.hint,
                    enforced: i.enforced,
                    enforced_at: i.enforced_at.to_vec(),
                    system_only: i.system_only,
                    approval_supported: i.approval_supported,
                }
            })
            .collect(),
    })
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    /// 1-100, omissão 50.
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

/// Papéis da org: os de sistema primeiro, depois os personalizados por nome.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/roles", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), PageQuery),
    responses(
        (status = 200, body = RolePage),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "sem `admin.manage_roles`"),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_roles(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<PageQuery>,
) -> Result<Json<RolePage>, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    let page = PageRequest {
        page_size: q.page_size,
        page_token: q.page_token,
    };
    Ok(Json(roles(&state).list(&caller, page).await?))
}

/// Cria um papel personalizado.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/roles", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = CreateRoleReq,
    responses(
        (status = 201, body = RoleWithWarnings, headers(("Location" = String))),
        (status = 400, body = crate::openapi::ErrorBody, description = "`role.invalid_name`, `authz.unknown_capability`, `authz.invalid_value`, `role.invalid_scope`, `role.inheritance_cycle`, `role.parent_not_found`, `role.invalid_odoo_group`"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "sem `admin.manage_roles`, ou `authz.escalation`"),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`role.duplicate_name` ou `role.duplicate_odoo_group`"),
        (status = 422, body = crate::openapi::ErrorBody, description = "`authz.capability_not_enforced`, `authz.system_only_capability`, `authz.approval_not_supported`, `role.limit_not_enforced`, `role.odoo_group_owner_forbidden`"),
    )
)]
pub async fn create_role(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<CreateRoleReq>,
) -> Result<Response, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    let made = roles_admin(&state).create(&caller, req).await?;
    let location = format!("/api/orgs/{org_id}/roles/{}", made.role.id);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(made),
    )
        .into_response())
}

/// Um papel.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/roles/{role_id}", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("role_id" = Uuid, Path)),
    responses(
        (status = 200, body = Role),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_role(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, role_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Role>, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    Ok(Json(roles(&state).get(&caller, role_id).await?))
}

/// Altera um papel personalizado.
#[utoipa::path(
    patch, path = "/api/orgs/{org_id}/roles/{role_id}", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("role_id" = Uuid, Path)),
    request_body = UpdateRoleReq,
    responses(
        (status = 200, body = RoleWithWarnings),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "`role.system_immutable`, `role.limit_not_enforced`, …"),
    )
)]
pub async fn update_role(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, role_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateRoleReq>,
) -> Result<Json<RoleWithWarnings>, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    let updated = roles_admin(&state).update(&caller, role_id, req).await?;
    Ok(Json(updated))
}

/// Apaga um papel personalizado. Com pessoas, exige `reassign_to` e passa-as
/// (e os convites pendentes) na mesma transacção.
#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/roles/{role_id}", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("role_id" = Uuid, Path), DeleteRoleQuery),
    responses(
        (status = 204),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "sem `admin.manage_roles`, ou reatribuir seria escalada"),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`role.has_children` (outro papel herda deste)"),
        (status = 422, body = crate::openapi::ErrorBody, description = "`role.system_immutable`, `role.reassignment_required`, `role.reassign_to_self`"),
    )
)]
pub async fn delete_role(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, role_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<DeleteRoleQuery>,
) -> Result<StatusCode, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    roles_admin(&state).delete(&caller, role_id, q).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Duplica um papel (de sistema ou personalizado) num personalizado novo.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/roles/{role_id}/duplicate", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("role_id" = Uuid, Path)),
    request_body = DuplicateRoleReq,
    responses(
        (status = 201, body = RoleWithWarnings, headers(("Location" = String))),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "`authz.escalation`"),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "duplicar o Proprietário (`role.duplicate_owner`)"),
    )
)]
pub async fn duplicate_role(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, role_id)): Path<(Uuid, Uuid)>,
    body: Option<Json<DuplicateRoleReq>>,
) -> Result<Response, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    let cmd = body.map(|b| b.0).unwrap_or_default();
    let made = roles_admin(&state).duplicate(&caller, role_id, cmd).await?;
    let location = format!("/api/orgs/{org_id}/roles/{}", made.role.id);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(made),
    )
        .into_response())
}

/// A coluna da matriz de um papel: valor gravado e decisão efectiva nos dois âmbitos.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/roles/{role_id}/capabilities", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("role_id" = Uuid, Path)),
    responses(
        (status = 200, body = RoleCapabilities),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_capabilities(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, role_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<RoleCapabilities>, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    Ok(Json(roles(&state).capabilities(&caller, role_id).await?))
}

/// Substitui a coluna da matriz de um papel personalizado.
#[utoipa::path(
    put, path = "/api/orgs/{org_id}/roles/{role_id}/capabilities", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("role_id" = Uuid, Path)),
    request_body = PutCapabilitiesReq,
    responses(
        (status = 200, body = RoleCapabilities),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "`authz.escalation`"),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "`role.system_immutable`, `authz.capability_not_enforced`, `authz.system_only_capability`, `authz.approval_not_supported`"),
    )
)]
pub async fn put_capabilities(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, role_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<PutCapabilitiesReq>,
) -> Result<Json<RoleCapabilities>, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    let written = roles_admin(&state)
        .put_capabilities(&caller, role_id, req)
        .await?;
    Ok(Json(written))
}

/// A matriz inteira (capacidades × papéis), em JSON ou CSV.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/permission-matrix", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), MatrixQuery),
    responses(
        (status = 200, body = PermissionMatrix, description = "JSON; com `format=csv`, `text/csv` com uma linha por capacidade e uma coluna por papel"),
        (status = 400, body = crate::openapi::ErrorBody, description = "`matrix.invalid_format`"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn matrix(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<MatrixQuery>,
) -> Result<Response, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    match q.format.as_deref() {
        None | Some("json") => Ok(Json(roles(&state).matrix(&caller).await?).into_response()),
        Some("csv") => {
            let headers = [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"matriz-de-permissoes.csv\"",
                ),
            ];
            let csv = roles(&state).matrix_csv(&caller).await?;
            Ok((StatusCode::OK, headers, csv).into_response())
        }
        Some(_) => Err(
            DomainError::invalid("matrix.invalid_format", "format é json ou csv")
                .with_field("format", "json | csv")
                .into(),
        ),
    }
}

/// Simular utilizador: avaliação SÓ DE LEITURA das capacidades de uma pessoa, com
/// o porquê. Nunca emite sessão nem token, nunca executa em nome de ninguém.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/authorization/evaluations", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = EvaluationReq,
    responses(
        (status = 200, body = EvaluationResult),
        (status = 400, body = crate::openapi::ErrorBody, description = "`authz.unknown_capability`"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "sem `admin.manage_roles`"),
        (status = 404, body = crate::openapi::ErrorBody, description = "a pessoa não é membro activo desta org (`member.not_found`)"),
    )
)]
pub async fn evaluate(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<EvaluationReq>,
) -> Result<Json<EvaluationResult>, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    Ok(Json(roles(&state).evaluate(&caller, req).await?))
}

/// As minhas capacidades nesta org (para a UI gatear botões). Qualquer membro activo.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/members/me/capabilities", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = MyCapabilities),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn my_capabilities(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<MyCapabilities>, ApiError> {
    let own = roles(&state).own_capabilities(org_id, auth.user_id).await?;
    Ok(Json(own))
}

/// A decisão de `admin.manage_accounts` sobre uma pessoa: o âmbito é o
/// departamento DELA (um papel de departamento só gere o seu).
pub(crate) async fn require_accounts_over(
    state: &AppState,
    org_id: Uuid,
    actor: Uuid,
    target_department: Option<Uuid>,
) -> Result<crate::org::Grant, ApiError> {
    let scope = match target_department {
        Some(d) => ResourceScope::Department { department_id: d },
        None => ResourceScope::Organization,
    };
    crate::org::require_capability(state, org_id, actor, Capability::AdminManageAccounts, scope)
        .await
}

/// Atribui um papel a uma pessoa (sem escalada; último dono; `owner` só por `owner`).
#[utoipa::path(
    put, path = "/api/orgs/{org_id}/members/{user_id}/role", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("user_id" = Uuid, Path)),
    request_body = AssignRoleReq,
    responses(
        (status = 200, body = RoleAssignment),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "sem `admin.manage_accounts`, `authz.escalation`, `role.owner_assignment`"),
        (status = 404, body = crate::openapi::ErrorBody, description = "`member.not_found`, `role.not_found`"),
        (status = 409, body = crate::openapi::ErrorBody, description = "`role.last_owner`"),
        (status = 422, body = crate::openapi::ErrorBody, description = "`member.not_active`, `role.service_account`"),
    )
)]
pub async fn assign_role(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, user_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<AssignRoleReq>,
) -> Result<Json<RoleAssignment>, ApiError> {
    let (changed, name) =
        assign_role_as(&state, org_id, auth.user_id, user_id, req.role_id).await?;
    Ok(Json(RoleAssignment {
        user_id,
        role_id: req.role_id,
        role_name: name,
        changed,
    }))
}

/// Caminho único de atribuição manual (usado também pelas acções em massa).
pub(crate) async fn assign_role_as(
    state: &AppState,
    org_id: Uuid,
    actor: Uuid,
    user_id: Uuid,
    role_id: Uuid,
) -> Result<(bool, String), ApiError> {
    let target = crate::org::member_subject(&state.db, org_id, user_id).await?;
    // O âmbito é o da pessoa-alvo; um estranho à org responde como membro inexistente.
    require_accounts_over(state, org_id, actor, target.and_then(|t| t.1)).await?;
    let Some((before_role, _)) = target else {
        return Err(DomainError::not_found("member.not_found").into());
    };
    ensure_can_assign(state, org_id, actor, role_id).await?;
    let mut tx = state.db.begin().await?;
    let changed =
        crate::org::set_member_role_tx(&mut tx, org_id, user_id, role_id, "manual").await?;
    tx.commit()
        .await
        .map_err(crate::org::map_member_write_error)?;
    let set = load_role_set_db(state, org_id).await?;
    let name = set.get(role_id).map(|r| r.name.clone()).unwrap_or_default();
    if changed {
        crate::audit::log(
            &state.db,
            Some(org_id),
            actor,
            "member.role_changed",
            &audit_json(serde_json::json!({"user_id": user_id,
                "before": {"role_id": before_role, "role_name": set.get(before_role).map(|r| r.name.clone())},
                "after": {"role_id": role_id, "role_name": name}})),
        )
        .await;
    }
    Ok((changed, name))
}

// ---------------------------------------------------------------------------
//  Segregação de funções
// ---------------------------------------------------------------------------

/// Os papéis e as pessoas, onde já viviam.
struct Organization(Arc<AppState>);

#[async_trait::async_trait]
impl rules::RolesAndPeople for Organization {
    async fn roles(&self, org_id: Uuid) -> Result<RoleSet, DomainError> {
        let loaded = load_role_set_db(&self.0, org_id).await;
        loaded.map_err(to_domain)
    }

    async fn people(
        &self,
        org_id: Uuid,
        role_id: Option<Uuid>,
    ) -> Result<Vec<rules::Person>, DomainError> {
        let found = crate::org::active_member_subjects(&self.0.db, org_id, role_id).await;
        let person = |(user_id, username, email, role_id, department_id)| rules::Person {
            user_id,
            username,
            email,
            role_id,
            department_id,
        };
        Ok(found.map_err(to_domain)?.into_iter().map(person).collect())
    }
}

fn segregation(
    state: &Arc<AppState>,
) -> SegregationService<PgSegregation, Organization, AuditTrail> {
    SegregationService {
        repository: PgSegregation::new(state.db.clone()),
        organization: Organization(state.clone()),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Quem gere os papéis desta organização.
async fn roles_manager(state: &AppState, org_id: Uuid, user: Uuid) -> Result<Caller, ApiError> {
    require_roles(state, org_id, user).await?;
    Ok(Caller::verified(user, org_id))
}

/// Regras de segregação de funções.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/sod-rules", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), PageQuery),
    responses((status = 200, body = SodRulePage), (status = 401, body = crate::openapi::ErrorBody),
              (status = 403, body = crate::openapi::ErrorBody), (status = 404, body = crate::openapi::ErrorBody))
)]
pub async fn list_sod_rules(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<PageQuery>,
) -> Result<Json<SodRulePage>, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    let page = PageRequest {
        page_size: q.page_size,
        page_token: q.page_token,
    };
    Ok(Json(segregation(&state).list(&caller, page).await?))
}

/// Cria uma regra.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/sod-rules", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = SodRuleReq,
    responses((status = 201, body = SodRule, headers(("Location" = String))),
              (status = 400, body = crate::openapi::ErrorBody, description = "`sod.too_few_capabilities`, `authz.unknown_capability`, `sod.unknown_role`, `sod.invalid_name`"),
              (status = 401, body = crate::openapi::ErrorBody), (status = 403, body = crate::openapi::ErrorBody),
              (status = 404, body = crate::openapi::ErrorBody), (status = 409, body = crate::openapi::ErrorBody))
)]
pub async fn create_sod_rule(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<SodRuleReq>,
) -> Result<Response, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    let rule = segregation(&state).create(&caller, req).await?;
    let location = format!("/api/orgs/{org_id}/sod-rules/{}", rule.id);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(rule),
    )
        .into_response())
}

/// Uma regra.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/sod-rules/{rule_id}", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("rule_id" = Uuid, Path)),
    responses((status = 200, body = SodRule), (status = 401, body = crate::openapi::ErrorBody),
              (status = 403, body = crate::openapi::ErrorBody), (status = 404, body = crate::openapi::ErrorBody))
)]
pub async fn get_sod_rule(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<SodRule>, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    Ok(Json(segregation(&state).get(&caller, id).await?))
}

/// Altera uma regra.
#[utoipa::path(
    patch, path = "/api/orgs/{org_id}/sod-rules/{rule_id}", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("rule_id" = Uuid, Path)),
    request_body = UpdateSodRuleReq,
    responses((status = 200, body = SodRule), (status = 400, body = crate::openapi::ErrorBody),
              (status = 401, body = crate::openapi::ErrorBody), (status = 403, body = crate::openapi::ErrorBody),
              (status = 404, body = crate::openapi::ErrorBody), (status = 409, body = crate::openapi::ErrorBody))
)]
pub async fn update_sod_rule(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateSodRuleReq>,
) -> Result<Json<SodRule>, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    Ok(Json(segregation(&state).update(&caller, id, req).await?))
}

/// Apaga uma regra (e as aceitações de risco dela).
#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/sod-rules/{rule_id}", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("rule_id" = Uuid, Path)),
    responses((status = 204), (status = 401, body = crate::openapi::ErrorBody),
              (status = 403, body = crate::openapi::ErrorBody), (status = 404, body = crate::openapi::ErrorBody))
)]
pub async fn delete_sod_rule(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    segregation(&state).delete(&caller, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Pessoas activas que violam as regras (com as aceitações de risco válidas).
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/sod-violations", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), SodViolationQuery),
    responses((status = 200, body = SodViolationPage), (status = 401, body = crate::openapi::ErrorBody),
              (status = 403, body = crate::openapi::ErrorBody), (status = 404, body = crate::openapi::ErrorBody))
)]
pub async fn sod_violations(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<SodViolationQuery>,
) -> Result<Json<SodViolationPage>, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    Ok(Json(segregation(&state).violations(&caller, q).await?))
}

/// «Aceitar risco» para uma pessoa que viola a regra, com justificação auditada.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/sod-rules/{rule_id}/risk-acceptances", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("rule_id" = Uuid, Path)),
    request_body = RiskAcceptanceReq,
    responses((status = 201, body = RiskAcceptance),
              (status = 400, body = crate::openapi::ErrorBody, description = "`sod.justification_required`"),
              (status = 401, body = crate::openapi::ErrorBody), (status = 403, body = crate::openapi::ErrorBody),
              (status = 404, body = crate::openapi::ErrorBody),
              (status = 422, body = crate::openapi::ErrorBody, description = "`sod.not_violating`"))
)]
pub async fn accept_risk(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, rule_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<RiskAcceptanceReq>,
) -> Result<Response, ApiError> {
    let caller = roles_manager(&state, org_id, auth.user_id).await?;
    let accepted = segregation(&state)
        .accept_risk(&caller, rule_id, req)
        .await?;
    Ok((StatusCode::CREATED, Json(accepted)).into_response())
}

// ---------------------------------------------------------------------------
//  Conflitos de papel vindos do Odoo
// ---------------------------------------------------------------------------

/// Atribuir um papel, onde a regra da pertença já vivia.
struct Assignment(Arc<AppState>);

#[async_trait::async_trait]
impl RoleGrants for Assignment {
    async fn ensure_can_assign(
        &self,
        org_id: Uuid,
        actor: Uuid,
        role_id: Uuid,
    ) -> Result<(), DomainError> {
        ensure_can_assign(&self.0, org_id, actor, role_id)
            .await
            .map_err(to_domain)
    }

    async fn apply(&self, org_id: Uuid, user_id: Uuid, role_id: Uuid) -> Result<(), DomainError> {
        let mut tx = self.0.db.begin().await.map_err(DomainError::internal)?;
        crate::org::set_member_role_tx(&mut tx, org_id, user_id, role_id, "odoo_group")
            .await
            .map_err(to_domain)?;
        let done = tx.commit().await;
        done.map_err(|e| to_domain(crate::org::map_member_write_error(e)))
    }
}

fn role_conflicts(
    state: &Arc<AppState>,
) -> RoleConflictService<PgRoleConflicts, Assignment, AuditTrail> {
    RoleConflictService {
        repository: PgRoleConflicts::new(state.db.clone()),
        roles: Assignment(state.clone()),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Conflitos de papel que a sincronização do Odoo não decidiu sozinha.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/role-conflicts", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ConflictQuery),
    responses((status = 200, body = RoleConflictPage), (status = 400, body = crate::openapi::ErrorBody),
              (status = 401, body = crate::openapi::ErrorBody), (status = 403, body = crate::openapi::ErrorBody),
              (status = 404, body = crate::openapi::ErrorBody))
)]
pub async fn list_role_conflicts(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<ConflictQuery>,
) -> Result<Json<RoleConflictPage>, ApiError> {
    require_accounts_over(&state, org_id, auth.user_id, None).await?;
    let caller = Caller::verified(auth.user_id, org_id);
    Ok(Json(role_conflicts(&state).list(&caller, q).await?))
}

/// Decide um conflito: manter o papel actual ou aplicar o proposto pelo Odoo.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/role-conflicts/{conflict_id}/resolve", tag = "authorization",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("conflict_id" = Uuid, Path)),
    request_body = ResolveConflictReq,
    responses((status = 200, body = RoleConflict),
              (status = 400, body = crate::openapi::ErrorBody, description = "`role_conflict.invalid_decision`, `role_conflict.role_required`"),
              (status = 401, body = crate::openapi::ErrorBody),
              (status = 403, body = crate::openapi::ErrorBody, description = "`authz.escalation`"),
              (status = 404, body = crate::openapi::ErrorBody),
              (status = 409, body = crate::openapi::ErrorBody, description = "`role_conflict.not_pending`, `role.last_owner`"))
)]
pub async fn resolve_role_conflict(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, conflict_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<ResolveConflictReq>,
) -> Result<Json<RoleConflict>, ApiError> {
    require_accounts_over(&state, org_id, auth.user_id, None).await?;
    let caller = Caller::verified(auth.user_id, org_id);
    let resolved = role_conflicts(&state)
        .resolve(&caller, conflict_id, req)
        .await?;
    Ok(Json(resolved))
}
