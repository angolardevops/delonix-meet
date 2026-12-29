//! Gateway de SMS (ADR-0005) — fila, encaminhamento e as duas superfícies.
//!
//! - **Consola (BFF)**: `/api/orgs/{org_id}/sms/*`, sessão. Gateways, rota e o
//!   envio para um número escrito (`{to}`) são só do administrador da org:
//!   enviar SMS custa dinheiro — é superfície de fraude, como o dial-in. O envio
//!   a um CONTACTO (`{user_id}`) resolve o número no servidor e segue a política
//!   da org (`/sms/policy`) e o consentimento da pessoa (ADR-0005 §Contactos).
//! - **Agente USB**: `/api/sms/agent/*`, token `dlxg_` do gateway. O agente corre
//!   na máquina onde o telefone está ligado e liga para fora; o servidor nunca
//!   vê USB (imagem distroless, pod K8s).
//! - **Operadores**: um worker reclama as mensagens `operator` e envia-as por
//!   SMPP (`sms_smpp.rs`) com as credenciais do ambiente.
//!
//! Entrega no máximo uma vez: uma mensagem reclamada que não é confirmada passa
//! a `failed` e nunca volta à fila (ver o ADR para o porquê).

use axum::{
    extract::{FromRequestParts, Path, Query, State},
    http::{header, request::Parts, HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    sms_codec::{self, CodecError},
    sms_smpp::SmppLink,
    AppState,
};

/// Um dispositivo ou gateway sem relatório há mais do que isto está desligado.
const ONLINE_WINDOW_SECS: i64 = 30;
/// Intervalo de relatório pedido ao agente.
const AGENT_POLL_SECS: u64 = 5;
/// Uma mensagem USB não reclamada ou não confirmada ao fim disto falha.
const STALE_MINUTES: i64 = 10;
const CLAIM_BATCH: i64 = 5;
const MAX_DEVICES_PER_REPORT: usize = 64;
/// SMS por utilizador numa org, por janela. O da org (30/min) continua por cima.
pub const USER_SENDS_PER_WINDOW: u32 = 5;
pub const USER_SEND_WINDOW_SECS: u64 = 60;
/// Lembretes de reunião: um varrimento a cada 10 passos do worker (20 s).
const REMINDER_SWEEP_TICKS: u64 = 10;

// ============================================================
//  Operadores e plano de numeração
// ============================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Unitel,
    Movicel,
    Africell,
}

/// Prefixos móveis angolanos por operador. **A CONFIRMAR com a publicação do
/// regulador** antes de qualquer demonstração a um operador (ADR-0005). É a
/// única tabela: a consola lê-a daqui.
const NUMBERING_PLAN: [(Operator, &str, &[&str]); 3] = [
    (Operator::Unitel, "Unitel", &["92", "93", "94"]),
    (Operator::Movicel, "Movicel", &["91", "99"]),
    (Operator::Africell, "Africell", &["95"]),
];

impl Operator {
    pub fn as_str(self) -> &'static str {
        match self {
            Operator::Unitel => "unitel",
            Operator::Movicel => "movicel",
            Operator::Africell => "africell",
        }
    }

    fn label(self) -> &'static str {
        NUMBERING_PLAN
            .iter()
            .find(|(o, _, _)| *o == self)
            .map(|(_, l, _)| *l)
            .unwrap_or("")
    }

    fn parse(s: &str) -> Option<Operator> {
        NUMBERING_PLAN
            .iter()
            .map(|(o, _, _)| *o)
            .find(|o| o.as_str() == s)
    }
}

/// Normaliza um número móvel angolano para E.164. Aceita `923 000 000`,
/// `+244 923-000-000`, `00244923000000`. Outros países ficam de fora nesta fase.
pub fn normalize_msisdn(input: &str) -> Result<String, ApiError> {
    let compact: String = input
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '.' | '(' | ')'))
        .collect();
    let digits = if let Some(rest) = compact.strip_prefix('+') {
        rest.to_string()
    } else if let Some(rest) = compact.strip_prefix("00") {
        rest.to_string()
    } else if compact.len() == 9 {
        format!("244{compact}")
    } else {
        compact
    };
    let national = digits.strip_prefix("244").unwrap_or("");
    if national.len() == 9
        && national.starts_with('9')
        && national.bytes().all(|b| b.is_ascii_digit())
    {
        Ok(format!("+{digits}"))
    } else {
        Err(ApiError::Unprocessable(
            "nesta fase só números móveis angolanos: +244 9XX XXX XXX".into(),
        ))
    }
}

/// Um valor de telefone vindo do directório (Odoo). O Odoo manda `false` num
/// campo vazio, e um integrador antigo nem manda o campo — são coisas
/// diferentes: `Absent` não mexe no número, `Empty` apaga o que veio do Odoo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectoryField {
    Absent,
    Empty,
    Value(String),
}

impl DirectoryField {
    pub fn from_json(v: Option<&serde_json::Value>) -> DirectoryField {
        match v {
            None | Some(serde_json::Value::Null) => DirectoryField::Absent,
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                DirectoryField::Value(s.trim().to_string())
            }
            Some(_) => DirectoryField::Empty,
        }
    }
}

/// O que a sincronização faz ao telefone de um membro.
#[derive(Debug, PartialEq, Eq)]
pub enum DirectoryPhone {
    /// O directório não disse nada: não se toca.
    Untouched,
    /// Grava (ou apaga, com `None`) — sujeito à regra `manual` de `org.rs`.
    Set(Option<String>),
    /// Havia número(s), nenhum utilizável (ex.: fora de Angola). Não se grava
    /// e não se apaga; sai no relatório.
    Rejected(String),
}

/// Telemóvel primeiro (`mobile_phone`), depois o de serviço (`work_phone`): é o
/// que recebe SMS. A validação é a do envio — não se guarda o que não se envia.
pub fn phone_from_directory(mobile: &DirectoryField, work: &DirectoryField) -> DirectoryPhone {
    if matches!(
        (mobile, work),
        (DirectoryField::Absent, DirectoryField::Absent)
    ) {
        return DirectoryPhone::Untouched;
    }
    let mut rejected = None;
    for field in [mobile, work] {
        if let DirectoryField::Value(raw) = field {
            match normalize_msisdn(raw) {
                Ok(e164) => return DirectoryPhone::Set(Some(e164)),
                Err(e) => rejected = rejected.or(Some(e.to_string())),
            }
        }
    }
    match rejected {
        Some(reason) => DirectoryPhone::Rejected(reason),
        None => DirectoryPhone::Set(None),
    }
}

/// Operador de um número já normalizado.
pub fn operator_for(e164: &str) -> Option<Operator> {
    let national = e164.strip_prefix("+244")?;
    NUMBERING_PLAN
        .iter()
        .find(|(_, _, prefixes)| prefixes.iter().any(|p| national.starts_with(p)))
        .map(|(o, _, _)| *o)
}

/// Ligação SMPP configurada para o operador, se houver e for válida.
fn operator_link(state: &AppState, op: Operator) -> Option<SmppLink> {
    let raw = match op {
        Operator::Unitel => state.config.sms_unitel_smpp.as_deref(),
        Operator::Movicel => state.config.sms_movicel_smpp.as_deref(),
        Operator::Africell => state.config.sms_africell_smpp.as_deref(),
    }?;
    let ca_file = match op {
        Operator::Unitel => state.config.sms_unitel_smpp_ca.clone(),
        Operator::Movicel => state.config.sms_movicel_smpp_ca.clone(),
        Operator::Africell => state.config.sms_africell_smpp_ca.clone(),
    };
    Some(SmppLink::parse(raw).ok()?.with_ca_file(ca_file))
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OperatorInfo {
    operator: &'static str,
    label: &'static str,
    prefixes: Vec<&'static str>,
    configured: bool,
}

fn operators_info(state: &AppState) -> Vec<OperatorInfo> {
    NUMBERING_PLAN
        .iter()
        .map(|(op, label, prefixes)| OperatorInfo {
            operator: op.as_str(),
            label,
            prefixes: prefixes.to_vec(),
            configured: operator_link(state, *op).is_some(),
        })
        .collect()
}

// ============================================================
//  Consola — gateways
// ============================================================

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct GatewayInfo {
    id: Uuid,
    name: String,
    prefix: String,
    created_at: DateTime<Utc>,
    last_seen_at: Option<DateTime<Utc>>,
    online: bool,
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        list_gateways,
        create_gateway,
        revoke_gateway,
        list_devices,
        get_route,
        put_route,
        list_messages,
        get_message,
        send_message,
        overview,
        agent_put_devices,
        agent_claim,
        agent_result,
        get_policy,
        put_policy,
        put_member_phone,
        get_preferences,
        put_preferences
    ),
    components(schemas(
        OperatorInfo,
        GatewayInfo,
        CreateGatewayReq,
        CreatedGateway,
        DeviceInfo,
        RouteInfo,
        PutRouteReq,
        Message,
        MessagePage,
        SendReq,
        DeviceReport,
        BalanceReport,
        SmsOverview,
        SmsChannel,
        SmsTotals,
        DevicesReq,
        DevicesResp,
        ClaimedMessage,
        ClaimResp,
        ResultReq,
        PolicyBody,
        PhoneReq,
        PhoneResp,
        SmsPreferences,
        SmsPreferencesReq,
        crate::org::MemberPhone
    ))
)]
pub struct ApiDoc;

#[utoipa::path(
    get, path = "/api/orgs/{org_id}/sms/gateways", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = Vec<GatewayInfo>),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_gateways(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<Vec<GatewayInfo>>, ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    let rows = sqlx::query_as::<_, GatewayInfo>(
        "SELECT id, name, token_prefix AS prefix, created_at, last_seen_at,
                COALESCE(last_seen_at > now() - make_interval(secs => $2), false) AS online
         FROM sms_gateway WHERE org_id = $1 AND revoked_at IS NULL
         ORDER BY created_at",
    )
    .bind(org_id)
    .bind(ONLINE_WINDOW_SECS as f64)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateGatewayReq {
    #[serde(default)]
    name: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CreatedGateway {
    id: Uuid,
    name: String,
    prefix: String,
    /// Só devolvido AGORA; guarda-se o SHA-256.
    token: String,
}

#[utoipa::path(
    post, path = "/api/orgs/{org_id}/sms/gateways", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = CreateGatewayReq,
    responses(
        (status = 201, body = CreatedGateway, description = "O token `dlxg_` sai UMA vez."),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn create_gateway(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<CreateGatewayReq>,
) -> Result<impl IntoResponse, ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    let name: String = req.name.trim().chars().take(60).collect();
    let name = if name.is_empty() {
        "Gateway USB".to_string()
    } else {
        name
    };
    let token = crate::crypto::random_token("dlxg_");
    let prefix: String = token.chars().take(13).collect();
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO sms_gateway (org_id, name, token_prefix, token_hash, created_by)
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(org_id)
    .bind(&name)
    .bind(&prefix)
    .bind(crate::crypto::sha256_hex(&token))
    .bind(auth.user_id)
    .fetch_one(&state.db)
    .await?;
    crate::audit::log(
        &state.db,
        Some(org_id),
        auth.user_id,
        "sms.gateway.created",
        &id.to_string(),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        [(
            header::LOCATION,
            format!("/api/orgs/{org_id}/sms/gateways/{id}"),
        )],
        Json(CreatedGateway {
            id,
            name,
            prefix,
            token,
        }),
    ))
}

#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/sms/gateways/{gateway_id}", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("gateway_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Revogado."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn revoke_gateway(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, gateway_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    let mut tx = state.db.begin().await?;
    let done = sqlx::query(
        "UPDATE sms_gateway SET revoked_at = now()
         WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL",
    )
    .bind(gateway_id)
    .bind(org_id)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    // Os dispositivos saem com ele: a rota da org deixa de apontar para um
    // telefone que já ninguém pode alcançar (ON DELETE SET NULL).
    sqlx::query("DELETE FROM sms_device WHERE gateway_id = $1")
        .bind(gateway_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    crate::audit::log(
        &state.db,
        Some(org_id),
        auth.user_id,
        "sms.gateway.revoked",
        &gateway_id.to_string(),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

// ============================================================
//  Consola — dispositivos e rota
// ============================================================

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct DeviceInfo {
    id: Uuid,
    gateway_id: Uuid,
    gateway_name: String,
    device_key: String,
    vendor_id: String,
    product_id: String,
    manufacturer: Option<String>,
    product: Option<String>,
    serial: Option<String>,
    kind: String,
    transport: String,
    port: Option<String>,
    capable: bool,
    reason: Option<String>,
    operator_name: Option<String>,
    signal_percent: Option<i32>,
    last_seen_at: DateTime<Utc>,
    online: bool,
    selected: bool,
}

#[utoipa::path(
    get, path = "/api/orgs/{org_id}/sms/devices", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = Vec<DeviceInfo>),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_devices(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<Vec<DeviceInfo>>, ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    let rows = sqlx::query_as::<_, DeviceInfo>(
        "SELECT d.id, d.gateway_id, g.name AS gateway_name, d.device_key, d.vendor_id,
                d.product_id, d.manufacturer, d.product, d.serial, d.kind, d.transport,
                d.port, d.capable, d.reason, d.operator_name, d.signal_percent,
                d.last_seen_at,
                d.last_seen_at > now() - make_interval(secs => $2) AS online,
                COALESCE(r.device_id = d.id, false) AS selected
         FROM sms_device d
         JOIN sms_gateway g ON g.id = d.gateway_id AND g.revoked_at IS NULL
         LEFT JOIN sms_org_route r ON r.org_id = d.org_id
         WHERE d.org_id = $1
         ORDER BY d.last_seen_at DESC",
    )
    .bind(org_id)
    .bind(ONLINE_WINDOW_SECS as f64)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RouteInfo {
    device_id: Option<Uuid>,
    operators: Vec<OperatorInfo>,
}

async fn route_info(state: &AppState, org_id: Uuid) -> Result<RouteInfo, ApiError> {
    let device_id: Option<Uuid> =
        sqlx::query_scalar("SELECT device_id FROM sms_org_route WHERE org_id = $1")
            .bind(org_id)
            .fetch_optional(&state.db)
            .await?
            .flatten();
    Ok(RouteInfo {
        device_id,
        operators: operators_info(state),
    })
}

#[utoipa::path(
    get, path = "/api/orgs/{org_id}/sms/route", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = RouteInfo),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_route(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<RouteInfo>, ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    Ok(Json(route_info(&state, org_id).await?))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PutRouteReq {
    device_id: Option<Uuid>,
}

#[utoipa::path(
    put, path = "/api/orgs/{org_id}/sms/route", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = PutRouteReq,
    responses(
        (status = 200, body = RouteInfo),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn put_route(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<PutRouteReq>,
) -> Result<Json<RouteInfo>, ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    if let Some(device_id) = req.device_id {
        // Só um dispositivo DESTA org, de um gateway não revogado. De outra org
        // é 404: não se confirma que existe.
        let capable: Option<(bool, Option<String>)> = sqlx::query_as(
            "SELECT d.capable, d.reason FROM sms_device d
             JOIN sms_gateway g ON g.id = d.gateway_id AND g.revoked_at IS NULL
             WHERE d.id = $1 AND d.org_id = $2",
        )
        .bind(device_id)
        .bind(org_id)
        .fetch_optional(&state.db)
        .await?;
        match capable {
            None => return Err(ApiError::NotFound),
            Some((false, reason)) => {
                return Err(ApiError::Unprocessable(reason.unwrap_or_else(|| {
                    "este dispositivo não consegue enviar SMS".into()
                })))
            }
            Some((true, _)) => {}
        }
    }
    sqlx::query(
        "INSERT INTO sms_org_route (org_id, device_id, updated_by, updated_at)
         VALUES ($1, $2, $3, now())
         ON CONFLICT (org_id) DO UPDATE
         SET device_id = EXCLUDED.device_id, updated_by = EXCLUDED.updated_by, updated_at = now()",
    )
    .bind(org_id)
    .bind(req.device_id)
    .bind(auth.user_id)
    .execute(&state.db)
    .await?;
    let target = req
        .device_id
        .map(|d| d.to_string())
        .unwrap_or_else(|| "nenhum".into());
    crate::audit::log(
        &state.db,
        Some(org_id),
        auth.user_id,
        "sms.route.updated",
        &target,
    )
    .await;
    Ok(Json(route_info(&state, org_id).await?))
}

// ============================================================
//  Consola — mensagens
// ============================================================

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct Message {
    id: Uuid,
    #[sqlx(rename = "to_e164")]
    to: String,
    body: String,
    encoding: String,
    segments: i32,
    route: String,
    operator: Option<String>,
    device_id: Option<Uuid>,
    status: String,
    error: Option<String>,
    provider_ref: Option<String>,
    created_at: DateTime<Utc>,
    sent_at: Option<DateTime<Utc>>,
    /// `direct` (admin, número escrito) | `contact` | `meeting_invite` | `meeting_reminder`.
    purpose: String,
    /// O contacto resolvido no servidor; `null` no modo `to`.
    recipient_user_id: Option<Uuid>,
    meeting_id: Option<Uuid>,
    created_by: Option<Uuid>,
}

impl Message {
    /// A vista de quem NÃO é admin: o número do destinatário é dado pessoal que
    /// o membro não escreveu e não tem de conhecer.
    fn for_member(mut self) -> Self {
        self.to = mask_msisdn(&self.to);
        self
    }
}

/// `+244923111222` → `+244*******22`. Mantém o país e os dois últimos dígitos,
/// o suficiente para distinguir duas mensagens sem revelar o número.
pub fn mask_msisdn(e164: &str) -> String {
    let (cc, rest) = match e164.strip_prefix("+244") {
        Some(r) => ("+244", r),
        None => ("", e164),
    };
    let n = rest.chars().count();
    let keep = if n > 4 { 2 } else { 0 };
    let tail: String = rest.chars().skip(n - keep).collect();
    format!("{cc}{}{tail}", "*".repeat(n - keep))
}

const MESSAGE_COLUMNS: &str = "id, to_e164, body, encoding, segments, route, operator, device_id,
     status, error, provider_ref, created_at, sent_at, purpose, recipient_user_id, meeting_id,
     created_by";

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    page_size: Option<i64>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct MessagePage {
    items: Vec<Message>,
    /// Sempre `null` por agora: só se servem as mais recentes. O campo existe
    /// para o contrato não mudar quando o cursor chegar.
    next_page_token: Option<String>,
}

/// Papel de quem pede nesta org; um não-membro é `404` (não se confirma a org).
async fn caller_role(state: &AppState, org_id: Uuid, user_id: Uuid) -> Result<Role, ApiError> {
    match crate::org::role_in_org(state, org_id, user_id).await? {
        Some(r) if r == "admin" => Ok(Role::Admin),
        Some(_) => Ok(Role::Member),
        None => Err(ApiError::NotFound),
    }
}

/// Admin vê as mensagens da org; um membro vê só as que ELE enviou, com o
/// número mascarado — é assim que acompanha o estado do SMS que mandou.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/sms/messages", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), PageQuery),
    responses(
        (status = 200, body = MessagePage),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_messages(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<PageQuery>,
) -> Result<Json<MessagePage>, ApiError> {
    let role = caller_role(&state, org_id, auth.user_id).await?;
    let page_size = q.page_size.unwrap_or(50);
    if !(1..=100).contains(&page_size) {
        return Err(ApiError::BadRequest(
            "page_size tem de estar entre 1 e 100".into(),
        ));
    }
    let items = sqlx::query_as::<_, Message>(&format!(
        "SELECT {MESSAGE_COLUMNS} FROM sms_message
         WHERE org_id = $1 AND ($3 OR created_by = $4)
         ORDER BY created_at DESC LIMIT $2"
    ))
    .bind(org_id)
    .bind(page_size)
    .bind(role == Role::Admin)
    .bind(auth.user_id)
    .fetch_all(&state.db)
    .await?;
    let items = match role {
        Role::Admin => items,
        Role::Member => items.into_iter().map(Message::for_member).collect(),
    };
    Ok(Json(MessagePage {
        items,
        next_page_token: None,
    }))
}

#[utoipa::path(
    get, path = "/api/orgs/{org_id}/sms/messages/{message_id}", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("message_id" = Uuid, Path)),
    responses(
        (status = 200, body = Message),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_message(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, message_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Message>, ApiError> {
    let role = caller_role(&state, org_id, auth.user_id).await?;
    let m = sqlx::query_as::<_, Message>(&format!(
        "SELECT {MESSAGE_COLUMNS} FROM sms_message
         WHERE id = $1 AND org_id = $2 AND ($3 OR created_by = $4)"
    ))
    .bind(message_id)
    .bind(org_id)
    .bind(role == Role::Admin)
    .bind(auth.user_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or(ApiError::NotFound)?;
    Ok(Json(match role {
        Role::Admin => m,
        Role::Member => m.for_member(),
    }))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct SendReq {
    /// Modo admin: número escrito à mão.
    #[serde(default)]
    to: Option<String>,
    /// Modo contacto: o servidor resolve o número do membro. O cliente NUNCA
    /// manda o número neste modo.
    #[serde(default)]
    user_id: Option<Uuid>,
    body: String,
    #[serde(default = "auto_route")]
    route: String,
}
fn auto_route() -> String {
    "auto".into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Admin,
    Member,
}

/// Política da org para SMS a contactos (`organizations.sms_send_policy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendPolicy {
    Admins,
    Members,
}

impl SendPolicy {
    pub fn parse(s: &str) -> SendPolicy {
        // Fail-closed: um valor que não se reconhece é o mais restritivo.
        if s == "members" {
            SendPolicy::Members
        } else {
            SendPolicy::Admins
        }
    }
}

/// A quem se envia, decidido pela forma do pedido.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Number(String),
    Contact(Uuid),
}

/// Exactamente um de `to` e `user_id`. Os dois juntos são recusados: aceitar o
/// `to` ao lado do `user_id` era deixar o cliente escolher o número no modo
/// contacto, que é exactamente o que este modo existe para impedir.
pub fn parse_target(to: Option<&str>, user_id: Option<Uuid>) -> Result<Target, ApiError> {
    match (to.map(str::trim).filter(|t| !t.is_empty()), user_id) {
        (Some(_), Some(_)) => Err(ApiError::BadRequest(
            "sms.target_ambiguous: envia `to` OU `user_id`, nunca os dois".into(),
        )),
        (Some(t), None) => Ok(Target::Number(t.to_string())),
        (None, Some(u)) => Ok(Target::Contact(u)),
        (None, None) => Err(ApiError::BadRequest(
            "sms.target_missing: falta `to` ou `user_id`".into(),
        )),
    }
}

/// Quem pode enviar o quê. O número escrito à mão é só de admin, sempre: é o
/// modo que alcança qualquer telefone, e portanto o de fraude.
pub fn may_send(target: &Target, role: Role, policy: SendPolicy) -> bool {
    match (target, role) {
        (_, Role::Admin) => true,
        (Target::Number(_), Role::Member) => false,
        (Target::Contact(_), Role::Member) => policy == SendPolicy::Members,
    }
}

/// Para que é o SMS — decide que consentimento conta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Direct,
    Contact,
    MeetingInvite,
    MeetingReminder,
}

impl Purpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Purpose::Direct => "direct",
            Purpose::Contact => "contact",
            Purpose::MeetingInvite => "meeting_invite",
            Purpose::MeetingReminder => "meeting_reminder",
        }
    }
}

/// Porque é que um membro não recebe. Os códigos são estáveis: a UI e os
/// testes lêem-nos, a mensagem por extenso pode mudar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    OptedOut,
    NoPhone,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::OptedOut => "sms.recipient_opted_out",
            Refusal::NoPhone => "sms.recipient_no_phone",
        }
    }

    pub fn into_api_error(self) -> ApiError {
        match self {
            Refusal::OptedOut => ApiError::Conflict(format!(
                "{}: a pessoa desligou estes SMS no perfil",
                self.code()
            )),
            Refusal::NoPhone => ApiError::Unprocessable(format!(
                "{}: a pessoa não tem telemóvel registado nesta organização",
                self.code()
            )),
        }
    }
}

/// O número a usar para este membro e este propósito, ou porque não. O
/// consentimento vem ANTES do número: quem desligou não é «sem telefone».
pub fn recipient_phone(r: &crate::org::SmsRecipient, purpose: Purpose) -> Result<&str, Refusal> {
    let opted_out = match purpose {
        Purpose::Contact => r.sms_contact_opt_out,
        Purpose::MeetingInvite | Purpose::MeetingReminder => r.sms_meeting_opt_out,
        Purpose::Direct => false,
    };
    if opted_out {
        return Err(Refusal::OptedOut);
    }
    r.phone_e164.as_deref().ok_or(Refusal::NoPhone)
}

/// Um SMS de contacto chega de um remetente `DELONIX`: sem o nome de quem o
/// escreveu, quem recebe não sabe de quem é.
pub fn contact_body(sender: &str, body: &str) -> String {
    let sender: String = sender.trim().chars().take(40).collect();
    format!("{sender} (Delonix Meet): {}", body.trim())
}

/// A rota escolhida para uma mensagem, decidida no pedido e gravada.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Operator(Operator),
    Usb(Uuid),
}

/// Regra de encaminhamento (ADR-0005), pura para se testar sem base de dados.
pub fn decide(
    requested: &str,
    operator: Option<Operator>,
    operator_configured: bool,
    usb_device: Option<Uuid>,
) -> Result<Decision, String> {
    let (want_operator, want_usb) = match requested {
        "auto" => (true, true),
        "operator" => (true, false),
        "usb" => (false, true),
        _ => return Err("route tem de ser auto, usb ou operator".into()),
    };
    if want_operator && operator_configured {
        if let Some(op) = operator {
            return Ok(Decision::Operator(op));
        }
    }
    if want_usb {
        if let Some(d) = usb_device {
            return Ok(Decision::Usb(d));
        }
    }
    let op_reason = match operator {
        Some(op) => format!("a ligação à {} não está contratada", op.label()),
        None => "o número não corresponde a nenhum operador conhecido".into(),
    };
    let usb_reason = "não há dispositivo USB seleccionado, capaz e ligado";
    Err(match requested {
        "operator" => format!("sem rota: {op_reason}"),
        "usb" => format!("sem rota: {usb_reason}"),
        _ => format!("sem rota: {op_reason} e {usb_reason}"),
    })
}

/// Mensagem pronta a gravar: codificada e encaminhada.
pub(crate) struct Planned {
    to: String,
    body: String,
    encoding: &'static str,
    segments: i32,
    route: &'static str,
    operator: Option<Operator>,
    device_id: Option<Uuid>,
}

/// Valida o corpo e decide a rota — SEM gastar quota. Um pedido que vai ser
/// recusado não pode consumir o limite de quem o fez.
pub(crate) async fn plan(
    state: &AppState,
    org_id: Uuid,
    to_e164: &str,
    body: &str,
    requested_route: &str,
) -> Result<Planned, ApiError> {
    let encoded = sms_codec::encode(body).map_err(|e| match e {
        CodecError::InvalidNumber => ApiError::BadRequest(e.to_string()),
        _ => ApiError::Unprocessable(e.to_string()),
    })?;
    let operator = operator_for(to_e164);
    let configured = operator.is_some_and(|op| operator_link(state, op).is_some());
    let usb_device: Option<Uuid> = sqlx::query_scalar(
        "SELECT d.id FROM sms_org_route r
         JOIN sms_device d ON d.id = r.device_id AND d.capable
         JOIN sms_gateway g ON g.id = d.gateway_id AND g.revoked_at IS NULL
         WHERE r.org_id = $1 AND d.last_seen_at > now() - make_interval(secs => $2)",
    )
    .bind(org_id)
    .bind(ONLINE_WINDOW_SECS as f64)
    .fetch_optional(&state.db)
    .await?;
    let requested = requested_route.trim();
    let decision = decide(requested, operator, configured, usb_device).map_err(|reason| {
        if matches!(requested, "auto" | "usb" | "operator") {
            ApiError::Unprocessable(reason)
        } else {
            ApiError::BadRequest(reason)
        }
    })?;
    let (route, device_id) = match decision {
        Decision::Operator(_) => ("operator", None),
        Decision::Usb(d) => ("usb", Some(d)),
    };
    Ok(Planned {
        to: to_e164.to_string(),
        body: body.to_string(),
        encoding: encoded.encoding.as_str(),
        segments: encoded.parts.len() as i32,
        route,
        operator,
        device_id,
    })
}

/// Quem, porquê e com que chave uma mensagem planeada entra na fila.
pub(crate) struct Origin {
    pub org_id: Uuid,
    pub created_by: Option<Uuid>,
    pub purpose: Purpose,
    pub recipient_user_id: Option<Uuid>,
    pub meeting_id: Option<Uuid>,
    pub idempotency_key: Option<String>,
}

/// Grava na fila. `None` quando a chave de idempotência já existia (a mensagem
/// que ganhou lê-se com `find_by_idempotency_key`).
pub(crate) async fn insert(
    state: &AppState,
    origin: &Origin,
    p: &Planned,
) -> Result<Option<Message>, ApiError> {
    Ok(sqlx::query_as::<_, Message>(&format!(
        "INSERT INTO sms_message
             (org_id, created_by, to_e164, body, encoding, segments, route, operator, device_id,
              idempotency_key, purpose, recipient_user_id, meeting_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
         ON CONFLICT (org_id, idempotency_key) WHERE idempotency_key IS NOT NULL DO NOTHING
         RETURNING {MESSAGE_COLUMNS}"
    ))
    .bind(origin.org_id)
    .bind(origin.created_by)
    .bind(&p.to)
    .bind(&p.body)
    .bind(p.encoding)
    .bind(p.segments)
    .bind(p.route)
    .bind(p.operator.map(Operator::as_str))
    .bind(p.device_id)
    .bind(origin.idempotency_key.as_deref())
    .bind(origin.purpose.as_str())
    .bind(origin.recipient_user_id)
    .bind(origin.meeting_id)
    .fetch_optional(&state.db)
    .await?)
}

/// `POST /api/orgs/{org_id}/sms/messages` — dois modos:
///
/// - `{to, body}`: número escrito, **só admin**.
/// - `{user_id, body}`: contacto — membro ACTIVO desta org, número resolvido no
///   servidor, sujeito à política da org (`sms_send_policy`) e ao consentimento
///   da pessoa.
///
/// Ordem: quem pede → forma do pedido → permissão → idempotência → destinatário
/// → corpo e rota → quota. Tudo o que recusa corre antes de gastar quota.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/sms/messages", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = "Repetir com a mesma chave devolve a mesma mensagem.")),
    request_body = SendReq,
    responses(
        (status = 202, body = Message, description = "Aceite na fila."),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "Sem rota ou dispositivo."),
        (status = 429, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn send_message(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<SendReq>,
) -> Result<impl IntoResponse, ApiError> {
    let role = caller_role(&state, org_id, auth.user_id).await?;
    let target = parse_target(req.to.as_deref(), req.user_id)?;
    if req.body.trim().is_empty() {
        return Err(ApiError::Unprocessable("a mensagem está vazia".into()));
    }
    let policy: String =
        sqlx::query_scalar("SELECT sms_send_policy FROM organizations WHERE id = $1")
            .bind(org_id)
            .fetch_one(&state.db)
            .await?;
    if !may_send(&target, role, SendPolicy::parse(&policy)) {
        return Err(ApiError::Forbidden);
    }

    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|k| !k.is_empty());
    if idempotency_key.is_some_and(|k| k.len() > 128) {
        return Err(ApiError::BadRequest(
            "Idempotency-Key com mais de 128 caracteres".into(),
        ));
    }
    let view = |m: Message| match role {
        Role::Admin => m,
        Role::Member => m.for_member(),
    };
    // Uma repetição com a mesma chave devolve a mesma mensagem e não gasta quota.
    // A chave é da org: um membro que acerte na chave de OUTRA pessoa não lê a
    // mensagem dela.
    if let Some(key) = idempotency_key {
        if let Some(m) = find_by_idempotency_key(&state, org_id, key).await? {
            if role == Role::Member && m.created_by != Some(auth.user_id) {
                return Err(ApiError::Conflict(
                    "sms.idempotency_key_in_use: a chave já foi usada por outra pessoa".into(),
                ));
            }
            return Ok((StatusCode::ACCEPTED, Json(view(m))));
        }
    }

    let (to, body, purpose, recipient_user_id) = match &target {
        Target::Number(raw) => (
            normalize_msisdn(raw)?,
            req.body.clone(),
            Purpose::Direct,
            None,
        ),
        Target::Contact(user_id) => {
            let recipient = crate::org::sms_recipients(&state, org_id, &[*user_id])
                .await?
                .into_iter()
                .next()
                // Outra org, arquivado ou inexistente: não se confirma qual.
                .ok_or(ApiError::NotFound)?;
            let phone = recipient_phone(&recipient, Purpose::Contact)
                .map_err(Refusal::into_api_error)?
                .to_string();
            let sender: String = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
                .bind(auth.user_id)
                .fetch_one(&state.db)
                .await?;
            (
                phone,
                contact_body(&sender, &req.body),
                Purpose::Contact,
                Some(*user_id),
            )
        }
    };
    let planned = plan(&state, org_id, &to, &body, &req.route).await?;

    if !state
        .sms_user_limiter
        .check(&format!("{org_id}:{}", auth.user_id))
        || !state.sms_send_limiter.check(&org_id.to_string())
    {
        return Err(ApiError::TooManyRequests);
    }

    let origin = Origin {
        org_id,
        created_by: Some(auth.user_id),
        purpose,
        recipient_user_id,
        meeting_id: None,
        idempotency_key: idempotency_key.map(str::to_string),
    };
    let message = match insert(&state, &origin, &planned).await? {
        Some(m) => m,
        // Corrida entre dois pedidos com a mesma chave: ganhou o outro.
        None => find_by_idempotency_key(&state, org_id, idempotency_key.unwrap_or_default())
            .await?
            .ok_or_else(|| ApiError::internal("mensagem idempotente desaparecida"))?,
    };
    // O alvo é o id: o número de telefone é dado pessoal e a auditoria é imutável.
    crate::audit::log(
        &state.db,
        Some(org_id),
        auth.user_id,
        if purpose == Purpose::Contact {
            "sms.contact_queued"
        } else {
            "sms.queued"
        },
        &message.id.to_string(),
    )
    .await;
    Ok((StatusCode::ACCEPTED, Json(view(message))))
}

/// A mesma fila, com a forma da porta `SmsGateways` da telefonia (ADR-0009) e
/// usada pelo SMS com PIN da frente D (ADR-0010). Constrói-se sobre `plan` e
/// `insert` — as MESMAS regras de codificação, encaminhamento e idempotência
/// que a consola usa em `send_message`; não há aqui um segundo caminho para a
/// fila. Quem chama já decidiu a autorização e já normalizou o número em E.164.
pub(crate) async fn enqueue(
    state: &AppState,
    org_id: Uuid,
    actor_id: Uuid,
    to_e164: &str,
    body: &str,
    route: &str,
    idempotency_key: Option<&str>,
) -> Result<delonix_meet_domain::telephony::ports::SmsQueued, ApiError> {
    if idempotency_key.is_some_and(|k| k.len() > 128) {
        return Err(ApiError::BadRequest(
            "Idempotency-Key com mais de 128 caracteres".into(),
        ));
    }
    if body.trim().is_empty() {
        return Err(ApiError::Unprocessable("a mensagem está vazia".into()));
    }
    // Repetir com a mesma chave devolve a mesma mensagem e não gasta quota.
    if let Some(key) = idempotency_key {
        if let Some(m) = find_by_idempotency_key(state, org_id, key).await? {
            return Ok(queued(&m));
        }
    }
    let to = normalize_msisdn(to_e164)?;
    let planned = plan(state, org_id, &to, body, route).await?;
    if !state
        .sms_user_limiter
        .check(&format!("{org_id}:{actor_id}"))
        || !state.sms_send_limiter.check(&org_id.to_string())
    {
        return Err(ApiError::TooManyRequests);
    }
    let origin = Origin {
        org_id,
        created_by: Some(actor_id),
        purpose: Purpose::Direct,
        recipient_user_id: None,
        meeting_id: None,
        idempotency_key: idempotency_key.map(str::to_string),
    };
    let message = match insert(state, &origin, &planned).await? {
        Some(m) => m,
        // Corrida entre dois pedidos com a mesma chave: ganhou o outro.
        None => find_by_idempotency_key(state, org_id, idempotency_key.unwrap_or_default())
            .await?
            .ok_or_else(|| ApiError::internal("mensagem idempotente desaparecida"))?,
    };
    crate::audit::log(
        &state.db,
        Some(org_id),
        actor_id,
        "sms.queued",
        &message.id.to_string(),
    )
    .await;
    Ok(queued(&message))
}

fn queued(m: &Message) -> delonix_meet_domain::telephony::ports::SmsQueued {
    delonix_meet_domain::telephony::ports::SmsQueued {
        message_id: m.id,
        status: m.status.clone(),
        route: m.route.clone(),
    }
}

pub(crate) async fn find_by_idempotency_key(
    state: &AppState,
    org_id: Uuid,
    key: &str,
) -> Result<Option<Message>, ApiError> {
    Ok(sqlx::query_as::<_, Message>(&format!(
        "SELECT {MESSAGE_COLUMNS} FROM sms_message WHERE org_id = $1 AND idempotency_key = $2"
    ))
    .bind(org_id)
    .bind(key)
    .fetch_optional(&state.db)
    .await?)
}

// ============================================================
//  Política da org: quem envia SMS a contactos
// ============================================================

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub struct PolicyBody {
    /// `admins` | `members`.
    send_policy: String,
}

/// `GET /api/orgs/{org_id}/sms/policy` — qualquer membro lê (a UI decide se
/// mostra «Enviar SMS»); só o admin muda.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/sms/policy", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização.")),
    responses(
        (status = 200, body = PolicyBody, description = "Qualquer membro lê; a UI decide se mostra «Enviar SMS»."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_policy(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<PolicyBody>, ApiError> {
    caller_role(&state, org_id, auth.user_id).await?;
    let send_policy: String =
        sqlx::query_scalar("SELECT sms_send_policy FROM organizations WHERE id = $1")
            .bind(org_id)
            .fetch_one(&state.db)
            .await?;
    Ok(Json(PolicyBody { send_policy }))
}

/// `PUT /api/orgs/{org_id}/sms/policy` `{send_policy}` — singleton, só admin.
/// Um valor desconhecido é RECUSADO: é uma permissão, e ignorá-lo em silêncio
/// deixava o admin a julgar que a tinha mudado.
#[utoipa::path(
    put, path = "/api/orgs/{org_id}/sms/policy", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização.")),
    request_body = PolicyBody,
    responses(
        (status = 200, body = PolicyBody),
        (status = 400, body = crate::openapi::ErrorBody, description = "`send_policy` desconhecido: é recusado, não ignorado."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn put_policy(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<PolicyBody>,
) -> Result<Json<PolicyBody>, ApiError> {
    if caller_role(&state, org_id, auth.user_id).await? != Role::Admin {
        return Err(ApiError::Forbidden);
    }
    let policy = req.send_policy.trim();
    if !matches!(policy, "admins" | "members") {
        return Err(ApiError::BadRequest(
            "send_policy tem de ser admins ou members".into(),
        ));
    }
    sqlx::query("UPDATE organizations SET sms_send_policy = $1 WHERE id = $2")
        .bind(policy)
        .bind(org_id)
        .execute(&state.db)
        .await?;
    crate::audit::log(
        &state.db,
        Some(org_id),
        auth.user_id,
        "sms.policy_updated",
        policy,
    )
    .await;
    Ok(Json(PolicyBody {
        send_policy: policy.to_string(),
    }))
}

// ============================================================
//  Telefone do membro e consentimento
// ============================================================

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PhoneReq {
    /// Número (qualquer forma que `normalize_msisdn` aceite) ou `null` para apagar.
    #[serde(default)]
    phone: Option<String>,
    /// `true` apaga e devolve o campo à sincronização do directório.
    #[serde(default)]
    follow_directory: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PhoneResp {
    user_id: Uuid,
    phone: Option<String>,
    phone_source: Option<&'static str>,
}

/// `PUT /api/orgs/{org_id}/members/{user_id}/phone` — o próprio ou um admin.
/// A validação é a mesma do envio (`normalize_msisdn`): não se guarda um número
/// que o encaminhamento não sabe usar.
#[utoipa::path(
    put, path = "/api/orgs/{org_id}/members/{user_id}/phone", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização."), ("user_id" = Uuid, Path, description = "Membro.")),
    request_body = PhoneReq,
    responses(
        (status = 200, body = PhoneResp),
        (status = 400, body = crate::openapi::ErrorBody, description = "Número que o encaminhamento não sabe usar."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn put_member_phone(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, user_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<PhoneReq>,
) -> Result<Json<PhoneResp>, ApiError> {
    let role = caller_role(&state, org_id, auth.user_id).await?;
    if role != Role::Admin && user_id != auth.user_id {
        return Err(ApiError::Forbidden);
    }
    let write = match (req.follow_directory, req.phone.as_deref().map(str::trim)) {
        (true, Some(p)) if !p.is_empty() => {
            return Err(ApiError::BadRequest(
                "follow_directory apaga o número: não o envies com `phone`".into(),
            ))
        }
        (true, _) => crate::org::PhoneWrite::FollowDirectory,
        (false, None) | (false, Some("")) => crate::org::PhoneWrite::Manual(None),
        (false, Some(p)) => crate::org::PhoneWrite::Manual(Some(normalize_msisdn(p)?)),
    };
    let resp = match &write {
        crate::org::PhoneWrite::Manual(p) => PhoneResp {
            user_id,
            phone: p.clone(),
            phone_source: Some("manual"),
        },
        crate::org::PhoneWrite::FollowDirectory => PhoneResp {
            user_id,
            phone: None,
            phone_source: None,
        },
    };
    if !crate::org::set_member_phone(&state, org_id, user_id, write).await? {
        return Err(ApiError::NotFound);
    }
    // Sem o número: a trilha é imutável e o número é dado pessoal.
    crate::audit::log(
        &state.db,
        Some(org_id),
        auth.user_id,
        "member.phone_updated",
        &user_id.to_string(),
    )
    .await;
    Ok(Json(resp))
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SmsPreferences {
    contact_opt_out: bool,
    meeting_opt_out: bool,
    /// O telefone do próprio em cada org activa (editável pela rota acima).
    phones: Vec<crate::org::MemberPhone>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct SmsPreferencesReq {
    contact_opt_out: Option<bool>,
    meeting_opt_out: Option<bool>,
}

async fn load_preferences(state: &AppState, user_id: Uuid) -> Result<SmsPreferences, ApiError> {
    let (contact_opt_out, meeting_opt_out): (bool, bool) =
        sqlx::query_as("SELECT sms_contact_opt_out, sms_meeting_opt_out FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&state.db)
            .await?;
    Ok(SmsPreferences {
        contact_opt_out,
        meeting_opt_out,
        phones: crate::org::member_phones_of_user(state, user_id).await?,
    })
}

/// `GET /api/users/me/sms-preferences`
#[utoipa::path(
    get, path = "/api/users/me/sms-preferences", tag = "sms",
    security(("session" = [])),
    responses(
        (status = 200, body = SmsPreferences),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_preferences(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<SmsPreferences>, ApiError> {
    Ok(Json(load_preferences(&state, auth.user_id).await?))
}

/// `PUT /api/users/me/sms-preferences` — o consentimento é da PESSOA, vale em
/// todas as orgs, e só ela o muda (não há rota de admin para isto).
#[utoipa::path(
    put, path = "/api/users/me/sms-preferences", tag = "sms",
    security(("session" = [])),
    request_body = SmsPreferencesReq,
    responses(
        (status = 200, body = SmsPreferences),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn put_preferences(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<SmsPreferencesReq>,
) -> Result<Json<SmsPreferences>, ApiError> {
    sqlx::query(
        "UPDATE users SET sms_contact_opt_out = COALESCE($2, sms_contact_opt_out),
                          sms_meeting_opt_out = COALESCE($3, sms_meeting_opt_out)
         WHERE id = $1",
    )
    .bind(auth.user_id)
    .bind(req.contact_opt_out)
    .bind(req.meeting_opt_out)
    .execute(&state.db)
    .await?;
    Ok(Json(load_preferences(&state, auth.user_id).await?))
}

// ============================================================
//  Agente USB — autenticação e superfície
// ============================================================

/// Pedido autenticado por token de gateway (`Authorization: Bearer dlxg_…`).
pub struct SmsGatewayAuth {
    pub gateway_id: Uuid,
    pub org_id: Uuid,
}

impl FromRequestParts<Arc<AppState>> for SmsGatewayAuth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, ApiError> {
        let token = crate::auth::bearer_token(&parts.headers)
            .filter(|t| t.starts_with("dlxg_"))
            .ok_or(ApiError::Unauthorized)?;
        let row: Option<(Uuid, Uuid)> = sqlx::query_as(
            "UPDATE sms_gateway SET last_seen_at = now()
             WHERE token_hash = $1 AND revoked_at IS NULL
             RETURNING id, org_id",
        )
        .bind(crate::crypto::sha256_hex(token))
        .fetch_optional(&state.db)
        .await?;
        let (gateway_id, org_id) = row.ok_or(ApiError::Unauthorized)?;
        Ok(SmsGatewayAuth { gateway_id, org_id })
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct DeviceReport {
    device_key: String,
    vendor_id: String,
    product_id: String,
    manufacturer: Option<String>,
    product: Option<String>,
    serial: Option<String>,
    kind: String,
    transport: String,
    port: Option<String>,
    capable: bool,
    reason: Option<String>,
    operator_name: Option<String>,
    signal_percent: Option<i32>,
    /// Bateria de um telefone-gateway (0-100), se o agente a lê.
    #[serde(default)]
    battery_percent: Option<i32>,
    /// Saldo do SIM, se o agente o consulta (USSD). Ausente mantém o último.
    #[serde(default)]
    balance: Option<BalanceReport>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct BalanceReport {
    /// Decimal (`"2140.00"`).
    amount: String,
    /// `AOA` | `USD`.
    currency: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct DevicesReq {
    devices: Vec<DeviceReport>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DevicesResp {
    poll_interval_secs: u64,
}

fn clip(s: Option<String>) -> Option<String> {
    s.map(|v| v.chars().take(200).collect::<String>())
        .filter(|v| !v.is_empty())
}

/// Substitui o inventário deste gateway. Um dispositivo que deixa de aparecer
/// NÃO é apagado — fica desligado (`online: false`) e mantém a selecção, para
/// que tirar e voltar a ligar o cabo não obrigue a escolher outra vez.
#[utoipa::path(
    put, path = "/api/integrations/sms-agent/v1/devices", tag = "sms",
    security(("api_key" = [])),
    request_body = DevicesReq,
    responses(
        (status = 200, body = DevicesResp),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, description = "Token `dlxg_` inválido ou revogado.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn agent_put_devices(
    State(state): State<Arc<AppState>>,
    gw: SmsGatewayAuth,
    Json(req): Json<DevicesReq>,
) -> Result<Json<DevicesResp>, ApiError> {
    if req.devices.len() > MAX_DEVICES_PER_REPORT {
        return Err(ApiError::BadRequest(format!(
            "no máximo {MAX_DEVICES_PER_REPORT} dispositivos por relatório"
        )));
    }
    let mut tx = state.db.begin().await?;
    for d in req.devices {
        const KINDS: [&str; 5] = [
            "modem",
            "android_adb",
            "android_mtp",
            "mass_storage_modem",
            "unknown",
        ];
        const TRANSPORTS: [&str; 3] = ["at_serial", "modemmanager", "none"];
        if d.device_key.is_empty() || d.device_key.len() > 200 {
            return Err(ApiError::BadRequest("device_key inválido".into()));
        }
        if !KINDS.contains(&d.kind.as_str()) || !TRANSPORTS.contains(&d.transport.as_str()) {
            return Err(ApiError::BadRequest(
                "kind ou transport desconhecido".into(),
            ));
        }
        // Um dispositivo sem transporte não é capaz, diga o agente o que disser.
        let capable = d.capable && d.transport != "none";
        // Saldo: só se vier bem formado; um valor ilegível não apaga o último.
        let balance = d.balance.as_ref().and_then(|b| {
            use delonix_meet_domain::telephony::money::{parse_amount_e4, Currency};
            Some((
                parse_amount_e4(&b.amount).ok()?,
                Currency::parse(&b.currency).ok()?,
            ))
        });
        sqlx::query(
            "INSERT INTO sms_device
                 (gateway_id, org_id, device_key, vendor_id, product_id, manufacturer, product,
                  serial, kind, transport, port, capable, reason, operator_name, signal_percent, last_seen_at,
                  battery_percent, balance_e4, balance_currency, balance_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, now(),
                     $16, $17, $18, CASE WHEN $17::bigint IS NULL THEN NULL ELSE now() END)
             ON CONFLICT (gateway_id, device_key) DO UPDATE SET
                 vendor_id = EXCLUDED.vendor_id, product_id = EXCLUDED.product_id,
                 manufacturer = EXCLUDED.manufacturer, product = EXCLUDED.product,
                 serial = EXCLUDED.serial, kind = EXCLUDED.kind, transport = EXCLUDED.transport,
                 port = EXCLUDED.port, capable = EXCLUDED.capable, reason = EXCLUDED.reason,
                 operator_name = EXCLUDED.operator_name, signal_percent = EXCLUDED.signal_percent,
                 last_seen_at = now(), battery_percent = EXCLUDED.battery_percent,
                 balance_e4 = COALESCE(EXCLUDED.balance_e4, sms_device.balance_e4),
                 balance_currency = COALESCE(EXCLUDED.balance_currency, sms_device.balance_currency),
                 balance_at = COALESCE(EXCLUDED.balance_at, sms_device.balance_at)",
        )
        .bind(gw.gateway_id)
        .bind(gw.org_id)
        .bind(&d.device_key)
        .bind(d.vendor_id.chars().take(8).collect::<String>())
        .bind(d.product_id.chars().take(8).collect::<String>())
        .bind(clip(d.manufacturer))
        .bind(clip(d.product))
        .bind(clip(d.serial))
        .bind(&d.kind)
        .bind(&d.transport)
        .bind(clip(d.port))
        .bind(capable)
        .bind(clip(d.reason))
        .bind(clip(d.operator_name))
        .bind(d.signal_percent.map(|s| s.clamp(0, 100)))
        .bind(d.battery_percent.map(|b| b.clamp(0, 100)))
        .bind(balance.map(|b| b.0))
        .bind(balance.map(|b| b.1.as_str()))
        .execute(&mut *tx)
        .await?;
    }
    // Os que não se vêem há uma semana saem do inventário.
    sqlx::query(
        "DELETE FROM sms_device WHERE gateway_id = $1 AND last_seen_at < now() - interval '7 days'",
    )
    .bind(gw.gateway_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(DevicesResp {
        poll_interval_secs: AGENT_POLL_SECS,
    }))
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ClaimedMessage {
    id: Uuid,
    device_key: String,
    to: String,
    body: String,
    pdus: Vec<sms_codec::AtPdu>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ClaimResp {
    messages: Vec<ClaimedMessage>,
}

/// Referência de concatenação: estável por mensagem, para as partes baterem.
fn concat_reference(id: Uuid) -> u8 {
    id.as_bytes()[15]
}

#[utoipa::path(
    post, path = "/api/integrations/sms-agent/v1/claim", tag = "sms",
    security(("api_key" = [])),
    responses(
        (status = 200, body = ClaimResp),
        (status = 401, description = "Token `dlxg_` inválido ou revogado.", body = crate::openapi::ErrorBody),
    )
)]
// ESTA REIVINDICAÇÃO NÃO PASSA PELA PEÇA COMUM, DE PROPÓSITO.
//
// Comentário normal e não de documentação: este handler é uma rota, e o
// `utoipa` leva o `///` para o `summary`/`description` do OpenAPI público —
// uma nota de implementação sobre filas não tem nada que fazer na
// documentação que um integrador lê.
//
// Não é a oitava cópia do mesmo padrão: é outra forma. Junta `sms_device`,
// filtra pelo gateway AUTENTICADO e pela org do token — valores do pedido, não
// constantes da fila —, o `FOR UPDATE OF m2` aponta a um alias dentro da
// junção, e o `RETURNING` traz uma coluna da tabela juntada (`device_key`).
//
// A `delonix_meet_core::jobs::Queue` é de UMA tabela com predicados fixos.
// Fazê-la acomodar isto seria dar-lhe junções e parâmetros por chamada — um
// construtor de consultas, que é o que o desenho
// (`docs/desenho-2026-10-07-uma-fila-so.md`) disse para não fazer. Fica aqui,
// e o portão `check-filas-reivindicacao.sh` conhece-a pelo nome.
pub async fn agent_claim(
    State(state): State<Arc<AppState>>,
    gw: SmsGatewayAuth,
) -> Result<Json<ClaimResp>, ApiError> {
    // Só mensagens da org do token, dirigidas a um dispositivo DESTE gateway.
    let rows: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "UPDATE sms_message m SET status = 'claimed', claimed_at = now(), claimed_by = $1
         FROM sms_device d
         WHERE d.id = m.device_id
           AND m.id IN (
               SELECT m2.id FROM sms_message m2
               JOIN sms_device d2 ON d2.id = m2.device_id
               WHERE m2.org_id = $2 AND m2.route = 'usb' AND m2.status = 'queued'
                 AND d2.gateway_id = $1
               ORDER BY m2.created_at
               LIMIT $3
               FOR UPDATE OF m2 SKIP LOCKED)
         RETURNING m.id, d.device_key, m.to_e164, m.body",
    )
    .bind(gw.gateway_id)
    .bind(gw.org_id)
    .bind(CLAIM_BATCH)
    .fetch_all(&state.db)
    .await?;
    let mut messages = Vec::with_capacity(rows.len());
    for (id, device_key, to, body) in rows {
        // Foi codificado sem erro na criação; um erro aqui é defeito nosso.
        let enc = sms_codec::encode(&body).map_err(ApiError::internal)?;
        let pdus =
            sms_codec::at_pdus(&to, &enc, concat_reference(id)).map_err(ApiError::internal)?;
        messages.push(ClaimedMessage {
            id,
            device_key,
            to,
            body,
            pdus,
        });
    }
    Ok(Json(ClaimResp { messages }))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ResultReq {
    ok: bool,
    error: Option<String>,
    provider_ref: Option<String>,
}

#[utoipa::path(
    post, path = "/api/integrations/sms-agent/v1/messages/{message_id}/result", tag = "sms",
    security(("api_key" = [])),
    params(("message_id" = Uuid, Path)),
    request_body = ResultReq,
    responses(
        (status = 204, description = "Registado."),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 401, description = "Token `dlxg_` inválido ou revogado.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn agent_result(
    State(state): State<Arc<AppState>>,
    gw: SmsGatewayAuth,
    Path(message_id): Path<Uuid>,
    Json(req): Json<ResultReq>,
) -> Result<StatusCode, ApiError> {
    let done = sqlx::query(
        "UPDATE sms_message
         SET status = CASE WHEN $4 THEN 'sent' ELSE 'failed' END,
             sent_at = CASE WHEN $4 THEN now() END,
             error = $5, provider_ref = $6
         WHERE id = $1 AND org_id = $2 AND claimed_by = $3 AND status = 'claimed'",
    )
    .bind(message_id)
    .bind(gw.org_id)
    .bind(gw.gateway_id)
    .bind(req.ok)
    .bind(clip(req.error.filter(|_| !req.ok)))
    .bind(clip(req.provider_ref))
    .execute(&state.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

// ============================================================
//  Worker: operadores por SMPP e varrimento das mensagens paradas
// ============================================================

/// Arranca o worker. Pára sozinho quando o pod começa a drenar: não se reclama
/// trabalho novo num processo que vai morrer.
/// Levanta as filas do SMS. Já não abre `tokio::spawn` nenhum: as tarefas
/// vivem no `Filas` do `run()`, que as pára no shutdown.
pub fn levanta_filas(filas: &mut crate::jobs::Filas, state: Arc<AppState>) {
    for (op, _, _) in NUMBERING_PLAN {
        let raw = match op {
            Operator::Unitel => state.config.sms_unitel_smpp.as_deref(),
            Operator::Movicel => state.config.sms_movicel_smpp.as_deref(),
            Operator::Africell => state.config.sms_africell_smpp.as_deref(),
        };
        match raw.map(SmppLink::parse) {
            None => tracing::info!(operator = op.as_str(), "SMS: operador por contratar"),
            Some(Ok(link)) => {
                tracing::info!(operator = op.as_str(), host = %link.host, tls = link.tls, "SMS: operador configurado")
            }
            Some(Err(e)) => {
                tracing::error!(operator = op.as_str(), error = %e, "SMS: configuração SMPP inválida — operador desligado")
            }
        }
    }
    // As três coisas que isto fazia passam a ser três filas com ritmo próprio.
    //
    // Antes era UM `tokio::spawn` com um ticker de 2 s e dois contadores de
    // tiques (`ticks.is_multiple_of(…)`) a decidir quando correr as outras
    // duas. Três problemas disso: o ritmo de cada uma estava escrito como um
    // múltiplo do ritmo da primeira, uma volta lenta do envio atrasava os
    // lembretes, e o `return` no drain abandonava a volta a meio. As filas
    // param no `CancellationToken` e a volta em curso acaba.
    let s1 = state.clone();
    filas.levanta("sms_operator", Duration::from_secs(2), move || {
        let s = s1.clone();
        async move { dispatch_operator_batch(&s).await.map_err(as_db_error) }
    });
    let s2 = state.clone();
    filas.levanta(
        "sms_reminder",
        Duration::from_secs(2 * REMINDER_SWEEP_TICKS),
        move || {
            let s = s2.clone();
            async move { crate::sms_notify::remind_due(&s).await.map_err(as_db_error) }
        },
    );
    filas.levanta("sms_stale", Duration::from_secs(60), move || {
        let s = state.clone();
        async move { fail_stale(&s).await.map(|()| 0).map_err(as_db_error) }
    });
}

/// O runner fala `sqlx::Error`; estas três devolvem `ApiError`. A conversão é
/// só para o registo — nenhuma destas falhas chega a um cliente — e preserva o
/// texto, que é o que serve a quem lê o log.
fn as_db_error(e: ApiError) -> sqlx::Error {
    sqlx::Error::Protocol(e.to_string())
}

/// A fila do envio por operador, declarada uma vez.
///
/// Era um `UPDATE … FOR UPDATE SKIP LOCKED` à mão, o quinto de sete iguais no
/// servidor. Passa pela peça comum (`crate::jobs`), e com isso **ganha a
/// justiça entre organizações**: o lote reparte-se pelos inquilinos em vez de
/// ser dado por ordem de chegada. Antes, uma organização com mil mensagens em
/// fila levava todos os lotes de dez e as das outras esperavam que ela
/// esvaziasse.
///
/// `Retry::ONCE` mantém a regra desta fila, que é deliberada e está escrita no
/// `fail_stale`: **não se reenvia para não duplicar**. Uma mensagem entregue ao
/// operador e não confirmada pode ter saído, e mandá-la outra vez custa dinheiro
/// a quem a recebe duas vezes. Dar-lhe tentativas é uma decisão de produto, não
/// uma consequência deste refactor.
const FILA_OPERADOR: delonix_meet_core::jobs::Queue = delonix_meet_core::jobs::Queue {
    name: "sms_operator",
    table: "sms_message",
    id_column: "id",
    ready_when: "route = 'operator' AND status = 'queued'",
    claim_set: "status = 'claimed', claimed_at = now()",
    returning: "id, to_e164, body, operator",
    order_by: "created_at",
    tenant_column: Some("org_id"),
    batch: 10,
};

/// Uma mensagem reivindicada para envio pelo operador.
#[derive(sqlx::FromRow)]
struct PorEnviar {
    id: Uuid,
    to_e164: String,
    body: String,
    operator: Option<String>,
}

async fn dispatch_operator_batch(state: &Arc<AppState>) -> Result<usize, ApiError> {
    let rows: Vec<PorEnviar> = crate::jobs::claim(
        state,
        &crate::jobs::Worker {
            queue: FILA_OPERADOR,
            retry: delonix_meet_core::jobs::Retry::ONCE,
            lease: None,
        },
    )
    .await?;
    let levados = rows.len();
    for PorEnviar {
        id,
        to_e164: to,
        body,
        operator,
    } in rows
    {
        let outcome = match operator.as_deref().and_then(Operator::parse) {
            None => Err("mensagem de operador sem operador".to_string()),
            Some(op) => match operator_link(state, op) {
                // A configuração saiu entre o pedido e o envio (reinício sem a variável).
                None => Err(format!(
                    "a ligação à {} deixou de estar configurada",
                    op.label()
                )),
                Some(link) => match sms_codec::encode(&body) {
                    Err(e) => Err(e.to_string()),
                    Ok(enc) => crate::sms_smpp::send(&link, &to, &enc, concat_reference(id))
                        .await
                        .map_err(|e| e.to_string()),
                },
            },
        };
        let (ok, error, provider_ref) = match outcome {
            Ok(r) => (true, None, Some(r)),
            Err(e) => (false, Some(e), None),
        };
        sqlx::query(
            "UPDATE sms_message
             SET status = CASE WHEN $2 THEN 'sent' ELSE 'failed' END,
                 sent_at = CASE WHEN $2 THEN now() END, error = $3, provider_ref = $4
             WHERE id = $1 AND status = 'claimed'",
        )
        .bind(id)
        .bind(ok)
        .bind(clip(error))
        .bind(clip(provider_ref))
        .execute(&state.db)
        .await?;
    }
    Ok(levados)
}

/// No máximo uma vez: o que ficou parado FALHA, não volta à fila.
async fn fail_stale(state: &AppState) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE sms_message SET status = 'failed',
             error = CASE status
                 WHEN 'queued' THEN 'nenhum gateway reclamou a mensagem a tempo'
                 ELSE 'o envio não foi confirmado; não se reenvia para não duplicar' END
         WHERE status IN ('queued', 'claimed')
           AND COALESCE(claimed_at, created_at) < now() - make_interval(mins => $1)",
    )
    .bind(STALE_MINUTES as i32)
    .execute(&state.db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_angolan_mobile_numbers() {
        for input in [
            "923 000 000",
            "+244 923-000-000",
            "00244923000000",
            "244923000000",
            "(+244) 923.000.000",
        ] {
            assert_eq!(normalize_msisdn(input).unwrap(), "+244923000000", "{input}");
        }
        for bad in [
            "+351912345678",
            "222 000 000",
            "92300000",
            "+24492300000x",
            "",
        ] {
            assert!(normalize_msisdn(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn numbering_plan_maps_prefixes_to_operators() {
        assert_eq!(operator_for("+244923000000"), Some(Operator::Unitel));
        assert_eq!(operator_for("+244941000000"), Some(Operator::Unitel));
        assert_eq!(operator_for("+244912000000"), Some(Operator::Movicel));
        assert_eq!(operator_for("+244991000000"), Some(Operator::Movicel));
        assert_eq!(operator_for("+244951000000"), Some(Operator::Africell));
        assert_eq!(operator_for("+244971000000"), None);
        assert_eq!(operator_for("+351912000000"), None);
    }

    #[test]
    fn every_operator_round_trips_through_its_name() {
        for (op, _, _) in NUMBERING_PLAN {
            assert_eq!(Operator::parse(op.as_str()), Some(op));
        }
    }

    #[test]
    fn auto_prefers_a_configured_operator_then_usb() {
        let dev = Uuid::new_v4();
        let unitel = Some(Operator::Unitel);
        assert_eq!(
            decide("auto", unitel, true, Some(dev)),
            Ok(Decision::Operator(Operator::Unitel))
        );
        assert_eq!(
            decide("auto", unitel, false, Some(dev)),
            Ok(Decision::Usb(dev))
        );
        assert_eq!(
            decide("auto", None, true, Some(dev)),
            Ok(Decision::Usb(dev))
        );
    }

    #[test]
    fn explicit_route_is_never_silently_swapped() {
        let dev = Uuid::new_v4();
        let unitel = Some(Operator::Unitel);
        assert_eq!(
            decide("usb", unitel, true, Some(dev)),
            Ok(Decision::Usb(dev))
        );
        let err = decide("operator", unitel, false, Some(dev)).unwrap_err();
        assert!(
            err.contains("Unitel") && err.contains("não está contratada"),
            "{err}"
        );
        let err = decide("usb", unitel, true, None).unwrap_err();
        assert!(err.contains("USB"), "{err}");
    }

    // ---------- contactos (metade negativa primeiro) ----------

    #[test]
    fn contact_mode_never_accepts_a_number_from_the_client() {
        let u = Uuid::new_v4();
        // Os dois juntos: recusado, não «ganha o user_id» nem «ganha o to».
        assert!(matches!(
            parse_target(Some("923000000"), Some(u)),
            Err(ApiError::BadRequest(m)) if m.starts_with("sms.target_ambiguous")
        ));
        assert!(matches!(
            parse_target(None, None),
            Err(ApiError::BadRequest(m)) if m.starts_with("sms.target_missing")
        ));
        assert_eq!(
            parse_target(Some("  "), Some(u)).unwrap(),
            Target::Contact(u)
        );
        assert_eq!(parse_target(None, Some(u)).unwrap(), Target::Contact(u));
        assert_eq!(
            parse_target(Some("923000000"), None).unwrap(),
            Target::Number("923000000".into())
        );
    }

    #[test]
    fn member_without_permission_is_refused() {
        let contact = Target::Contact(Uuid::new_v4());
        let number = Target::Number("923000000".into());
        // Política por omissão: só admins.
        assert!(!may_send(&contact, Role::Member, SendPolicy::Admins));
        // O número escrito à mão é SEMPRE de admin, mesmo com `members`.
        assert!(!may_send(&number, Role::Member, SendPolicy::Members));
        // Controlo positivo.
        assert!(may_send(&contact, Role::Member, SendPolicy::Members));
        assert!(may_send(&number, Role::Admin, SendPolicy::Admins));
        assert!(may_send(&contact, Role::Admin, SendPolicy::Admins));
    }

    #[test]
    fn unknown_policy_fails_closed() {
        assert_eq!(SendPolicy::parse("members"), SendPolicy::Members);
        for p in ["admins", "", "MEMBERS", "everyone"] {
            assert_eq!(SendPolicy::parse(p), SendPolicy::Admins, "{p}");
        }
    }

    fn recipient(
        phone: Option<&str>,
        contact_out: bool,
        meeting_out: bool,
    ) -> crate::org::SmsRecipient {
        crate::org::SmsRecipient {
            user_id: Uuid::new_v4(),
            phone_e164: phone.map(str::to_string),
            sms_contact_opt_out: contact_out,
            sms_meeting_opt_out: meeting_out,
        }
    }

    #[test]
    fn opt_out_is_respected_per_purpose() {
        let out_contacts = recipient(Some("+244923000000"), true, false);
        assert_eq!(
            recipient_phone(&out_contacts, Purpose::Contact),
            Err(Refusal::OptedOut)
        );
        assert_eq!(
            recipient_phone(&out_contacts, Purpose::MeetingReminder),
            Ok("+244923000000")
        );
        let out_meetings = recipient(Some("+244923000000"), false, true);
        assert_eq!(
            recipient_phone(&out_meetings, Purpose::MeetingInvite),
            Err(Refusal::OptedOut)
        );
        assert_eq!(
            recipient_phone(&out_meetings, Purpose::Contact),
            Ok("+244923000000")
        );
        // Quem desligou E não tem número diz «desligou», não «sem número».
        assert_eq!(
            recipient_phone(&recipient(None, true, true), Purpose::Contact),
            Err(Refusal::OptedOut)
        );
        assert_eq!(
            recipient_phone(&recipient(None, false, false), Purpose::Contact),
            Err(Refusal::NoPhone)
        );
    }

    #[test]
    fn refusals_carry_stable_codes_and_statuses() {
        let e = Refusal::OptedOut.into_api_error();
        assert!(matches!(&e, ApiError::Conflict(m) if m.starts_with("sms.recipient_opted_out:")));
        let e = Refusal::NoPhone.into_api_error();
        assert!(
            matches!(&e, ApiError::Unprocessable(m) if m.starts_with("sms.recipient_no_phone:"))
        );
    }

    #[test]
    fn member_view_masks_the_number() {
        assert_eq!(mask_msisdn("+244923111222"), "+244*******22");
        assert!(!mask_msisdn("+244923111222").contains("923111"));
        assert_eq!(mask_msisdn(""), "");
    }

    #[test]
    fn contact_body_names_the_sender() {
        assert_eq!(contact_body(" ana ", " ola "), "ana (Delonix Meet): ola");
        let long = "x".repeat(100);
        assert!(contact_body(&long, "b").starts_with(&"x".repeat(40)));
        assert!(!contact_body(&long, "b").starts_with(&"x".repeat(41)));
    }

    #[test]
    fn per_user_limit_does_not_spill_to_colleagues() {
        let lim = crate::rate_limit::RateLimiter::new(
            USER_SENDS_PER_WINDOW,
            Duration::from_secs(USER_SEND_WINDOW_SECS),
        );
        let org = Uuid::new_v4();
        let (ana, rui) = (Uuid::new_v4(), Uuid::new_v4());
        for _ in 0..USER_SENDS_PER_WINDOW {
            assert!(lim.check(&format!("{org}:{ana}")));
        }
        assert!(
            !lim.check(&format!("{org}:{ana}")),
            "o envio a mais é recusado"
        );
        assert!(
            lim.check(&format!("{org}:{rui}")),
            "o colega não paga pela Ana"
        );
    }

    #[test]
    fn directory_phone_rules() {
        use DirectoryField::*;
        // Integrador antigo: sem campos → não se toca no número.
        assert_eq!(
            phone_from_directory(&Absent, &Absent),
            DirectoryPhone::Untouched
        );
        // O Odoo manda `false`: apaga o que veio do Odoo.
        assert_eq!(
            phone_from_directory(&Empty, &Empty),
            DirectoryPhone::Set(None)
        );
        assert_eq!(
            phone_from_directory(&Empty, &Absent),
            DirectoryPhone::Set(None)
        );
        // Telemóvel primeiro, serviço depois.
        assert_eq!(
            phone_from_directory(
                &Value("923 111 222".into()),
                &Value("+244 944 000 000".into())
            ),
            DirectoryPhone::Set(Some("+244923111222".into()))
        );
        assert_eq!(
            phone_from_directory(
                &Value("+351 912 345 678".into()),
                &Value("944000000".into())
            ),
            DirectoryPhone::Set(Some("+244944000000".into()))
        );
        // Só números que o encaminhamento não serve: nem grava nem apaga.
        assert!(matches!(
            phone_from_directory(&Value("+351 912 345 678".into()), &Empty),
            DirectoryPhone::Rejected(_)
        ));
        assert_eq!(
            DirectoryField::from_json(Some(&serde_json::json!(false))),
            Empty
        );
        assert_eq!(
            DirectoryField::from_json(Some(&serde_json::json!(""))),
            Empty
        );
        assert_eq!(
            DirectoryField::from_json(Some(&serde_json::Value::Null)),
            Absent
        );
        assert_eq!(DirectoryField::from_json(None), Absent);
    }

    #[test]
    fn no_route_explains_both_halves() {
        let err = decide("auto", Some(Operator::Africell), false, None).unwrap_err();
        assert!(err.contains("Africell") && err.contains("USB"), "{err}");
        assert!(decide("carrier-pigeon", None, false, None).is_err());
    }
}

// ============================================================
//  Consola — resumo para o ecrã de telefonia (ADR-0009 §8)
// ============================================================

#[derive(Serialize, utoipa::ToSchema)]
pub struct SmsChannel {
    /// `usb_modem` | `phone_gateway` | `operator_api`.
    kind: &'static str,
    /// Dispositivo (`usb_modem`/`phone_gateway`); `null` para `operator_api`.
    device_id: Option<Uuid>,
    /// `Huawei E3372`, nome do gateway, ou o operador.
    name: String,
    gateway_name: Option<String>,
    /// Operador do SIM, como o modem o reporta; ou o operador da ligação SMPP.
    operator_name: Option<String>,
    /// `active` | `offline` | `not_capable` | `not_configured`.
    state: &'static str,
    reason: Option<String>,
    /// É o ponto de envio seleccionado da org.
    selected: bool,
    sent_today: i64,
    failed_today: i64,
    /// `null` quando o agente não a reporta (`battery_reason`).
    battery_percent: Option<i32>,
    battery_reason: Option<&'static str>,
    /// Saldo como o agente o reportou pela última vez; `null` sem relatório.
    balance: Option<crate::telephony_service::MoneyDto>,
    balance_at: Option<DateTime<Utc>>,
    /// `not_reported_by_gateway` | `not_reported_by_operator`.
    balance_reason: Option<&'static str>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SmsTotals {
    sent_today: i64,
    failed_today: i64,
    queued: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SmsOverview {
    /// Início do dia usado nas contagens (fuso `Africa/Luanda`).
    day_start: DateTime<Utc>,
    channels: Vec<SmsChannel>,
    totals: SmsTotals,
}

/// Estado dos canais de envio de SMS e contagens do dia. Nada estimado: a
/// bateria e o saldo só aparecem quando o agente os reporta.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/sms/overview", tag = "sms",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = SmsOverview),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn overview(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<SmsOverview>, ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    let day_start: DateTime<Utc> = sqlx::query_scalar(
        "SELECT date_trunc('day', now() AT TIME ZONE 'Africa/Luanda') AT TIME ZONE 'Africa/Luanda'",
    )
    .fetch_one(&state.db)
    .await?;
    #[derive(sqlx::FromRow)]
    struct Dev {
        id: Uuid,
        gateway_name: String,
        manufacturer: Option<String>,
        product: Option<String>,
        kind: String,
        capable: bool,
        reason: Option<String>,
        operator_name: Option<String>,
        online: bool,
        selected: bool,
        battery_percent: Option<i32>,
        balance_e4: Option<i64>,
        balance_currency: Option<String>,
        balance_at: Option<DateTime<Utc>>,
        sent_today: i64,
        failed_today: i64,
    }
    let devices: Vec<Dev> = sqlx::query_as(
        "SELECT d.id, g.name AS gateway_name, d.manufacturer, d.product, d.kind, d.capable, d.reason,
                d.operator_name,
                d.last_seen_at > now() - make_interval(secs => $2) AS online,
                COALESCE(r.device_id = d.id, false) AS selected,
                d.battery_percent, d.balance_e4, d.balance_currency, d.balance_at,
                (SELECT COUNT(*) FROM sms_message m WHERE m.device_id = d.id AND m.status = 'sent' AND m.created_at >= $3) AS sent_today,
                (SELECT COUNT(*) FROM sms_message m WHERE m.device_id = d.id AND m.status = 'failed' AND m.created_at >= $3) AS failed_today
           FROM sms_device d
           JOIN sms_gateway g ON g.id = d.gateway_id AND g.revoked_at IS NULL
           LEFT JOIN sms_org_route r ON r.org_id = d.org_id
          WHERE d.org_id = $1
          ORDER BY selected DESC, d.last_seen_at DESC
          LIMIT 50",
    )
    .bind(org_id)
    .bind(ONLINE_WINDOW_SECS as f64)
    .bind(day_start)
    .fetch_all(&state.db)
    .await?;
    let mut channels: Vec<SmsChannel> = devices
        .into_iter()
        .map(|d| {
            let phone = d.kind.starts_with("android");
            let name = match (d.manufacturer, d.product) {
                (Some(m), Some(p)) => format!("{m} {p}"),
                (None, Some(p)) | (Some(p), None) => p,
                (None, None) => d.gateway_name.clone(),
            };
            let balance = match (d.balance_e4, d.balance_currency.as_deref()) {
                (Some(e4), Some(c)) => delonix_meet_domain::telephony::money::Currency::parse(c)
                    .ok()
                    .map(|cur| {
                        crate::telephony_service::money_dto(
                            delonix_meet_domain::telephony::money::Money::new(e4, cur),
                        )
                    }),
                _ => None,
            };
            SmsChannel {
                kind: if phone { "phone_gateway" } else { "usb_modem" },
                device_id: Some(d.id),
                name,
                gateway_name: Some(d.gateway_name),
                operator_name: d.operator_name,
                state: if !d.capable {
                    "not_capable"
                } else if d.online {
                    "active"
                } else {
                    "offline"
                },
                reason: d.reason,
                selected: d.selected,
                sent_today: d.sent_today,
                failed_today: d.failed_today,
                battery_reason: d
                    .battery_percent
                    .is_none()
                    .then_some("not_reported_by_gateway"),
                battery_percent: d.battery_percent,
                balance_reason: balance.is_none().then_some("not_reported_by_gateway"),
                balance,
                balance_at: d.balance_at,
            }
        })
        .collect();
    let op_counts: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT operator,
                COUNT(*) FILTER (WHERE status = 'sent'),
                COUNT(*) FILTER (WHERE status = 'failed')
           FROM sms_message
          WHERE org_id = $1 AND route = 'operator' AND created_at >= $2 AND operator IS NOT NULL
          GROUP BY operator",
    )
    .bind(org_id)
    .bind(day_start)
    .fetch_all(&state.db)
    .await?;
    for info in operators_info(&state) {
        let (sent, failed) = op_counts
            .iter()
            .find(|(o, _, _)| o == info.operator)
            .map(|(_, s, f)| (*s, *f))
            .unwrap_or((0, 0));
        channels.push(SmsChannel {
            kind: "operator_api",
            device_id: None,
            name: info.label.to_string(),
            gateway_name: None,
            operator_name: Some(info.label.to_string()),
            state: if info.configured {
                "active"
            } else {
                "not_configured"
            },
            reason: (!info.configured)
                .then(|| "sem contrato SMPP configurado na plataforma".into()),
            selected: false,
            sent_today: sent,
            failed_today: failed,
            battery_percent: None,
            battery_reason: None,
            balance: None,
            balance_at: None,
            balance_reason: Some("not_reported_by_operator"),
        });
    }
    let totals: (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE status = 'sent' AND created_at >= $2),
                COUNT(*) FILTER (WHERE status = 'failed' AND created_at >= $2),
                COUNT(*) FILTER (WHERE status IN ('queued','claimed'))
           FROM sms_message WHERE org_id = $1",
    )
    .bind(org_id)
    .bind(day_start)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(SmsOverview {
        day_start,
        channels,
        totals: SmsTotals {
            sent_today: totals.0,
            failed_today: totals.1,
            queued: totals.2,
        },
    }))
}
