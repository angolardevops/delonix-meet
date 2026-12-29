//! Os aparelhos de um ramal móvel e o *wake* por push (ADR-0023, S-01).
//!
//! Um telemóvel com a app morta não tem registo SIP, e a chamada para ele morria em 10 ms. Aqui o
//! servidor sabe QUE aparelhos tem um ramal e COMO acordá-los:
//!
//! 1. **Registo** (sessão): a pessoa regista o aparelho do SEU ramal (`PUT …/my-extension/devices/{id}`),
//!    o administrador lista e revoga os de qualquer ramal da organização. O token de push vive cifrado
//!    em repouso e nunca volta numa resposta. Um aparelho está ligado à sessão que o registou: terminar a
//!    sessão (ADR-0011) desliga-o, sem tocar em `sessions.rs` — o *wake* só olha para aparelhos cuja
//!    sessão não foi revogada.
//! 2. **Wake** (máquina, segredo de voz): o `ramais_dial.lua` pergunta, quando o destino não está
//!    registado, se há aparelhos a acordar (`POST /internal/v1/voice/push/wake`). O servidor resolve o
//!    ramal DENTRO da organização do domínio, manda um push por aparelho e responde `awaiting` — é isso
//!    que decide se o FreeSWITCH segura a chamada ou falha já, como antes.
//!
//! **Fornecedores.** Só o `lab` está ligado: entrega o pedido a um URL do operador (`PUSH_LAB_URL`), por
//! trás da guarda de saída, e serve o laboratório e os testes. `fcm` e `apns_voip` aceitam-se no registo
//! mas **não enviam nada ainda**: não há contas Firebase nem Apple, e um fornecedor que finge enviar dá
//! luz verde sem acordar ninguém. Por isso contam como «não configurados» e não como `awaiting`.
//!
//! **Não provado:** nenhum push chegou a um telemóvel real; só o `lab`, contra um receptor de papel.

use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use delonix_meet_application::extension_devices::{Awaited, DeviceService};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    extension_device as rules,
    extension_devices::{
        ensure_call_id, IncomingCall, MintedPush, PushGateway, PushTokenVault, SealedPush,
        WakeOutcome, WakeTarget,
    },
};
use delonix_meet_facade::extension_devices::{
    DeviceCreated, DeviceInfo, DeviceRegistered, ExtensionDevices, MyExtensionDevices, PutDeviceReq,
};
use delonix_meet_store::telephony::{
    extension_access::PgExtensionAccess, extension_devices::PgExtensionDevices,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    extension_pin::{admin, member},
    seiva_ports::AuditTrail,
    sessions::to_domain,
    AppState,
};

/// Quanto tempo o servidor dá aos fornecedores para responder. O `mod_curl` do Lua espera 6 s: o
/// *wake* tem de voltar antes disso, e um fornecedor lento não pode prender a chamada.
const WAKE_BUDGET: Duration = Duration::from_secs(4);

/// O token de push cifra-se amarrado ao aparelho (R286).
fn token_aad(device: Uuid) -> String {
    format!("voice_devices.push_token:{device}")
}

fn open_token(state: &AppState, push: &SealedPush) -> Result<String, ApiError> {
    let aad = token_aad(push.device_id);
    crate::secrets_at_rest::open(&state.config, &push.token_sealed, &aad)
}

struct Vault<'a>(&'a AppState);

impl PushTokenVault for Vault<'_> {
    fn seal(&self, device: Uuid, token: &str) -> Result<String, DomainError> {
        let aad = token_aad(device);
        crate::secrets_at_rest::seal(&self.0.config, token, &aad).map_err(to_domain)
    }

    fn open(&self, device: Uuid, sealed: &str) -> Result<String, DomainError> {
        let aad = token_aad(device);
        crate::secrets_at_rest::open(&self.0.config, sealed, &aad).map_err(to_domain)
    }

    fn hash(&self, token: &str) -> String {
        crate::crypto::sha256_hex(token)
    }
}

/// Os fornecedores de push, por trás da guarda de saída.
struct Gateway<'a>(&'a AppState);

#[async_trait::async_trait]
impl PushGateway for Gateway<'_> {
    fn mints(&self) -> bool {
        let config = &self.0.config;
        config.push_delonix_url.is_some() && config.push_delonix_key.is_some()
    }

    async fn mint(&self, platform: rules::Platform) -> Result<MintedPush, DomainError> {
        mint_delonix(self.0, platform.as_str()).await
    }

    async fn revoke(&self, push_device: Uuid) -> bool {
        revoke_delonix(self.0, push_device).await
    }

    async fn wake(&self, targets: &[WakeTarget], call: IncomingCall<'_>) -> WakeOutcome {
        let sends = targets
            .iter()
            .map(|d| send(self.0, d, call.call, call.caller));
        let all = futures_util::future::join_all(sends);
        let outcomes = tokio::time::timeout(WAKE_BUDGET, all)
            .await
            .unwrap_or_else(|_| {
                tracing::warn!("wake: um fornecedor não respondeu a tempo");
                Vec::new()
            });
        let mut done = WakeOutcome::default();
        for outcome in outcomes {
            match outcome {
                Outcome::Sent => done.sent += 1,
                Outcome::NotConfigured => done.not_configured += 1,
                Outcome::Failed => done.failed += 1,
            }
        }
        done
    }
}

type Devices<'a> =
    DeviceService<PgExtensionDevices, PgExtensionAccess, Vault<'a>, Gateway<'a>, AuditTrail>;

fn service(state: &AppState) -> Devices<'_> {
    let db = &state.db;
    DeviceService {
        devices: PgExtensionDevices { db: db.clone() },
        extensions: PgExtensionAccess { db: db.clone() },
        vault: Vault(state),
        push: Gateway(state),
        audit: AuditTrail::new(db.clone()),
    }
}

/// Varredor dos aparelhos por revogar no delonix-push. Devolve quantos revogou.
pub async fn reconcile_delonix(state: &AppState) -> usize {
    service(state).revoke_upstream().await
}

/// Cria o aparelho no delonix-push (`POST /v1/devices`) com a chave do projecto.
async fn mint_delonix(state: &AppState, platform: &str) -> Result<MintedPush, DomainError> {
    #[derive(Deserialize)]
    struct Minted {
        device_id: Uuid,
        device_secret: String,
    }
    let unavailable = || {
        DomainError::precondition(
            "devices.push_unavailable",
            "o serviço de push não respondeu: tente de novo daqui a pouco",
        )
    };
    let (Some(base), Some(key)) = (
        state.config.push_delonix_url.as_deref(),
        state.config.push_delonix_key.as_deref(),
    ) else {
        return Err(unavailable());
    };
    let base = base.trim_end_matches('/');
    let url = state
        .outbound
        .check_operator_url(&format!("{base}/v1/devices"))
        .await
        .map_err(|_| unavailable())?;
    let r = state
        .outbound
        .operator()
        .post(url)
        .bearer_auth(key)
        .json(&serde_json::json!({ "platform": platform }))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !r.status().is_success() {
        tracing::warn!(status = %r.status(), "delonix-push recusou cunhar o aparelho");
        return Err(unavailable());
    }
    let m: Minted = r.json().await.map_err(|_| unavailable())?;
    Ok(MintedPush {
        url: base.to_string(),
        device_id: m.device_id,
        device_secret: m.device_secret,
    })
}

/// Revoga o aparelho no delonix-push. `true` se ficou revogado (204, ou 404: já
/// não existe).
async fn revoke_delonix(state: &AppState, push_device: Uuid) -> bool {
    let (Some(base), Some(key)) = (
        state.config.push_delonix_url.as_deref(),
        state.config.push_delonix_key.as_deref(),
    ) else {
        return false;
    };
    let Ok(url) = state
        .outbound
        .check_operator_url(&format!(
            "{}/v1/devices/{push_device}",
            base.trim_end_matches('/')
        ))
        .await
    else {
        return false;
    };
    match state
        .outbound
        .operator()
        .delete(url)
        .bearer_auth(key)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) => r.status().is_success() || r.status() == StatusCode::NOT_FOUND,
        Err(_) => false,
    }
}

// ---------- Registo (sessão) ----------

/// A pessoa regista (ou renova) o aparelho do SEU ramal. O `id` é da app: repetir o pedido com o mesmo
/// `id` renova o token em vez de criar outro aparelho. Um aparelho revogado não ressuscita: a app pede
/// com um `id` novo.
#[utoipa::path(
    put, path = "/api/orgs/{org_id}/my-extension/devices/{device_id}", tag = "voice",
    security(("session" = [])),
    params(
        ("org_id" = Uuid, Path, description = "Organização."),
        ("device_id" = Uuid, Path, description = "Identificador do aparelho, escolhido pela app (UUID).")
    ),
    request_body = PutDeviceReq,
    responses(
        (status = 201, body = DeviceCreated, description = "Aparelho criado (com `delonix_push` se o fornecedor é `delonix`)."),
        (status = 200, body = DeviceInfo, description = "Aparelho já existia: token renovado."),
        (status = 400, body = crate::openapi::ErrorBody, description = "`devices.platform_invalid`, `devices.provider_invalid`, `devices.provider_platform_mismatch`, `devices.token_invalid` ou `devices.app_version_invalid`."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "Não é membro activo, não tem ramal (`ramais.no_extension`), ou o `id` é de outro aparelho."),
        (status = 409, body = crate::openapi::ErrorBody, description = "`devices.revoked` (usar um `id` novo) ou `devices.too_many`."),
        (status = 422, body = crate::openapi::ErrorBody, description = "`devices.needs_session` (token anterior às sessões) ou `ramais.extension_inactive`."),
    )
)]
pub async fn put_my_device(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, device_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<PutDeviceReq>,
) -> Result<Response, ApiError> {
    let caller = member(&state, org_id, auth.user_id).await?;
    let registered = service(&state)
        .register(&caller, auth.session_id, device_id, req)
        .await?;
    let created = match registered {
        DeviceRegistered::Created(created) => created,
        DeviceRegistered::Renewed(device) => return Ok(Json(device).into_response()),
    };
    let location = format!("/api/orgs/{org_id}/my-extension/devices/{device_id}");
    let location = HeaderValue::from_str(&location).map_err(DomainError::internal)?;
    let headers = [(header::LOCATION, location)];
    Ok((StatusCode::CREATED, headers, Json(created)).into_response())
}

/// Os aparelhos activos do SEU ramal (no máximo oito: não há paginação). Nunca devolve o token.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/my-extension/devices", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização.")),
    responses(
        (status = 200, body = Vec<DeviceInfo>),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "Não é membro activo, ou não tem ramal (`ramais.no_extension`)."),
    )
)]
pub async fn list_my_devices(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<Vec<DeviceInfo>>, ApiError> {
    let caller = member(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).mine(&caller).await?))
}

/// A pessoa desliga um aparelho do SEU ramal.
#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/my-extension/devices/{device_id}", tag = "voice",
    security(("session" = [])),
    params(
        ("org_id" = Uuid, Path, description = "Organização."),
        ("device_id" = Uuid, Path, description = "Aparelho.")
    ),
    responses(
        (status = 204, description = "Aparelho desligado: deixa de ser acordado."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "Não é membro activo, não tem ramal, ou o aparelho não é seu (ou já está revogado)."),
    )
)]
pub async fn delete_my_device(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, device_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let caller = member(&state, org_id, auth.user_id).await?;
    service(&state).revoke_mine(&caller, device_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- Gestão (administrador) ----------

/// O administrador lista os aparelhos activos de um ramal da organização.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/extensions/{id}/devices", tag = "voice",
    security(("session" = [])),
    params(
        ("org_id" = Uuid, Path, description = "Organização."),
        ("id" = Uuid, Path, description = "Ramal.")
    ),
    responses(
        (status = 200, body = Vec<DeviceInfo>),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "O ramal não existe NESTA organização."),
    )
)]
pub async fn list_extension_devices(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<DeviceInfo>>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).list(&caller, id).await?))
}

/// O administrador desliga um aparelho de um ramal da organização («terminar o telemóvel»).
#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/extensions/{id}/devices/{device_id}", tag = "voice",
    security(("session" = [])),
    params(
        ("org_id" = Uuid, Path, description = "Organização."),
        ("id" = Uuid, Path, description = "Ramal."),
        ("device_id" = Uuid, Path, description = "Aparelho.")
    ),
    responses(
        (status = 204, description = "Aparelho desligado."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "O ramal ou o aparelho não existem NESTA organização."),
    )
)]
pub async fn delete_extension_device(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id, device_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    service(&state).revoke(&caller, id, device_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- Wake (máquina) ----------

#[derive(Debug, Deserialize)]
pub struct WakeReq {
    /// O domínio SIP do destino (o realm): é dele que sai a organização.
    domain: String,
    /// O utilizador SIP do destino.
    sip_username: String,
    /// O UUID do canal do FreeSWITCH: dá idempotência ao pedido.
    call_uuid: String,
    /// O utilizador SIP de quem liga, como o FreeSWITCH o autenticou (vazio se a chamada vem de fora). É
    /// metade da credencial dele: **nunca** vai para o telemóvel de outra pessoa. O servidor traduz-o para o
    /// número curto do chamador DESTA organização (ver [`caller_label`]).
    #[serde(default)]
    caller_sip_username: String,
}

#[derive(Debug, Serialize)]
pub struct WakeResp {
    /// O FreeSWITCH segura a chamada só se for `true`.
    pub(crate) awaiting: bool,
    /// Quantos aparelhos foram acordados (ou já o tinham sido por este `call_uuid`).
    pub(crate) devices: i64,
}

impl From<Awaited> for WakeResp {
    fn from(Awaited(devices): Awaited) -> Self {
        Self {
            awaiting: devices > 0,
            devices,
        }
    }
}

/// O que se manda a um aparelho: só o que a app precisa para o ecrã de chamada e para casar o INVITE.
/// Nunca credenciais, nunca o token de outro aparelho.
#[derive(Debug, Serialize)]
struct WakePush<'a> {
    kind: &'static str,
    device_id: Uuid,
    platform: &'a str,
    call_uuid: &'a str,
    caller: &'a str,
}

enum Outcome {
    Sent,
    NotConfigured,
    Failed,
}

/// O FreeSWITCH pergunta se há aparelhos a acordar para um ramal sem registo (`ramais_dial.lua`, S-02).
/// Rota de máquina, no listener interno, autenticada pelo segredo de voz. **Nunca diz porquê** não há
/// ninguém a acordar (domínio desconhecido, ramal inexistente, sem aparelhos, limite): a resposta é a
/// mesma, e o chamador deixa de esperar.
pub async fn ivr_push_wake(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<WakeReq>,
) -> Result<Json<WakeResp>, ApiError> {
    crate::voice::check_media_secret(&state, &headers)?;
    ensure_call_id(&req.call_uuid)?;
    let Some(org) = crate::ramais::org_id_by_sip_domain(&state, &req.domain).await else {
        return Ok(Json(WakeResp::from(Awaited::default())));
    };
    let (called, caller) = (&req.sip_username, &req.caller_sip_username);
    let service = service(&state);
    let woke = service.wake_account(org, called, &req.call_uuid, caller);
    Ok(Json(woke.await?.into()))
}

/// O ramal tem registo no FreeSWITCH? `None` se não se consegue saber (sem Event Socket, ou um erro): quem
/// chama trata isso como «não sei» e segue como se esta funcionalidade não existisse.
pub(crate) async fn ramal_registado(
    state: &AppState,
    sip_username: &str,
    domain: &str,
) -> Option<bool> {
    let sip = state.telephony.sip.as_ref()?;
    sip.extension_registered(sip_username, domain).await.ok()
}

/// O núcleo do *wake*, partilhado pelo FreeSWITCH (`ivr_push_wake`) e pelas chamadas que o próprio servidor
/// origina (ligar a partir da sala): limite por ramal e por minuto, aparelhos activos de sessões vivas, um push
/// por (chamada, aparelho). `caller` já vem traduzido para o número curto (ver [`caller_label`]).
pub(crate) async fn acordar_ramal(
    state: &Arc<AppState>,
    org_id: Uuid,
    extension_id: Uuid,
    number: &str,
    call_uuid: &str,
    caller: &str,
) -> Result<WakeResp, ApiError> {
    let incoming = IncomingCall {
        call: call_uuid,
        caller,
    };
    let service = service(state);
    let woke = service.wake(org_id, extension_id, number, incoming);
    Ok(woke.await?.into())
}

async fn send(state: &AppState, d: &WakeTarget, call_uuid: &str, caller: &str) -> Outcome {
    let Some(provider) = rules::Provider::parse(&d.push.provider) else {
        return Outcome::Failed;
    };
    match provider {
        rules::Provider::Lab => send_lab(state, d, call_uuid, caller).await,
        rules::Provider::Delonix => send_delonix(state, d, call_uuid, caller).await,
        // FCM e APNs ainda não existem (sem conta Firebase nem Apple): não fingem que enviaram.
        rules::Provider::Fcm | rules::Provider::ApnsVoip => Outcome::NotConfigured,
    }
}

/// O serviço `delonix-push`: `POST {PUSH_DELONIX_URL}/v1/messages` com a chave do projecto. O token do aparelho
/// é o `device_id` que o serviço devolveu. A mensagem leva só o que a app precisa (`call_uuid` e o número curto
/// de quem liga, nunca o utilizador SIP) e expira depressa: uma chamada que tocou há um minuto já não interessa.
async fn send_delonix(state: &AppState, d: &WakeTarget, call_uuid: &str, caller: &str) -> Outcome {
    let (Some(base), Some(key)) = (
        state.config.push_delonix_url.as_deref(),
        state.config.push_delonix_key.as_deref(),
    ) else {
        return Outcome::NotConfigured;
    };
    let Ok(token) = open_token(state, &d.push) else {
        return Outcome::Failed;
    };
    let Ok(target) = token.parse::<Uuid>() else {
        return Outcome::Failed;
    };
    let url = match state
        .outbound
        .check_operator_url(&format!("{}/v1/messages", base.trim_end_matches('/')))
        .await
    {
        Ok(u) => u,
        Err(_) => {
            tracing::warn!("PUSH_DELONIX_URL recusado pela guarda de saída");
            return Outcome::Failed;
        }
    };
    let body = serde_json::json!({
        "device_id": target,
        "priority": "high",
        "ttl_secs": 60,
        "collapse_key": format!("call:{call_uuid}"),
        "idempotency_key": format!("wake:{call_uuid}"),
        "payload": { "kind": "incoming_call", "call_uuid": call_uuid, "caller": caller },
    });
    match state
        .outbound
        .operator()
        .post(url)
        .bearer_auth(key)
        .json(&body)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => Outcome::Sent,
        Ok(r) => {
            tracing::warn!(status = %r.status(), "delonix-push recusou o wake");
            Outcome::Failed
        }
        Err(_) => Outcome::Failed,
    }
}

/// O fornecedor de laboratório: entrega o pedido ao URL do operador. O token abre-se só para provar
/// que é legível com a chave actual; **não vai no pedido** (o receptor identifica o aparelho pelo `id`).
async fn send_lab(state: &AppState, d: &WakeTarget, call_uuid: &str, caller: &str) -> Outcome {
    let Some(url) = state.config.push_lab_url.as_deref() else {
        return Outcome::NotConfigured;
    };
    if open_token(state, &d.push).is_err() {
        return Outcome::Failed;
    }
    let url = match state.outbound.check_operator_url(url).await {
        Ok(u) => u,
        Err(_) => {
            tracing::warn!("PUSH_LAB_URL recusado pela guarda de saída");
            return Outcome::Failed;
        }
    };
    let body = WakePush {
        kind: "incoming_call",
        device_id: d.push.device_id,
        platform: &d.platform,
        call_uuid,
        caller,
    };
    match state.outbound.operator().post(url).json(&body).send().await {
        Ok(r) if r.status().is_success() => Outcome::Sent,
        Ok(r) => {
            tracing::warn!(status = %r.status(), "fornecedor lab recusou o wake");
            Outcome::Failed
        }
        Err(_) => Outcome::Failed,
    }
}
