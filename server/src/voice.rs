//! Dial-in PSTN — CONTROL PLANE (Fase 1, sub-fase 1).
//!
//! Vive no backend Rust (sem serviço novo). Gere salas de voz, PINs, inventário
//! de DIDs, participantes e CDRs, agnóstico à camada de media. A camada de media
//! (`freeswitch` self-hosted ou `provider`) é escolhida por organização e será
//! ligada nas sub-fases 2/3 através da API interna de IVR aqui exposta.
//!
//! Isolamento multi-tenant: uma sala de voz pertence a uma org; o par (DID, PIN)
//! é a fronteira lógica ao nível da chamada — um PIN nunca abre a sala de outro
//! tenant (índice único `(did_id, pin)` enquanto ativa + validação escopada).

use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use delonix_meet_application::dial_in::{DialInService, EndedCall};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::dial_in::{DialInPeople, MediaBackend};
use delonix_meet_facade::dial_in::{
    BillingSummary, CreateDidReq, CreateVoiceRoomReq, DialIn, VoiceCdr, VoiceDid, VoiceParticipant,
    VoiceRoom, VoiceRoomResp,
};
use delonix_meet_store::telephony::dial_in::PgDialIn;

use crate::{auth::AuthUser, error::ApiError, org::role_in_org, AppState};

// ---------- Tipos de saída ----------

/// Documentação OpenAPI do control plane de voz (`openapi.rs` junta-a). A API
/// interna de IVR (`/internal/v1/voice/ivr/*`) fica de fora: o contrato dela é o
/// `.proto`.
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        create_room,
        get_room,
        list_participants,
        close_room,
        list_dids,
        create_did,
        list_cdr,
        billing_summary
    ),
    components(schemas(
        VoiceRoom,
        VoiceRoomResp,
        CreateVoiceRoomReq,
        VoiceParticipant,
        VoiceDid,
        CreateDidReq,
        VoiceCdr,
        BillingSummary
    ))
)]
pub struct ApiDoc;

pub(crate) fn gen_pin() -> String {
    let mut rng = rand::thread_rng();
    format!("{:06}", rng.gen_range(0..1_000_000))
}

pub(crate) struct People<'a>(&'a AppState);

/// A pertença e o papel decidem-se em `org.rs`.
#[async_trait::async_trait]
impl DialInPeople for People<'_> {
    async fn is_member(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError> {
        let role = role_in_org(self.0, org, user).await;
        Ok(role.map_err(crate::sessions::to_domain)?.is_some())
    }

    async fn is_admin(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError> {
        let role = role_in_org(self.0, org, user).await;
        let role = role.map_err(crate::sessions::to_domain)?;
        Ok(role.is_some_and(|role| role == "admin"))
    }

    fn runs_the_platform(&self, user: Uuid) -> bool {
        crate::storage::require_platform_admin(self.0, user).is_ok()
    }

    fn new_pin(&self) -> String {
        gen_pin()
    }
}

pub(crate) fn dial_in(state: &AppState) -> DialInService<PgDialIn, People<'_>> {
    DialInService {
        repo: PgDialIn {
            db: state.db.clone(),
        },
        people: People(state),
        inbound_tariff: state.config.voice_tariff_inbound,
    }
}

// ============================================================
//  API do utilizador (autenticada por sessão, escopada à org)
// ============================================================

/// Cria uma sala de voz (dial-in) para uma sala de conferência existente.
///
/// A sala de voz pertence à primeira organização do utilizador. O `room_code`
/// é normalizado para minúsculas e tem de ser de uma sala cujo DONO é membro
/// ACTIVO dessa organização; senão `404` (`voice.room_not_found`), a mesma
/// resposta de um código inexistente.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/voice/rooms", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = CreateVoiceRoomReq,
    responses(
        (status = 200, body = VoiceRoomResp),
        (status = 400, description = "Utilizador sem organização ou `room_code` vazio.", body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, description = "`voice.room_not_found`: a sala não existe, ou o dono não é membro activo da organização de quem pede.", body = crate::openapi::ErrorBody),
        (status = 409, description = "Sem DID disponível para dial-in nesta organização.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn create_room(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<CreateVoiceRoomReq>,
) -> Result<Json<VoiceRoomResp>, ApiError> {
    let caller = crate::extension_pin::member(&state, org_id, auth.user_id).await?;
    Ok(Json(dial_in(&state).open_room(&caller, req).await?))
}

/// Detalhes de uma sala de voz (membro da org dona). Inclui o PIN.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/voice/rooms/{voice_room_id}", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("voice_room_id" = Uuid, Path)),
    responses(
        (status = 200, body = VoiceRoom),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, description = "Inexistente ou de outra organização.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_room(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<VoiceRoom>, ApiError> {
    let caller = crate::extension_pin::member(&state, org_id, auth.user_id).await?;
    Ok(Json(dial_in(&state).room(&caller, id).await?))
}

/// Participantes de uma sala de voz (membro da org dona).
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/voice/rooms/{voice_room_id}/participants", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("voice_room_id" = Uuid, Path)),
    responses(
        (status = 200, body = Vec<VoiceParticipant>),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, description = "Inexistente ou de outra organização.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_participants(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<VoiceParticipant>>, ApiError> {
    let caller = crate::extension_pin::member(&state, org_id, auth.user_id).await?;
    Ok(Json(dial_in(&state).participants(&caller, id).await?))
}

/// Encerra uma sala de voz (o PIN deixa de ser válido). Só quem a CRIOU ou um
/// admin da org dona; outro membro recebe `403` (`voice.room_close_forbidden`).
/// Idempotente.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/voice/rooms/{voice_room_id}/close", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("voice_room_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Encerrada."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "`voice.room_close_forbidden`: membro da org, mas nem criador da sala de voz nem admin.", body = crate::openapi::ErrorBody),
        (status = 404, description = "Inexistente ou de outra organização.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn close_room(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
) -> Result<axum::http::StatusCode, ApiError> {
    let caller = crate::extension_pin::member(&state, org_id, auth.user_id).await?;
    dial_in(&state).close_room(&caller, id).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

// ---------- Inventário de DIDs (admin) ----------

/// Adiciona um DID ao inventário de uma org (admin).
///
/// Com `model = shared` e `org_scoped` falso/ausente o DID vai para o pool
/// PARTILHADO (`org_id = null`), visível a todas as organizações — e isso só o
/// administrador da PLATAFORMA (`PLATFORM_ADMIN_USER_IDS`) pode fazer; um admin
/// de org recebe `403` (`voice.shared_did_requires_platform_admin`) e cria DIDs
/// só da sua org (`org_scoped: true` ou `model: dedicated`).
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/voice/dids", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = CreateDidReq,
    responses(
        (status = 200, body = VoiceDid),
        (status = 400, description = "Número fora do formato +E.164.", body = crate::openapi::ErrorBody),
        (status = 401, description = "Sessão inválida OU membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 403, description = "`voice.shared_did_requires_platform_admin`: o pool partilhado é da plataforma.", body = crate::openapi::ErrorBody),
        (status = 404, description = "Não é membro da organização.", body = crate::openapi::ErrorBody),
        (status = 409, description = "Número já existe no inventário.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn create_did(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<CreateDidReq>,
) -> Result<Json<VoiceDid>, ApiError> {
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    Ok(Json(dial_in(&state).add_number(&caller, req).await?))
}

/// Lista os DIDs visíveis a uma org (dedicados + pool partilhado). Admin.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/voice/dids", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = Vec<VoiceDid>),
        (status = 401, description = "Sessão inválida OU membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, description = "Não é membro da organização.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_dids(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<Vec<VoiceDid>>, ApiError> {
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    Ok(Json(dial_in(&state).numbers(&caller).await?))
}

/// CDRs da org para billing/auditoria (admin). Os 500 mais recentes.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/voice/call-records", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = Vec<VoiceCdr>),
        (status = 401, description = "Sessão inválida OU membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, description = "Não é membro da organização.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_cdr(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<Vec<VoiceCdr>>, ApiError> {
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    Ok(Json(dial_in(&state).call_records(&caller).await?))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct BillingQuery {
    /// `week` (7 dias) | `month` (30, omissão) | `quarter` (90) | `year` (365).
    /// Um valor desconhecido conta como 30 dias e é ecoado tal como veio.
    #[serde(default = "default_period")]
    pub period: String,
}
fn default_period() -> String {
    "month".into()
}

/// Resumo de billing de voz do período (admin) — alimenta a faturação Delonix.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/voice/billing", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), BillingQuery),
    responses(
        (status = 200, body = BillingSummary),
        (status = 401, description = "Sessão inválida OU membro sem papel de admin.", body = crate::openapi::ErrorBody),
        (status = 404, description = "Não é membro da organização.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn billing_summary(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    axum::extract::Query(q): axum::extract::Query<BillingQuery>,
) -> Result<Json<BillingSummary>, ApiError> {
    let caller = crate::extension_pin::admin(&state, org_id, auth.user_id).await?;
    Ok(Json(dial_in(&state).billing(&caller, q.period).await?))
}

// ============================================================
//  API interna de IVR (chamada pela camada de media)
//  Autenticada por segredo partilhado (X-Voice-Secret).
// ============================================================

pub(crate) fn check_media_secret(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    authorize_media_secret(
        &state.config.voice_internal_secret,
        state.config.voice_secret_refusal,
        headers,
    )
}

/// A decisão de `check_media_secret`, sem `AppState`, para se poder testar.
///
/// Ordem deliberada (R154): primeiro o SEGREDO CONFIGURADO, depois o cabeçalho.
/// Um segredo ausente, curto ou publicado dá `503` com a razão, venha o
/// cabeçalho que vier — incluindo o valor certo, porque «certo» contra um
/// valor que está no GitHub não autentica ninguém. Antes, vazio dava `404` e
/// um valor publicado passava.
fn authorize_media_secret(
    configured: &str,
    refusal: Option<&'static str>,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    if let Some(reason) = refusal {
        return Err(ApiError::ServiceUnavailable(format!(
            "API interna de IVR desligada: {reason}"
        )));
    }
    if configured.is_empty() {
        // Defesa em profundidade: `voice_secret_refusal` já recusa o vazio.
        return Err(ApiError::ServiceUnavailable(
            "API interna de IVR desligada: VOICE_INTERNAL_SECRET não está definido".into(),
        ));
    }
    // Duas formas do MESMO segredo: o cabeçalho `X-Voice-Secret` (Lua do IVR)
    // e HTTP Basic com o segredo como password. O utilizador do Basic não conta.
    let header = headers
        .get("x-voice-secret")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.as_bytes().to_vec());
    // O Basic é o que o `mod_json_cdr` (`cred`) e o `mod_xml_curl`
    // (`gateway-credentials`) do FreeSWITCH sabem enviar (ADR-0009). Chega aqui
    // DEPOIS das recusas de configuração acima (R154): um segredo ausente ou
    // publicado recusa por `503` venha o Basic que vier.
    let basic = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|b64| {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .ok()
        })
        .and_then(|raw| {
            let pos = raw.iter().position(|b| *b == b':')?;
            Some(raw[pos + 1..].to_vec())
        });
    match header.or(basic) {
        Some(got) if delonix_meet_core::crypto::ct_eq(&got, configured.as_bytes()) => Ok(()),
        _ => Err(ApiError::Unauthorized),
    }
}

#[derive(Deserialize)]
pub struct ValidatePinReq {
    pub did_e164: String,
    pub pin: String,
}

/// Ponte de media telefone↔sala (ADR-0010) — para onde o FreeSWITCH faz
/// `bridge` para que o chamador PSTN entre na sala WebRTC.
///
/// **Sucede à `PstnBridgeResp` da Abordagem B**, que devolvia um `host:porta`
/// de ingress SRTP e as chaves por fora. Esse mecanismo — o FreeSWITCH a
/// mandar SRTP cru para um endereço arbitrário — nunca se conseguiu verificar,
/// e a imagem oficial 1.11.3 não tem `mod_rtp` (medido: ver
/// `docs/pstn-sfu-bridge-design.md` §Superseded). O que o FreeSWITCH de stock
/// SABE fazer é uma segunda perna SIP, e é isso que estes campos descrevem.
///
/// Os nomes são o contrato com `voice/freeswitch/scripts/dialin_ivr.lua` —
/// mudar um lado sem o outro deixa a ponte silenciosamente inactiva (o IVR cai
/// na conferência local).
#[derive(Serialize)]
pub struct RoomBridgeResp {
    /// URI completo para `bridge`: `sofia/<perfil>/sip:room-<code>@<host:porta>`
    /// monta-se no Lua a partir daqui.
    pub sip_uri: String,
    /// Variáveis de canal a pôr ANTES do `bridge`. Traz
    /// `rtp_secure_media=mandatory:AES_CM_128_HMAC_SHA1_80`: a ponte recusa
    /// (`488`) uma oferta sem `a=crypto`, por isso o FreeSWITCH tem de oferecer
    /// SRTP. As chaves são negociadas NO SDP dessa perna, por chamada — não
    /// viajam neste JSON nem nas variáveis de canal (ver `phone_bridge::srtp`).
    pub channel_vars: std::collections::BTreeMap<String, String>,
    /// Nome do perfil SRTP exigido (hoje sempre "AES_CM_128_HMAC_SHA1_80").
    pub srtp_profile: String,
}

#[derive(Serialize)]
pub struct ValidatePinResp {
    pub voice_room_id: Uuid,
    pub room_code: String,
    pub media_backend: String,
    /// `Some` só quando o backend é `freeswitch` E a ponte está configurada
    /// (`PHONE_BRIDGE_SIP_BIND` e a allowlist — ver `config.rs`) E existe uma
    /// `rooms.code = room_code`. `None` mantém o comportamento de sempre: o
    /// IVR cai na conferência local do FreeSWITCH, SEM áudio WebRTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_bridge: Option<RoomBridgeResp>,
    /// O domínio SIP da organização da sala. É com ele que o IVR do dial-in
    /// pede a identificação de quem liga (`verify-extension-pin`, R279).
    /// Ausente no modo `ramal`: aí quem liga já vem identificado.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org_sip_domain: Option<String>,
}

/// Valida (DID, PIN) → devolve a sala a que o chamador PSTN deve ser ligado.
/// Fronteira de isolamento: só encontra salas ATIVAS cujo DID corresponde.
pub async fn ivr_validate_pin(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ValidatePinReq>,
) -> Result<Json<ValidatePinResp>, ApiError> {
    check_media_secret(&state, &headers)?;
    validate_pin(&state, &req.did_e164, &req.pin)
        .await
        .map(Json)
}

/// A regra do IVR, partilhada pelo HTTP (`/internal/v1/voice/ivr/validate`) e pelo gRPC
/// (`IvrService.ValidatePin`). Fronteira de isolamento: só encontra salas
/// ATIVAS cujo DID corresponde.
pub(crate) async fn validate_pin(
    state: &AppState,
    did_e164: &str,
    pin: &str,
) -> Result<ValidatePinResp, ApiError> {
    let did = did_e164.trim();
    let row: Option<(Uuid, String, String, Uuid)> = sqlx::query_as(
        "SELECT vr.id, vr.room_code, vr.media_backend, vr.org_id
         FROM voice_room vr JOIN voice_did d ON d.id = vr.did_id
         WHERE d.e164 = $1 AND vr.pin = $2 AND vr.status = 'active'",
    )
    .bind(did)
    .bind(pin.trim())
    .fetch_optional(&state.db)
    .await?;
    match row {
        Some((id, room_code, backend, org_id)) => {
            let room_bridge = room_bridge_for(state, &room_code, &backend).await;
            Ok(ValidatePinResp {
                voice_room_id: id,
                room_code,
                media_backend: backend,
                room_bridge,
                org_sip_domain: crate::ramais::sip_domain_for_org(state, org_id).await.ok(),
            })
        }
        None => {
            // Anti-toll-fraud / PIN-guessing: só as FALHAS contam para o limite;
            // chamadores legítimos com PIN certo nunca são penalizados.
            if !state.voice_pin_limiter.check(did) {
                tracing::warn!(did = %did, "possível brute-force de PIN no dial-in — a bloquear");
                return Err(ApiError::TooManyRequests);
            }
            Err(ApiError::NotFound)
        }
    }
}

#[derive(Deserialize)]
pub struct ValidateExtensionPinReq {
    /// O utilizador com que o ramal se AUTENTICOU no FreeSWITCH (digest):
    /// `sip_auth_username`. Globalmente único — é ele que decide a org.
    pub sip_username: String,
    /// O realm dessa autenticação (`sip_auth_realm`): tem de ser o domínio SIP
    /// da org do ramal. Não escolhe a org; só confirma.
    pub domain: String,
    pub pin: String,
}

/// `POST /internal/v1/voice/ivr/validate-extension` — o IVR da sala quando quem
/// liga é um RAMAL que marcou o número de acesso às reuniões (R273).
///
/// Rota própria, e não um campo novo no `validate`: aquele identifica a sala
/// por `(DID, PIN)` e partilha a regra com o gRPC (`IvrService.ValidatePin`);
/// um pedido com DID opcional deixava a fronteira de isolamento a depender de
/// qual dos campos veio preenchido. Aqui não há DID nenhum: a fronteira é a
/// ORGANIZAÇÃO do ramal.
pub async fn ivr_validate_extension_pin(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ValidateExtensionPinReq>,
) -> Result<Json<ValidatePinResp>, ApiError> {
    check_media_secret(&state, &headers)?;
    validate_pin_for_extension(&state, &req.sip_username, &req.domain, &req.pin)
        .await
        .map(Json)
}

/// A regra do IVR para um ramal: `(ramal autenticado, PIN)` → a sala de voz
/// ACTIVA **da organização desse ramal** com esse PIN.
///
/// Fronteira de isolamento: um ramal da org A não entra numa sala da org B,
/// mesmo sabendo o PIN — a org sai do ramal (`voice_extensions.org_id`), nunca
/// do pedido. Todas as recusas dão o mesmo `404`: ramal inexistente ou
/// inactivo, domínio que não é o da org dele, dono arquivado, PIN errado, PIN
/// de outra org, PIN ambíguo.
/// O ramal que o FreeSWITCH autenticou por digest — a única identidade em que
/// uma chamada de ramal se pode apoiar para decidir alguma coisa (em que
/// organização se procura uma sala, por que troncos sai uma chamada).
pub(crate) struct AuthenticatedExtension {
    pub org_id: Uuid,
    pub member_id: Option<Uuid>,
    pub extension_id: Uuid,
    /// O número curto do ramal dentro da organização.
    pub extension: String,
    pub label: String,
    pub person: Option<String>,
}

impl AuthenticatedExtension {
    /// O ramal de uma pessoa arquivada deixa de valer; um ramal da empresa
    /// (R276) não tem pessoa — vale enquanto estiver activo.
    pub(crate) async fn owner_is_active(&self, state: &AppState) -> Result<bool, ApiError> {
        match self.member_id {
            Some(member_id) => Ok(role_in_org(state, self.org_id, member_id).await?.is_some()),
            None => Ok(true),
        }
    }
}

/// O ramal ACTIVO com este utilizador SIP, se o realm com que o FreeSWITCH o
/// autenticou (`sip_auth_username`, `sip_auth_realm`) for o domínio da
/// organização dele — o HA1 só bate com esse. Um par (utilizador, domínio)
/// que não existe não veio de um INVITE autenticado. Nunca o `From`.
pub(crate) async fn authenticated_extension(
    state: &AppState,
    sip_username: &str,
    domain: &str,
) -> Result<Option<AuthenticatedExtension>, ApiError> {
    #[allow(clippy::type_complexity)]
    let ext: Option<(
        Uuid,
        Option<Uuid>,
        String,
        Uuid,
        String,
        Option<String>,
        String,
    )> = sqlx::query_as(
        "SELECT e.org_id, e.member_id, o.slug, e.id, e.label,
                COALESCE(u.display_name, u.username), e.extension
           FROM voice_extensions e JOIN organizations o ON o.id = e.org_id
           LEFT JOIN users u ON u.id = e.member_id
          WHERE e.sip_username = $1 AND e.active",
    )
    .bind(sip_username.trim())
    .fetch_optional(&state.db)
    .await?;
    let Some((org_id, member_id, slug, extension_id, label, person, extension)) = ext else {
        return Ok(None);
    };
    let expected = format!("{slug}.{}", state.config.voice_ramais_domain_suffix);
    if !domain.trim().eq_ignore_ascii_case(&expected) {
        return Ok(None);
    }
    Ok(Some(AuthenticatedExtension {
        org_id,
        member_id,
        extension_id,
        extension,
        label,
        person,
    }))
}

pub(crate) async fn validate_pin_for_extension(
    state: &AppState,
    sip_username: &str,
    domain: &str,
    pin: &str,
) -> Result<ValidatePinResp, ApiError> {
    let sip_username = sip_username.trim();
    let limiter_key = format!("ramal:{sip_username}");
    let refuse = || {
        // O mesmo travão do dial-in, por ramal: só as FALHAS contam.
        if !state.voice_pin_limiter.check(&limiter_key) {
            tracing::warn!(ramal = %sip_username, "possível brute-force de PIN por um ramal — a bloquear");
            return ApiError::TooManyRequests;
        }
        ApiError::NotFound
    };

    let Some(ext) = authenticated_extension(state, sip_username, domain).await? else {
        return Err(refuse());
    };
    // O ramal de uma pessoa: arquivada, o softphone não abre reuniões. Um
    // ramal da empresa (R276) não tem pessoa — vale enquanto estiver activo.
    if !ext.owner_is_active(state).await? {
        return Err(refuse());
    }
    let AuthenticatedExtension {
        org_id,
        member_id,
        extension_id,
        label,
        person,
        ..
    } = ext;

    let Some(mut resp) = room_by_pin_in_org(state, org_id, pin).await? else {
        return Err(refuse());
    };
    // O aparelho já está autenticado (digest): não se pede PIN pessoal.
    // Quem entra é a pessoa do ramal — ou o ramal da empresa, pela
    // etiqueta —, e a ponte fica a sabê-lo pelo bilhete (R279).
    let room_code = resp.room_code.clone();
    if let Some(bridge) = resp.room_bridge.as_mut() {
        let who = crate::voice_caller::CallerIdentity {
            display_name: person
                .filter(|n| !n.trim().is_empty())
                .or_else(|| Some(label).filter(|l| !l.trim().is_empty()))
                .unwrap_or_else(|| format!("Ramal {sip_username}")),
            member_id,
        };
        attach_caller_ticket(state, bridge, org_id, &room_code, extension_id, &who).await;
    }
    Ok(resp)
}

/// A sala de voz ACTIVA de `org_id` com este PIN — a regra de quem entra sem
/// DID (um ramal, R273; a central da organização, ADR-0016).
///
/// O PIN é único por (DID, sala activa), não por org: com dois DIDs, duas
/// salas da mesma org podem ter o mesmo PIN. Sem DID não há como desempatar —
/// devolve `None` em vez de escolher uma.
async fn room_by_pin_in_org(
    state: &AppState,
    org_id: Uuid,
    pin: &str,
) -> Result<Option<ValidatePinResp>, ApiError> {
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT vr.id, vr.room_code, vr.media_backend
           FROM voice_room vr
          WHERE vr.pin = $1 AND vr.org_id = $2 AND vr.status = 'active'
          LIMIT 2",
    )
    .bind(pin.trim())
    .bind(org_id)
    .fetch_all(&state.db)
    .await?;
    match <[_; 1]>::try_from(rows) {
        Ok([(id, room_code, backend)]) => {
            let room_bridge = room_bridge_for(state, &room_code, &backend).await;
            Ok(Some(ValidatePinResp {
                voice_room_id: id,
                room_code,
                media_backend: backend,
                room_bridge,
                // Quem entra sem DID já vem identificado pela origem (o ramal
                // autenticado, a central autenticada): o IVR não pede mais nada.
                org_sip_domain: None,
            }))
        }
        Err(rows) => {
            if rows.len() > 1 {
                tracing::warn!(%org_id, "PIN em duas salas de voz activas da mesma org — recusado a quem liga sem DID");
            }
            Ok(None)
        }
    }
}

#[derive(Deserialize)]
pub struct ValidateCentralPinReq {
    /// O domínio SIP com que o BORDO autenticou a central (o realm do digest,
    /// no cabeçalho `X-Delonix-Central`). É ele que decide a org.
    pub domain: String,
    pub pin: String,
}

/// `POST /internal/v1/voice/ivr/validate-central` — o IVR da sala quando quem
/// liga é a CENTRAL de uma organização, autenticada no bordo com a conta SIP
/// dela (ADR-0016).
///
/// Rota própria pela mesma razão da do ramal: aqui não há DID, e a fronteira é
/// a ORGANIZAÇÃO — a que o bordo autenticou, nunca uma que o pedido escolha.
pub async fn ivr_validate_central_pin(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ValidateCentralPinReq>,
) -> Result<Json<ValidatePinResp>, ApiError> {
    check_media_secret(&state, &headers)?;
    validate_pin_for_central(&state, &req.domain, &req.pin)
        .await
        .map(Json)
}

/// A regra do IVR para uma central: `(domínio SIP autenticado, PIN)` → a sala
/// de voz ACTIVA **da organização dona desse domínio** com esse PIN.
///
/// Fronteira de isolamento: a central da org A não entra numa sala da org B,
/// mesmo sabendo o PIN. Todas as recusas dão o mesmo `404`: domínio de
/// ninguém, organização sem conta SIP completa, PIN errado, PIN de outra org,
/// PIN ambíguo.
pub(crate) async fn validate_pin_for_central(
    state: &AppState,
    domain: &str,
    pin: &str,
) -> Result<ValidatePinResp, ApiError> {
    let domain = domain.trim().to_ascii_lowercase();
    let limiter_key = format!("central:{domain}");
    let refuse = || {
        // O mesmo travão do dial-in, por central: só as FALHAS contam.
        if !state.voice_pin_limiter.check(&limiter_key) {
            tracing::warn!(central = %domain, "possível brute-force de PIN por uma central — a bloquear");
            return ApiError::TooManyRequests;
        }
        ApiError::NotFound
    };
    let Some(org_id) = crate::telephony_sip::org_for_sip_domain(state, &domain).await? else {
        return Err(refuse());
    };
    match room_by_pin_in_org(state, org_id, pin).await? {
        Some(resp) => Ok(resp),
        None => Err(refuse()),
    }
}

/// Para onde o IVR deve fazer `bridge` para meter esta chamada na sala. Falha
/// SEMPRE em silêncio (log + `None`, nunca um erro que derrube a validação do
/// PIN): um chamador tem de conseguir entrar mesmo que a ponte não esteja
/// pronta — o IVR já sabe cair na conferência local quando este campo vem
/// ausente (ver `dialin_ivr.lua`). As razões para `None`, todas esperadas e
/// não-erros do ponto de vista do dial-in: backend não é `freeswitch` (o
/// `provider` faz media à parte), `PHONE_BRIDGE_SIP_BIND` não configurado,
/// allowlist vazia (fail-closed), ou `room_code` sem sala WebRTC em `rooms`.
async fn room_bridge_for(
    state: &AppState,
    room_code: &str,
    backend: &str,
) -> Option<RoomBridgeResp> {
    if MediaBackend::parse(backend) != MediaBackend::Freeswitch {
        return None;
    }
    let Some(bind) = state.config.phone_bridge_sip_bind else {
        tracing::warn!(
            "PHONE_BRIDGE_SIP_BIND não configurado — ponte telefone↔sala desligada, dial-in cai na conferência local"
        );
        return None;
    };
    // A lista pode vir por IP ou por NOME (o compose e o chart usam o nome do
    // serviço). Olhar só para os IPs deixava uma instalação configurada por
    // nome com o UA à escuta e a ponte nunca entregue ao IVR: toda a chamada
    // caía na conferência local (medido no laboratório a 2026-10-05).
    if state.config.phone_bridge_freeswitch_ips.is_empty()
        && state.config.phone_bridge_freeswitch_names.is_empty()
    {
        tracing::warn!(
            "PHONE_BRIDGE_FREESWITCH_IPS vazio — a ponte recusaria o INVITE (fail-closed); dial-in cai na conferência local"
        );
        return None;
    }
    // O `e2ee` vem na MESMA consulta que confirma a sala, de propósito: duas
    // consultas eram duas oportunidades de alguém acrescentar uma e esquecer a
    // outra — que é exactamente como este buraco nasceu.
    let sala: Option<(Uuid, bool)> = sqlx::query_as("SELECT id, e2ee FROM rooms WHERE code = $1")
        .bind(room_code)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten();
    let Some((_, e2ee)) = sala else {
        tracing::warn!(
            room_code,
            "ponte telefone↔sala: sala WebRTC ainda não existe para este room_code"
        );
        return None;
    };
    // UMA SALA CIFRADA DE PONTA A PONTA NÃO ACEITA UM TELEFONE, e o produto já
    // o dizia nos outros dois caminhos: o dial-OUT recusa com razão escrita
    // (`dial_outs.rs`, `dial_out.room_e2ee`) e a auto-gravação recusa
    // (`recorder.rs`, `auto_record AND NOT r.e2ee`). Só a ENTRADA não chegava a
    // olhar — e a ponte publica no SFU EM CLARO (`PubSource::Bridge`), logo os
    // browsers decifravam ruído e a mistura da sala saía pela rede da
    // operadora, fora da garantia que o ecrã promete. Pré-condição do cenário:
    // só o DID e o PIN, nenhuma credencial de conta.
    //
    // `None` é o recuo que esta função já usa três vezes: o IVR cai na
    // conferência local. Não se inventa aqui uma mensagem falada própria — quem
    // liga OUVE WAV do FreeSWITCH, não lê i18n.
    if e2ee {
        tracing::warn!(
            room_code,
            "ponte telefone↔sala RECUSADA: a sala é cifrada de ponta a ponta e a ponte não decifra; dial-in cai na conferência local"
        );
        return None;
    }
    Some(RoomBridgeResp {
        sip_uri: format!("sip:room-{room_code}@{}", bridge_advertise(state, bind)),
        channel_vars: [
            (
                "rtp_secure_media".to_string(),
                format!("mandatory:{}", crate::phone_bridge::srtp::SRTP_PROFILE_NAME),
            ),
            // A ordem é a preferência: o UA da ponte responde com o primeiro
            // que souber falar (ADR-0018). Com Opus à frente, a voz de um
            // softphone chega à sala sem passar por 8 kHz; `PCMA` sozinho é o
            // caminho que a prova contra o FreeSWITCH real mediu (R222), e
            // fica atrás como recurso. Uma oferta sem nenhum dos dois leva `488`.
            // O valor tem uma VÍRGULA: quem monta a lista `[k=v,…]` da dial
            // string tem de a escapar (`dialin_ivr.lua`), senão o FreeSWITCH
            // fica só com o primeiro codec e o recurso deixa de existir.
            (
                "absolute_codec_string".to_string(),
                bridge_codec_string(state.config.phone_bridge_wideband).to_string(),
            ),
        ]
        .into_iter()
        .collect(),
        srtp_profile: crate::phone_bridge::srtp::SRTP_PROFILE_NAME.to_string(),
    })
}

/// Os codecs que o FreeSWITCH oferece à ponte, por ordem de preferência.
fn bridge_codec_string(wideband: bool) -> &'static str {
    if wideband {
        "OPUS,PCMA"
    } else {
        "PCMA"
    }
}

/// Emite o bilhete de identidade de quem liga e junta-o às variáveis de canal
/// da perna para a ponte. Uma falha aqui não derruba a entrada: a chamada
/// segue sem bilhete e entra anónima, como sempre entrou.
async fn attach_caller_ticket(
    state: &AppState,
    bridge: &mut RoomBridgeResp,
    org_id: Uuid,
    room_code: &str,
    extension_id: Uuid,
    who: &crate::voice_caller::CallerIdentity,
) {
    match crate::voice_caller::issue(state, org_id, room_code, extension_id, who).await {
        Ok(ticket) => {
            bridge
                .channel_vars
                .insert(crate::voice_caller::channel_var(), ticket);
        }
        Err(e) => {
            tracing::warn!(error = ?e, room_code, "bilhete de identidade da chamada não emitido — entra anónima")
        }
    }
}

/// O que o IVR do dial-in junta às variáveis da perna para a ponte depois de
/// identificar quem liga por ramal+PIN (`extension_pin::ivr_verify_extension_pin`).
/// `None` se a sala de voz não é ACTIVA nesta organização — a fronteira é a
/// organização do domínio, e uma sala de outra não recebe bilhete.
pub(crate) async fn caller_ticket_vars_for_voice_room(
    state: &AppState,
    org_id: Uuid,
    voice_room_id: Uuid,
    extension_id: Uuid,
    who: &crate::voice_caller::CallerIdentity,
) -> Option<std::collections::BTreeMap<String, String>> {
    let room_code = voice_room_code_in_org(state, org_id, voice_room_id).await?;
    let ticket = crate::voice_caller::issue(state, org_id, &room_code, extension_id, who)
        .await
        .map_err(|e| tracing::warn!(error = ?e, "bilhete de identidade da chamada não emitido"))
        .ok()?;
    Some(
        [(crate::voice_caller::channel_var(), ticket)]
            .into_iter()
            .collect(),
    )
}

/// O `room_code` de uma sala de voz ACTIVA desta organização.
pub(crate) async fn voice_room_code_in_org(
    state: &AppState,
    org_id: Uuid,
    voice_room_id: Uuid,
) -> Option<String> {
    sqlx::query_scalar(
        "SELECT room_code FROM voice_room WHERE id = $1 AND org_id = $2 AND status = 'active'",
    )
    .bind(voice_room_id)
    .bind(org_id)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten()
}

/// Invalida o bilhete de uma perna que a ponte recusou (R279).
pub async fn discard_caller_ticket(state: &Arc<AppState>, caller_ticket: &str) {
    crate::voice_caller::discard(&state.db, caller_ticket).await;
}

/// Senta no censo da sala uma chamada que a ponte acabou de atender.
///
/// Com um bilhete válido para ESTA sala (`voice_caller::redeem`), entra com o
/// nome de quem ligou e sem o crachá «sem nome». Sem bilhete — ou com um
/// gasto, expirado ou de outra sala — entra como sempre: «Telefone», anónimo.
///
/// **O que NÃO faz:** não dá papel de anfitrião a ninguém. Quem entra por
/// telefone já não passa pela sala de espera (`join_external`), e a sala ao
/// vivo não tem um estado «à espera do anfitrião» que um telefone pudesse
/// abrir. Ver a R279, «por fazer».
pub async fn seat_phone_caller(
    state: &Arc<AppState>,
    room_id: Uuid,
    room_code: &str,
    leg_id: Uuid,
    caller_ticket: Option<&str>,
    call_id: Option<Uuid>,
) {
    let mut who = match caller_ticket {
        Some(t) => crate::voice_caller::redeem(&state.db, t, room_code).await,
        None => None,
    };
    // Uma chamada que a SALA fez tocar (um dial-out) sabe quem é: o ramal que o
    // anfitrião escolheu. Sem isto entrava como «Telefone», sem nome nem pessoa.
    // O `call_id` só se guarda (e com ele o poder de o desligar) quando é de um dial-out
    // DESTA sala: vem de um cabeçalho SIP que ninguém assina, e decide o alvo do `hupall`.
    let mut call_id_validado = None;
    if who.is_none() {
        if let Some(c) = call_id {
            if let Some(w) = crate::dial_outs::caller_of_call(&state.db, c, room_code).await {
                who = Some(w);
                call_id_validado = Some(c);
            }
        }
    }
    let member_id = who.as_ref().and_then(|w| w.member_id);
    // O telefone não tem WebSocket: o lado receptor é drenado e deitado fora.
    // A fila existe só porque o censo a exige para toda a gente.
    let (tx, mut rx_peer, _sd) = crate::signaling::PeerTx::new(16, state.metrics.clone());
    tokio::spawn(async move { while rx_peer.recv().await.is_some() {} });
    let anonymous = who.is_none();
    state.hub.join_external(
        room_id,
        leg_id,
        who.map(|w| w.display_name)
            .unwrap_or_else(|| "Telefone".to_string()),
        crate::signaling::Seat {
            channel: delonix_meet_domain::conferencing::channels::Channel::Phone,
            anonymous,
            video_unavailable: true,
            call_id: call_id_validado,
            member_id,
            ..Default::default()
        },
        tx,
    );
    // A mesma pessoa já está na sala pelo browser: pergunta-lhe em que dispositivo continuar.
    if let Some(m) = member_id {
        state.hub.notify_duplicates(room_id, m, None);
    }
}

/// `host:porta` que o FreeSWITCH usa para alcançar o UA SIP. O
/// `PHONE_BRIDGE_SIP_ADVERTISE` ganha (em K8s o Service e o bind não
/// coincidem); sem ele, o host do `PSTN_BRIDGE_HOST` com a porta do bind.
pub(crate) fn bridge_advertise(state: &AppState, bind: std::net::SocketAddr) -> String {
    match &state.config.phone_bridge_sip_advertise {
        Some(a) if !a.trim().is_empty() => a.trim().to_string(),
        _ => {
            // Sem morada configurada (`PHONE_BRIDGE_SIP_ADVERTISE`, `PSTN_BRIDGE_HOST`,
            // `SFU_EXTERNAL_IP`), a que o FreeSWITCH pode marcar é o IP local que a ponte
            // detectou; o `127.0.0.1` de omissão só serve quando tudo corre na mesma máquina.
            let host = if state.config.pstn_bridge_host_explicit {
                state.config.pstn_bridge_host.clone()
            } else {
                match BRIDGE_LOCAL_IP.get() {
                    Some(std::net::IpAddr::V6(v6)) => format!("[{v6}]"),
                    Some(ip) => ip.to_string(),
                    None => state.config.pstn_bridge_host.clone(),
                }
            };
            format!("{host}:{}", bind.port())
        }
    }
}

/// O IP local que a ponte usa no SDP, posto no arranque (`start_phone_bridge`).
static BRIDGE_LOCAL_IP: std::sync::OnceLock<std::net::IpAddr> = std::sync::OnceLock::new();

/// Quem entra na ponte: `room-<code>` → a sala do SFU com esse `rooms.code`.
///
/// É a MESMA resolução que o `room_bridge_for` faz ao devolver o URI ao IVR —
/// aqui repete-se porque o `INVITE` chega bem depois, e a sala pode ter
/// desaparecido entretanto. Sem sala, `None`: o UA responde `404` e o
/// FreeSWITCH cai na conferência local (o IVR já sabe fazê-lo).
///
/// **E recusa uma sala cifrada de ponta a ponta, pela mesma porta.** Não é
/// redundância do `room_bridge_for`: é o que apanha um `INVITE` que NUNCA
/// passou pelo IVR — a allowlist de origens diz de onde um INVITE pode vir, não
/// para que sala. Aqui a resposta é `404`, que é o que o UA já sabe dar.
struct DialInAdmission {
    db: sqlx::PgPool,
}

#[async_trait::async_trait]
impl crate::phone_bridge::sip::BridgeAdmission for DialInAdmission {
    async fn admit(
        &self,
        room_code: &str,
        _call_id: Option<Uuid>,
    ) -> Option<crate::phone_bridge::sip::Admitted> {
        let (room_id, e2ee): (Uuid, bool) =
            sqlx::query_as("SELECT id, e2ee FROM rooms WHERE code = $1")
                .bind(room_code)
                .fetch_optional(&self.db)
                .await
                .ok()
                .flatten()?;
        if e2ee {
            tracing::warn!(
                room_code,
                "INVITE para sala cifrada de ponta a ponta RECUSADO: a ponte não decifra"
            );
            return None;
        }
        Some(crate::phone_bridge::sip::Admitted {
            room_id,
            leg_id: Uuid::new_v4(),
        })
    }
}

/// Arranca o UA SIP da ponte telefone↔sala (ADR-0010), se estiver configurado.
///
/// **Fail-closed em duas frentes:** sem `PHONE_BRIDGE_SIP_BIND` não se abre
/// socket nenhum, e com a allowlist vazia não se abre também — um UA que
/// aceitasse `INVITE` de qualquer origem é uma porta para dentro das salas.
/// Em qualquer dos casos o dial-in continua a funcionar: o `room_bridge_for`
/// devolve `None` pelas mesmas razões e o IVR cai na conferência local.
///
/// Um erro a abrir o socket NÃO derruba o servidor — a videoconferência não
/// depende desta ponte.
pub(crate) async fn start_phone_bridge(state: &Arc<AppState>) {
    let Some(sip_bind) = state.config.phone_bridge_sip_bind else {
        return;
    };
    let literais = state.config.phone_bridge_freeswitch_ips.clone();
    let nomes = state.config.phone_bridge_freeswitch_names.clone();
    if literais.is_empty() && nomes.is_empty() {
        tracing::warn!(
            "PHONE_BRIDGE_SIP_BIND definido mas PHONE_BRIDGE_FREESWITCH_IPS vazio — ponte telefone↔sala NÃO arranca (fail-closed)"
        );
        return;
    }
    // A lista inicial: os IPs literais mais o que cada nome resolve agora. Com nomes que
    // ainda não resolvem (o FreeSWITCH pode arrancar depois do servidor) a ponte arranca com
    // o que houver — se for nada, recusa tudo, que é o fail-closed — e a tarefa de refresco
    // preenche a lista quando o nome aparecer.
    let allowed = crate::phone_bridge::origens::SourceAllowlist::new(
        crate::phone_bridge::origens::resolve_all(&literais, &nomes)
            .await
            .unwrap_or_else(|| literais.clone()),
    );
    // O IP onde as pernas abrem RTP e que vai no SDP: o configurado; senão o do bind, se for
    // um endereço; senão o IP local por onde se alcança o FreeSWITCH (`0.0.0.0` não é um
    // endereço onde alguém possa mandar RTP).
    let rtp_ip = match state.config.phone_bridge_rtp_ip {
        Some(ip) => ip,
        None if !sip_bind.ip().is_unspecified() => sip_bind.ip(),
        None => match crate::phone_bridge::origens::local_ip_towards(
            allowed.snapshot().into_iter().find(|ip| !ip.is_loopback()),
        ) {
            Some(ip) => ip,
            None => {
                tracing::warn!(
                    "ponte: não consegui detectar o IP local e PHONE_BRIDGE_RTP_IP não está definido — ponte telefone↔sala NÃO arranca"
                );
                return;
            }
        },
    };
    let _ = BRIDGE_LOCAL_IP.set(rtp_ip);
    let cfg = crate::phone_bridge::sip::SipBridgeConfig {
        sip_bind,
        rtp_ip,
        rtp_ports: state.config.phone_bridge_rtp_ports,
        allowed_sources: allowed.clone(),
    };
    crate::phone_bridge::origens::spawn_refresh(
        allowed.clone(),
        literais,
        nomes,
        std::time::Duration::from_secs(state.config.phone_bridge_resolve_secs),
    );
    // A fila dos eventos é limitada: um pico de chamadas não pode crescer
    // memória sem tecto. O UA larga eventos quando ela enche — são
    // observabilidade, não o caminho da media.
    let (tx, mut rx) = tokio::sync::mpsc::channel(256);
    match crate::phone_bridge::sip::SipBridge::start(
        cfg,
        state.sfu.clone(),
        Arc::new(DialInAdmission {
            db: state.db.clone(),
        }),
        tx,
    )
    .await
    {
        Ok(b) => {
            tracing::info!(
                sip = %b.local_sip,
                anuncia = %bridge_advertise(state, sip_bind),
                origens = allowed.snapshot().len(),
                "ponte telefone↔sala à escuta"
            );
            // A ponte é quem impõe o `ForceMute` a quem não tem cliente (R224).
            let _ = state
                .hub
                .phone
                .set(b.clone() as Arc<dyn crate::signaling::PhoneControl>);
            let st = state.clone();
            tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    use crate::phone_bridge::sip::BridgeEvent;
                    match &ev {
                        // A chamada passa a ser gente na sala: aparece no censo,
                        // com o crachá do telefone e o número mascarado. Sem
                        // isto, um anfitrião não a vê — logo não a modera.
                        BridgeEvent::Started {
                            leg_id,
                            room_id,
                            room_code,
                            caller_ticket,
                            call_id,
                            ..
                        } => {
                            seat_phone_caller(
                                &st,
                                *room_id,
                                room_code,
                                *leg_id,
                                caller_ticket.as_deref(),
                                *call_id,
                            )
                            .await;
                        }
                        // A «ligação fraca» é MEDIDA no RTP da perna, não
                        // adivinhada: o crachá acende e apaga com ela.
                        BridgeEvent::Leg {
                            leg_id,
                            room_id,
                            event: crate::phone_bridge::leg::LegEvent::Quality { weak, .. },
                        } => {
                            let weak = *weak;
                            st.hub.update_external(*room_id, *leg_id, |seat, _, _| {
                                seat.weak_link = weak;
                            });
                        }
                        BridgeEvent::Ended { leg_id, room_id } => {
                            // Mesmo sinal do `drop(ws)` em `signaling.rs`: se
                            // esta perna de telefone era a última na sala,
                            // `meeting.ended`/o reenfileiramento da acta têm
                            // de disparar aqui também — uma reunião só com
                            // telefones nunca passa por `handle_socket`.
                            if st.hub.leave(*room_id, *leg_id) {
                                let st = st.clone();
                                let room_id = *room_id;
                                tokio::spawn(async move {
                                    crate::meetings::on_room_emptied(st, room_id).await;
                                });
                            }
                        }
                        // A ponte recusou a perna: o bilhete que ela trazia
                        // não entrou em sala nenhuma e deixa de valer.
                        BridgeEvent::Refused { caller_ticket } => {
                            discard_caller_ticket(&st, caller_ticket).await
                        }
                        BridgeEvent::Leg { .. } => {}
                    }
                    // O bilhete não vai para o log, nem gasto.
                    match &ev {
                        BridgeEvent::Started {
                            leg_id,
                            room_id,
                            room_code,
                            call_id,
                            caller_ticket,
                        } => tracing::info!(
                            %leg_id, %room_id, room_code, ?call_id,
                            com_bilhete = caller_ticket.is_some(),
                            "ponte telefone↔sala: perna atendida"
                        ),
                        BridgeEvent::Refused { .. } => {
                            tracing::warn!("ponte telefone↔sala: perna com bilhete recusada")
                        }
                        _ => tracing::info!(?ev, "ponte telefone↔sala"),
                    }
                }
            });
        }
        Err(e) => tracing::error!(
            %sip_bind, error = %e,
            "ponte telefone↔sala não arrancou — o dial-in cai na conferência local"
        ),
    }
}

#[derive(Deserialize)]
pub struct CdrReq {
    pub voice_room_id: Uuid,
    #[serde(default = "inbound")]
    pub direction: String,
    #[serde(default)]
    pub caller_number: String,
    #[serde(default)]
    pub did_e164: String,
    pub duration_secs: i64,
}
pub(crate) fn inbound() -> String {
    "inbound".into()
}

/// Regista um CDR no fim de uma chamada (chamado pela camada de media).
pub async fn ivr_record_cdr(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CdrReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_media_secret(&state, &headers)?;
    let (id, cost) = record_cdr(&state, &req).await?;
    Ok(Json(serde_json::json!({ "id": id, "cost_estimate": cost })))
}

/// Regista o CDR — partilhada pelo HTTP e pelo gRPC (`RecordCallDetail`).
pub(crate) async fn record_cdr(state: &AppState, req: &CdrReq) -> Result<(Uuid, f64), ApiError> {
    let call = EndedCall {
        voice_room_id: req.voice_room_id,
        direction: req.direction.clone(),
        caller_number: req.caller_number.clone(),
        did_e164: req.did_e164.clone(),
        duration_secs: req.duration_secs,
    };
    Ok(dial_in(state).record_call(&call).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_is_six_digits() {
        for _ in 0..100 {
            let p = gen_pin();
            assert_eq!(p.len(), 6);
            assert!(p.chars().all(|c| c.is_ascii_digit()));
        }
    }

    fn with_secret(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-voice-secret", v.parse().unwrap());
        h
    }

    fn status(r: Result<(), ApiError>) -> u16 {
        match r {
            Ok(()) => 200,
            Err(e) => axum::response::IntoResponse::into_response(e)
                .status()
                .as_u16(),
        }
    }

    const STRONG: &str = "3f9c1a7e0b5d4c2a8e6f1b3d5a7c9e0f2b4d6a8c";

    fn with_auth(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(axum::http::header::AUTHORIZATION, v.parse().unwrap());
        h
    }

    fn b64(raw: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(raw)
    }

    /// R227 — o FreeSWITCH (`mod_xml_curl`, `mod_json_cdr`) manda o segredo por
    /// HTTP Basic, como password. Só essa forma passa: nem o segredo como
    /// utilizador, nem outro esquema, nem um Basic certo atrás de um
    /// `X-Voice-Secret` errado, nem um Basic certo contra um segredo recusado.
    #[test]
    fn ivr_basic_takes_the_secret_only_as_the_password() {
        let ok = |h: &HeaderMap| status(authorize_media_secret(STRONG, None, h));

        assert_eq!(
            ok(&with_auth(&format!(
                "Basic {}",
                b64(&format!("freeswitch:{STRONG}"))
            ))),
            200
        );
        // O utilizador não conta, e a password pode ter `:` — corta-se no primeiro.
        assert_eq!(
            ok(&with_auth(&format!("Basic {}", b64(&format!(":{STRONG}"))))),
            200
        );
        let with_colon = "a:b-segredo-com-dois-pontos-0123456789";
        let h = with_auth(&format!("Basic {}", b64(&format!("fs:{with_colon}"))));
        assert_eq!(status(authorize_media_secret(with_colon, None, &h)), 200);

        for (what, value) in [
            (
                "password errada",
                format!("Basic {}", b64("freeswitch:errado")),
            ),
            ("sem dois pontos", format!("Basic {}", b64(STRONG))),
            (
                "segredo como utilizador",
                format!("Basic {}", b64(&format!("{STRONG}:"))),
            ),
            ("base64 inválido", "Basic ###".to_string()),
            (
                "esquema em minúsculas",
                format!("basic {}", b64(&format!("fs:{STRONG}"))),
            ),
            ("Bearer com o segredo", format!("Bearer {STRONG}")),
            ("o segredo cru", STRONG.to_string()),
        ] {
            assert_eq!(ok(&with_auth(&value)), 401, "{what}");
        }

        // Um `X-Voice-Secret` errado não é salvo por um Basic certo.
        let mut both = with_secret("errado");
        both.insert(
            axum::http::header::AUTHORIZATION,
            format!("Basic {}", b64(&format!("fs:{STRONG}")))
                .parse()
                .unwrap(),
        );
        assert_eq!(ok(&both), 401);

        // R154 ganha a tudo: um segredo publicado dá 503 mesmo com o Basic certo.
        let burned = "voice-internal-secret-for-pstn";
        let refusal = crate::config::voice_secret_refusal(burned, false);
        let h = with_auth(&format!("Basic {}", b64(&format!("fs:{burned}"))));
        assert_eq!(status(authorize_media_secret(burned, refusal, &h)), 503);
    }

    /// R154 — sem segredo, ou com o segredo publicado no repositório, as rotas
    /// de IVR dão 503 com razão. Mesmo quem manda o valor «certo».
    #[test]
    fn ivr_refuses_missing_short_or_burned_secret_with_503() {
        use crate::config::voice_secret_refusal;
        for configured in [
            "",
            "curto-demais",
            "voice-internal-secret-for-pstn",
            "dev-voice-secret-abc123",
        ] {
            let refusal = voice_secret_refusal(configured, false);
            assert!(refusal.is_some(), "«{configured}» devia ser recusado");
            let r = authorize_media_secret(
                configured,
                refusal,
                &with_secret(if configured.is_empty() {
                    "x"
                } else {
                    configured
                }),
            );
            assert_eq!(
                status(r),
                503,
                "«{configured}» com o próprio valor no cabeçalho"
            );
            assert_eq!(
                status(authorize_media_secret(
                    configured,
                    refusal,
                    &HeaderMap::new()
                )),
                503
            );
        }
        // Todos os valores queimados são recusados, e a razão é a lista e não
        // o comprimento (ver a razão devolvida): um valor publicado futuro com
        // 32+ caracteres também não pode passar.
        for burned in crate::config::BURNED_VOICE_SECRETS {
            let r = voice_secret_refusal(burned, false).unwrap_or_default();
            assert!(r.contains("publicado"), "«{burned}»: {r}");
        }
        // Defesa em profundidade: vazio sem razão calculada também é 503.
        assert_eq!(
            status(authorize_media_secret("", None, &with_secret(""))),
            503
        );
    }

    #[test]
    fn ivr_rejects_wrong_or_absent_header_with_401() {
        let refusal = crate::config::voice_secret_refusal(STRONG, false);
        assert_eq!(refusal, None);
        assert_eq!(
            status(authorize_media_secret(STRONG, refusal, &HeaderMap::new())),
            401
        );
        assert_eq!(
            status(authorize_media_secret(
                STRONG,
                refusal,
                &with_secret("errado")
            )),
            401
        );
        // Prefixo do certo: o comprimento conta.
        assert_eq!(
            status(authorize_media_secret(
                STRONG,
                refusal,
                &with_secret(&STRONG[..31])
            )),
            401
        );
        let mut quase = STRONG.to_string();
        quase.replace_range(39..40, "1");
        assert_eq!(
            status(authorize_media_secret(
                STRONG,
                refusal,
                &with_secret(&quase)
            )),
            401
        );
    }

    #[test]
    fn ivr_accepts_the_right_strong_secret() {
        let refusal = crate::config::voice_secret_refusal(STRONG, false);
        assert_eq!(
            status(authorize_media_secret(
                STRONG,
                refusal,
                &with_secret(STRONG)
            )),
            200
        );
    }

    /// `DELONIX_ALLOW_INSECURE=1` mantém o valor de dev do Makefile a funcionar,
    /// mas nunca um segredo vazio.
    #[test]
    fn insecure_dev_keeps_the_dev_value_but_not_empty() {
        use crate::config::voice_secret_refusal;
        let dev = "dev-voice-secret-abc123";
        let refusal = voice_secret_refusal(dev, true);
        assert_eq!(refusal, None);
        assert_eq!(
            status(authorize_media_secret(dev, refusal, &with_secret(dev))),
            200
        );
        assert_eq!(
            status(authorize_media_secret(dev, refusal, &with_secret("outro"))),
            401
        );
        assert!(voice_secret_refusal("", true).is_some());
    }

    #[test]
    fn media_backend_defaults_to_freeswitch() {
        assert_eq!(MediaBackend::parse("provider").as_str(), "provider");
        assert_eq!(MediaBackend::parse("freeswitch").as_str(), "freeswitch");
        assert_eq!(MediaBackend::parse("qualquer").as_str(), "freeswitch"); // default residência
    }
}
