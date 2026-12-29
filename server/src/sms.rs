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
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

use crate::{
    auth::AuthUser, error::ApiError, seiva_ports::AuditTrail, sms_smpp::SmppLink, AppState,
};
pub use delonix_meet_application::sms_sending::Origin;
use delonix_meet_application::{
    sms_contacts::SmsContactService, sms_gateways::SmsGatewayService,
    sms_messages::SmsMessageService, sms_sending::SmsSendingService,
};
use delonix_meet_core::DomainError;
pub use delonix_meet_domain::telephony::sms_contacts::{
    normalize_msisdn, phone_from_directory, DirectoryField, DirectoryPhone, SendPolicy,
};
pub use delonix_meet_domain::telephony::sms_sending::{
    may_send, recipient_phone, Operator, Purpose, Role, SmsRecipient, Target, NUMBERING_PLAN,
};
use delonix_meet_domain::telephony::{
    sms_codec,
    sms_contacts::{MemberPhone, MemberPhones, PhoneWrite},
    sms_gateways::{GatewayToken, GatewayTokens, OperatorLink},
    sms_sending::{SendQuota, SmsDirectory},
};
use delonix_meet_facade::sms_gateways::{
    CreateGatewayReq, CreatedGateway, DeviceInfo, GatewayInfo, OperatorInfo, PutRouteReq,
    RouteInfo, SmsChannel, SmsGateways, SmsOverview, SmsTotals,
};
use delonix_meet_facade::{
    sms_contacts::{
        PhoneReq, PhoneResp, PolicyBody, SmsContacts, SmsPreferences, SmsPreferencesReq,
    },
    sms_messages::{Message, MessagePage, PageQuery, SendReq, SmsMessages, SmsSending},
    Caller,
};
use delonix_meet_store::telephony::{
    sms_contacts::PgSmsSettings, sms_gateways::PgSmsGateways, sms_messages::PgSmsMessages,
};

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

fn operator_links(state: &AppState) -> Vec<OperatorLink> {
    let link = |(op, label, prefixes): &(Operator, &'static str, &[&'static str])| OperatorLink {
        operator: op.as_str(),
        label,
        prefixes: prefixes.to_vec(),
        configured: operator_link(state, *op).is_some(),
    };
    NUMBERING_PLAN.iter().map(link).collect()
}

struct Tokens;

impl GatewayTokens for Tokens {
    fn new_token(&self) -> GatewayToken {
        let plain = crate::crypto::random_token("dlxg_");
        let hash = crate::crypto::sha256_hex(&plain);
        GatewayToken { plain, hash }
    }
}

fn gateways(state: &AppState) -> SmsGatewayService<PgSmsGateways, Tokens, AuditTrail> {
    let db = &state.db;
    SmsGatewayService {
        gateways: PgSmsGateways { db: db.clone() },
        tokens: Tokens,
        operators: operator_links(state),
        audit: AuditTrail::new(db.clone()),
    }
}

/// A pertença à organização decide-se em `org.rs`, e o telefone vive nela.
struct Phones<'a>(&'a AppState);

#[async_trait::async_trait]
impl MemberPhones for Phones<'_> {
    async fn write(&self, org: Uuid, user: Uuid, write: PhoneWrite) -> Result<bool, DomainError> {
        let written = crate::org::set_member_phone(self.0, org, user, write).await;
        written.map_err(crate::sessions::to_domain)
    }

    async fn of_user(&self, user: Uuid) -> Result<Vec<MemberPhone>, DomainError> {
        let phones = crate::org::member_phones_of_user(self.0, user).await;
        phones.map_err(crate::sessions::to_domain)
    }
}

fn contacts(state: &AppState) -> SmsContactService<PgSmsSettings, Phones<'_>, AuditTrail> {
    let db = &state.db;
    SmsContactService {
        settings: PgSmsSettings { db: db.clone() },
        phones: Phones(state),
        audit: AuditTrail::new(db.clone()),
    }
}

// ============================================================
//  Consola — gateways
// ============================================================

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
        delonix_meet_facade::sms_contacts::MemberPhone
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
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    Ok(Json(gateways(&state).gateways(&caller).await?))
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
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    let created = gateways(&state).create(&caller, req).await?;
    let location = format!("/api/orgs/{org_id}/sms/gateways/{}", created.id);
    let headers = [(header::LOCATION, location)];
    Ok((StatusCode::CREATED, headers, Json(created)))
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
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    gateways(&state).revoke(&caller, gateway_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ============================================================
//  Consola — dispositivos e rota
// ============================================================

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
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    Ok(Json(gateways(&state).devices(&caller).await?))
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
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    Ok(Json(gateways(&state).route(&caller).await?))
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
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    Ok(Json(gateways(&state).set_route(&caller, req).await?))
}

// ============================================================
//  Consola — mensagens
// ============================================================

/// Os membros activos com número e consentimento decidem-se em `org.rs`.
pub(crate) struct Directory<'a>(&'a AppState);

#[async_trait::async_trait]
impl SmsDirectory for Directory<'_> {
    async fn recipients(
        &self,
        org: Uuid,
        users: &[Uuid],
    ) -> Result<Vec<SmsRecipient>, DomainError> {
        let found = crate::org::sms_recipients(self.0, org, users).await;
        found.map_err(crate::sessions::to_domain)
    }
}

/// O limite por pessoa vê-se antes do da organização, que é de todos.
pub(crate) struct Quota<'a>(&'a AppState);

impl SendQuota for Quota<'_> {
    fn take(&self, org: Uuid, user: Uuid) -> bool {
        self.0.sms_user_limiter.check(&format!("{org}:{user}"))
            && self.0.sms_send_limiter.check(&org.to_string())
    }
}

pub(crate) type Sending<'a> =
    SmsSendingService<PgSmsMessages, PgSmsSettings, Directory<'a>, Quota<'a>, AuditTrail>;

pub(crate) fn sending(state: &AppState) -> Sending<'_> {
    let db = &state.db;
    let linked = NUMBERING_PLAN.iter().map(|(op, _, _)| *op);
    SmsSendingService {
        messages: PgSmsMessages { db: db.clone() },
        settings: PgSmsSettings { db: db.clone() },
        directory: Directory(state),
        quota: Quota(state),
        operators: linked
            .filter(|op| operator_link(state, *op).is_some())
            .collect(),
        audit: AuditTrail::new(db.clone()),
    }
}

fn messages(state: &AppState) -> SmsMessageService<PgSmsMessages> {
    SmsMessageService {
        messages: PgSmsMessages {
            db: state.db.clone(),
        },
    }
}

/// Papel de quem pede nesta org; um não-membro é `404` (não se confirma a org).
async fn caller_role(state: &AppState, org_id: Uuid, user_id: Uuid) -> Result<Role, ApiError> {
    match crate::org::role_in_org(state, org_id, user_id).await? {
        Some(r) if r == "admin" => Ok(Role::Admin),
        Some(_) => Ok(Role::Member),
        None => Err(ApiError::NotFound),
    }
}

/// Um membro activo desta org; outro qualquer é `404`.
async fn sms_member(state: &AppState, org_id: Uuid, user_id: Uuid) -> Result<Caller, ApiError> {
    caller_role(state, org_id, user_id).await?;
    Ok(Caller::verified(user_id, org_id))
}

async fn sms_admin(state: &AppState, org_id: Uuid, user_id: Uuid) -> Result<Caller, ApiError> {
    if caller_role(state, org_id, user_id).await? != Role::Admin {
        return Err(ApiError::Forbidden);
    }
    Ok(Caller::verified(user_id, org_id))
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
    let caller = Caller::verified(auth.user_id, org_id);
    let messages = messages(&state);
    let page = match role {
        Role::Admin => messages.all(&caller, q).await?,
        Role::Member => messages.mine(&caller, q).await?,
    };
    Ok(Json(page))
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
    let caller = Caller::verified(auth.user_id, org_id);
    let messages = messages(&state);
    let message = match role {
        Role::Admin => messages.any(&caller, message_id).await?,
        Role::Member => messages.one_of_mine(&caller, message_id).await?,
    };
    Ok(Json(message))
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
    let caller = Caller::verified(auth.user_id, org_id);
    let key = headers.get("idempotency-key");
    let key = key.and_then(|v| v.to_str().ok()).map(str::trim);
    let key = key.filter(|k| !k.is_empty()).map(str::to_string);
    let sending = sending(&state);
    let message = match role {
        Role::Admin => sending.send_as_administrator(&caller, req, key).await?,
        Role::Member => sending.send_as_member(&caller, req, key).await?,
    };
    Ok((StatusCode::ACCEPTED, Json(message)))
}

// ============================================================
//  Política da org: quem envia SMS a contactos
// ============================================================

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
    let caller = sms_member(&state, org_id, auth.user_id).await?;
    Ok(Json(contacts(&state).policy(&caller).await?))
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
    let caller = sms_admin(&state, org_id, auth.user_id).await?;
    Ok(Json(contacts(&state).set_policy(&caller, req).await?))
}

// ============================================================
//  Telefone do membro e consentimento
// ============================================================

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
    let changed = if user_id == auth.user_id {
        let caller = sms_member(&state, org_id, auth.user_id).await?;
        contacts(&state).set_own_phone(&caller, req).await?
    } else {
        let caller = sms_admin(&state, org_id, auth.user_id).await?;
        contacts(&state)
            .set_member_phone(&caller, user_id, req)
            .await?
    };
    Ok(Json(changed))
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
    Ok(Json(contacts(&state).preferences(auth.user_id).await?))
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
    let changed = contacts(&state)
        .change_preferences(auth.user_id, req)
        .await?;
    Ok(Json(changed))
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

/// Um PDU pronto para `AT+CMGS=<tpdu_len>` seguido de `<hex>` e Ctrl-Z.
#[derive(Serialize, utoipa::ToSchema)]
pub struct AtPdu {
    hex: String,
    /// Octetos do TPDU, SEM o octeto do SMSC — é o número que o `AT+CMGS` pede.
    tpdu_len: usize,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ClaimedMessage {
    id: Uuid,
    device_key: String,
    to: String,
    body: String,
    pdus: Vec<AtPdu>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ClaimResp {
    messages: Vec<ClaimedMessage>,
}

fn pdu_dto(p: sms_codec::AtPdu) -> AtPdu {
    AtPdu {
        hex: p.hex,
        tpdu_len: p.tpdu_len,
    }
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
            pdus: pdus.into_iter().map(pdu_dto).collect(),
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

    // ---------- contactos (metade negativa primeiro) ----------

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
}

// ============================================================
//  Consola — resumo para o ecrã de telefonia (ADR-0009 §8)
// ============================================================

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
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    Ok(Json(gateways(&state).overview(&caller).await?))
}
