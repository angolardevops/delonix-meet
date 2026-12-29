//! Chamadas: teste rápido, registo de chamadas externas e consumo do mês
//! (ADR-0009 §6–§7).
//!
//! - `POST /api/orgs/{org_id}/telephony/test-calls`                  «Ligar agora» (`202`, resultado real)
//! - `GET  /api/orgs/{org_id}/telephony/test-calls`                  últimos testes (o mais recente primeiro)
//! - `GET  /api/orgs/{org_id}/telephony/test-calls/{test_call_id}`   um teste (para acompanhar)
//! - `GET  /api/orgs/{org_id}/telephony/call-records`                CDRs paginados e filtrados
//! - `GET  /api/orgs/{org_id}/telephony/usage`                       consumo de um mês, por operadora
//!
//! «Enviar SMS» do teste rápido usa a rota que já existe
//! (`POST /api/orgs/{org_id}/sms/messages`): a mesma regra, o mesmo limite e a
//! mesma auditoria — não há uma segunda porta para o mesmo SMS.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use delonix_meet_application::call_log::CallHistoryService;
use delonix_meet_core::page::{Page, PageRequest};
use delonix_meet_domain::telephony::{call_log::NumberMask, ports::AfterAnswer};
use delonix_meet_facade::{
    call_log::{CallHistory, CallRecord, CallRecordPage, CallRecordSearch, Usage, UsageByTrunk},
    Caller,
};
use delonix_meet_store::telephony::call_log::PgCallLog;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    telephony_service::{
        finish_stale, mask_number, masked, place_call, CallPurpose, OutboundCall, OUTBOUND_COLUMNS,
    },
    AppState,
};

#[derive(Deserialize, utoipa::ToSchema)]
pub struct TestCallReq {
    pub number: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OutboundCallPage {
    pub items: Vec<OutboundCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    at: DateTime<Utc>,
    id: Uuid,
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        create_test_call,
        list_test_calls,
        get_test_call,
        list_call_records,
        usage
    ),
    components(schemas(
        TestCallReq,
        OutboundCall,
        OutboundCallPage,
        CallRecord,
        CallRecordPage,
        Usage,
        UsageByTrunk
    ))
)]
pub struct ApiDoc;

/// «Ligar agora»: liga pelo plano de marcação e mede o atendimento. Devolve
/// logo a tentativa (`dialing`); o resultado — atendida e em quantos ms, ou a
/// causa — lê-se em `GET …/test-calls/{id}`. Nunca liga a números de
/// emergência. Limitado por organização.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/telephony/test-calls", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = TestCallReq,
    responses(
        (status = 202, body = OutboundCall, description = "A tocar; acompanhar pelo id."),
        (status = 400, body = crate::openapi::ErrorBody, description = "`telephony.invalid_number`"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "`telephony.not_configured`, `telephony.test_call_emergency_refused`, `telephony.number_blocked`, `telephony.no_matching_rule`, `telephony.destination_not_external`, `telephony.no_available_trunk`, `telephony.channels_exhausted`"),
        (status = 429, body = crate::openapi::ErrorBody, description = "`telephony.call_rate_limited`"),
    )
)]
pub async fn create_test_call(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<TestCallReq>,
) -> Result<(StatusCode, Json<OutboundCall>), ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    let call = place_call(
        &state,
        org_id,
        auth.user_id,
        &req.number,
        AfterAnswer::TestTone { secs: 3 },
        CallPurpose::QuickTest,
        None,
    )
    .await?;
    Ok((StatusCode::ACCEPTED, Json(call)))
}

/// Últimos testes rápidos, do mais recente para o mais antigo.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/test-calls", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), PageQuery),
    responses(
        (status = 200, body = OutboundCallPage),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_test_calls(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<PageQuery>,
) -> Result<Json<OutboundCallPage>, ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    finish_stale(&state, org_id).await?;
    let page = PageRequest {
        page_size: q.page_size,
        page_token: q.page_token,
    };
    let size = page.size();
    let cursor: Option<Cursor> = page.cursor()?;
    let rows: Vec<OutboundCall> = sqlx::query_as(&format!(
        "SELECT {OUTBOUND_COLUMNS} FROM telephony_outbound_calls
          WHERE org_id = $1 AND purpose = 'quick_test'
            AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3))
          ORDER BY created_at DESC, id DESC LIMIT $4"
    ))
    .bind(org_id)
    .bind(cursor.as_ref().map(|c| c.at))
    .bind(cursor.as_ref().map(|c| c.id).unwrap_or_default())
    .bind(size as i64 + 1)
    .fetch_all(&state.db)
    .await?;
    let p = Page::from_overfetch(rows, size, |c| Cursor {
        at: c.created_at,
        id: c.id,
    });
    Ok(Json(OutboundCallPage {
        items: p.items.into_iter().map(|c| masked(&state, c)).collect(),
        next_page_token: p.next_page_token,
    }))
}

/// Um teste rápido.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/test-calls/{test_call_id}", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("test_call_id" = Uuid, Path)),
    responses(
        (status = 200, body = OutboundCall),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_test_call(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<OutboundCall>, ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    finish_stale(&state, org_id).await?;
    let c: OutboundCall = sqlx::query_as(&format!(
        "SELECT {OUTBOUND_COLUMNS} FROM telephony_outbound_calls
          WHERE id = $1 AND org_id = $2 AND purpose = 'quick_test'"
    ))
    .bind(id)
    .bind(org_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or(ApiError::NotFound)?;
    Ok(Json(masked(&state, c)))
}

// ============================================================
//  Registo de chamadas (CDR)
// ============================================================

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CallRecordQuery {
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
    /// `inbound` | `outbound`.
    pub direction: Option<String>,
    pub trunk_id: Option<Uuid>,
    /// Um resultado (ver `CallRecord.outcome`).
    pub outcome: Option<String>,
    /// Início (inclusive), RFC 3339.
    pub since: Option<DateTime<Utc>>,
    /// Fim (exclusivo), RFC 3339.
    pub until: Option<DateTime<Utc>>,
    /// Sala.
    pub room_code: Option<String>,
}

struct Mask<'a>(&'a AppState);

impl NumberMask for Mask<'_> {
    fn mask(&self, number: &str) -> String {
        mask_number(self.0, number)
    }
}

fn history(state: &AppState) -> CallHistoryService<PgCallLog, Mask<'_>> {
    CallHistoryService {
        log: PgCallLog {
            db: state.db.clone(),
        },
        mask: Mask(state),
    }
}

/// Só um administrador da organização passa daqui (`org.administer`).
async fn admin(state: &AppState, org_id: Uuid, user_id: Uuid) -> Result<Caller, ApiError> {
    crate::org::require_admin_pub(state, org_id, user_id).await?;
    Ok(Caller::verified(user_id, org_id))
}

/// Chamadas externas da org, da mais recente para a mais antiga. Filtros
/// exactos (`direction`, `trunk_id`, `outcome`, `since`/`until`,
/// `room_code`); a pesquisa livre do motor da ADR-0007 entra quando ele estiver
/// nesta linha (ver ADR-0009 §6).
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/call-records", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), CallRecordQuery),
    responses(
        (status = 200, body = CallRecordPage),
        (status = 400, body = crate::openapi::ErrorBody, description = "`page.invalid_token`, `search.page_token_mismatch`, `telephony.invalid_filter`"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_call_records(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<CallRecordQuery>,
) -> Result<Json<CallRecordPage>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let search = CallRecordSearch {
        direction: q.direction,
        trunk_id: q.trunk_id,
        outcome: q.outcome,
        since: q.since,
        until: q.until,
        room_code: q.room_code,
    };
    let page = PageRequest {
        page_size: q.page_size,
        page_token: q.page_token,
    };
    let found = history(&state).records(&caller, search, page).await?;
    Ok(Json(found))
}

// ============================================================
//  Consumo do mês
// ============================================================

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct UsageQuery {
    /// `AAAA-MM`; omissão: o mês corrente no fuso.
    pub month: Option<String>,
}

/// Consumo de um mês a partir dos CDRs de saída, ao preço em vigor em cada
/// chamada (congelado na ingestão).
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/usage", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), UsageQuery),
    responses(
        (status = 200, body = Usage),
        (status = 400, body = crate::openapi::ErrorBody, description = "`telephony.invalid_month`"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn usage(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<UsageQuery>,
) -> Result<Json<Usage>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(history(&state).usage(&caller, q.month).await?))
}
