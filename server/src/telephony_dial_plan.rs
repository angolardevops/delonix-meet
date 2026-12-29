//! Plano de marcação da organização (ADR-0009 §3).
//!
//! - `GET  /api/orgs/{org_id}/telephony/dial-plan`        o plano (regras ordenadas)
//! - `PUT  /api/orgs/{org_id}/telephony/dial-plan`        substitui o plano INTEIRO
//! - `POST /api/orgs/{org_id}/telephony/dial-plan/test`   número → regra, operadora, reserva, gravado, custo
//!
//! O pedido original falava em `dial-plan:test`; a convenção do repo
//! (`docs/reference/api-routes.md`) é o método personalizado como segmento
//! (`/rotate-key`, `/start`), e foi essa a seguida.
//!
//! As regras e o invariante de emergência vivem em
//! `delonix_meet_domain::telephony::dial_plan`; aqui fica só o HTTP.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    Json,
};
use delonix_meet_application::dial_plan::DialPlanService;
use delonix_meet_facade::{
    dial_plan::{
        DialPlan, DialPlans, DialRuleDto, MatchedRule, PutDialPlanReq, TestNumberReq,
        TestNumberResp, TrunkSummary,
    },
    Caller,
};
use delonix_meet_store::telephony::routing::PgRouting;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    seiva_ports::AuditTrail,
    telephony_service::{numbering, routing},
    AppState,
};

fn service(state: &AppState) -> DialPlanService<PgRouting, AuditTrail> {
    DialPlanService {
        routing: routing(state),
        numbering: numbering(state),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Só um administrador da organização passa daqui (`org.administer`).
async fn admin(state: &AppState, org_id: Uuid, user_id: Uuid) -> Result<Caller, ApiError> {
    crate::org::require_admin_pub(state, org_id, user_id).await?;
    Ok(Caller::verified(user_id, org_id))
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(get_plan, put_plan, test_number),
    components(schemas(
        DialPlan,
        DialRuleDto,
        PutDialPlanReq,
        TestNumberReq,
        TestNumberResp,
        MatchedRule,
        TrunkSummary
    ))
)]
pub struct ApiDoc;

/// O plano de marcação.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/dial-plan", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = DialPlan),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_plan(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<DialPlan>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).get(&caller).await?))
}

/// Substitui o plano inteiro (a ordem é o significado). Valida tudo antes de
/// escrever; a gravação é atómica.
#[utoipa::path(
    put, path = "/api/orgs/{org_id}/telephony/dial-plan", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = PutDialPlanReq,
    responses(
        (status = 200, body = DialPlan),
        (status = 400, body = crate::openapi::ErrorBody, description = "`telephony.invalid_pattern`, `telephony.emergency_never_recorded`, `telephony.emergency_cannot_be_blocked`, `telephony.unknown_trunk`, `telephony.rule_requires_trunk`, … (o campo `details[].field` diz a regra)"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn put_plan(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<PutDialPlanReq>,
) -> Result<Json<DialPlan>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).put(&caller, req).await?))
}

/// Método personalizado: que regra casa este número, por que operadora sai,
/// se é gravado e quanto custa o minuto. Não liga.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/telephony/dial-plan/test", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = TestNumberReq,
    responses(
        (status = 200, body = TestNumberResp),
        (status = 400, body = crate::openapi::ErrorBody, description = "`telephony.invalid_number`"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn test_number(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<TestNumberReq>,
) -> Result<Json<TestNumberResp>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).test(&caller, req.number).await?))
}
