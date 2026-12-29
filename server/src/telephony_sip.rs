//! Registo SIP da organização (ADR-0009 §5).
//!
//! - `GET  /api/orgs/{org_id}/telephony/sip-settings`                      domínio, SBC, transporte, codecs (sem password)
//! - `PUT  /api/orgs/{org_id}/telephony/sip-settings`                      substitui (password write-only)
//! - `POST /api/orgs/{org_id}/telephony/sip-settings/reveal-credentials`   «Ver credenciais»: reautenticação + auditoria
//! - `GET  /api/orgs/{org_id}/telephony/sip-registration`                  estado MEDIDO (SBC, media, troncos, qualidade)
//! - `POST /api/orgs/{org_id}/telephony/sip-registration/restart`          «Reiniciar registo» (`202`)
//! - `POST /internal/v1/telephony/edge/sip-account`                        o bordo autentica a central (ADR-0016)

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use delonix_meet_application::telephony_sip::{MeasuredTrunks, TelephonySipService};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    ports::{PortError, SipSnapshot},
    sip_account::{Reauthentication, Reauthenticator, SipPlane, SipSecrets},
};
use delonix_meet_facade::{
    telephony_sip::{
        Channels, ComponentStatus, PutSipSettingsReq, Quality, RestartResp, RevealReq,
        RevealedCredentials, SipRegistration, SipSettings, TelephonySip, TrunkCounts,
    },
    telephony_trunk::Trunk,
    Caller,
};
use delonix_meet_store::telephony::{routing::PgRouting, sip_account::PgSipAccounts};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    auth::AuthUser, error::ApiError, seiva_ports::AuditTrail, sessions::to_domain, AppState,
};

fn aad(org_id: &Uuid) -> String {
    format!("telephony_sip_settings.password:{org_id}")
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        get_settings,
        put_settings,
        reveal_credentials,
        registration,
        restart_registration
    ),
    components(schemas(
        SipSettings,
        PutSipSettingsReq,
        RevealReq,
        RevealedCredentials,
        SipRegistration,
        ComponentStatus,
        TrunkCounts,
        Channels,
        Quality,
        RestartResp
    ))
)]
pub struct ApiDoc;

/// O que a conta SIP precisa desta instalação: chaves, identidade e sinalização.
struct Installation<'a>(&'a AppState);

impl SipSecrets for Installation<'_> {
    fn seal(&self, org: Uuid, plain: &str) -> Result<String, DomainError> {
        crate::secrets_at_rest::seal(&self.0.config, plain, &aad(&org)).map_err(to_domain)
    }

    fn open(&self, org: Uuid, sealed: &str) -> Result<String, DomainError> {
        crate::secrets_at_rest::open(&self.0.config, sealed, &aad(&org)).map_err(to_domain)
    }
}

#[async_trait::async_trait]
impl Reauthenticator for Installation<'_> {
    fn is_blocked(&self, user: Uuid) -> bool {
        self.0
            .telephony_reveal_limiter
            .is_blocked(&user.to_string())
    }

    fn note_failure(&self, user: Uuid) {
        self.0.telephony_reveal_limiter.check(&user.to_string());
    }

    async fn verify(
        &self,
        user: Uuid,
        password: Option<&str>,
        mfa_code: Option<&str>,
    ) -> Result<Reauthentication, DomainError> {
        let hash: Option<String> =
            sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
                .bind(user)
                .fetch_optional(&self.0.db)
                .await
                .map_err(DomainError::internal)?;
        let hash = hash.filter(|h| !h.is_empty());
        let has_mfa = crate::mfa::activo(&self.0.db, user)
            .await
            .map_err(to_domain)?;
        let confirmed = match (password, mfa_code, &hash) {
            (Some(password), _, Some(hash)) => crate::auth::verify_password(password, hash),
            (_, Some(code), _) if has_mfa => crate::mfa::consome_codigo(self.0, user, code)
                .await
                .map_err(to_domain)?,
            (_, _, None) if !has_mfa => return Ok(Reauthentication::Impossible),
            _ => false,
        };
        Ok(match confirmed {
            true => Reauthentication::Confirmed,
            false => Reauthentication::Denied,
        })
    }
}

#[async_trait::async_trait]
impl SipPlane for Installation<'_> {
    fn is_configured(&self) -> bool {
        self.0.telephony.sip.is_some()
    }

    fn has_sbc(&self) -> bool {
        self.0.config.telephony_kamailio_rpc_url.is_some()
    }

    async fn snapshot(&self) -> Option<SipSnapshot> {
        crate::telephony_trunks::snapshot_for(self.0, &[]).await.0
    }

    async fn restart(&self, gateways: &[String]) -> Result<(), PortError> {
        match &self.0.telephony.sip {
            Some(sip) => sip.restart_registration(gateways).await,
            None => Err(PortError::NotConfigured("sem TELEPHONY_ESL_ADDR".into())),
        }
    }
}

#[async_trait::async_trait]
impl MeasuredTrunks for Installation<'_> {
    async fn measured(&self, org: Uuid) -> Result<Vec<Trunk>, DomainError> {
        crate::telephony_trunks::all_with_status(self.0, org)
            .await
            .map_err(to_domain)
    }
}

fn service(
    state: &AppState,
) -> TelephonySipService<
    PgSipAccounts,
    Installation<'_>,
    Installation<'_>,
    Installation<'_>,
    Installation<'_>,
    PgRouting,
    AuditTrail,
> {
    TelephonySipService {
        accounts: PgSipAccounts {
            db: state.db.clone(),
        },
        secrets: Installation(state),
        identity: Installation(state),
        plane: Installation(state),
        trunks: Installation(state),
        routing: crate::telephony_service::routing(state),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Só um administrador da organização passa daqui (`org.administer`).
async fn admin(state: &AppState, org_id: Uuid, user_id: Uuid) -> Result<Caller, ApiError> {
    crate::org::require_admin_pub(state, org_id, user_id).await?;
    Ok(Caller::verified(user_id, org_id))
}

/// Configuração SIP da org (sem a password).
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/sip-settings", operation_id = "get_sip_settings", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = SipSettings),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_settings(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<SipSettings>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).settings(&caller).await?))
}

/// Substitui a configuração SIP (singleton).
#[utoipa::path(
    put, path = "/api/orgs/{org_id}/telephony/sip-settings", operation_id = "put_sip_settings", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = PutSipSettingsReq,
    responses(
        (status = 200, body = SipSettings),
        (status = 400, body = crate::openapi::ErrorBody, description = "`telephony.invalid_domain`, `telephony.invalid_codec`, `telephony.srtp_requires_tls`, …"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`telephony.sip_domain_taken`: o domínio decide a org das chamadas que entram, e é único."),
        (status = 422, body = crate::openapi::ErrorBody, description = "`secrets.encryption_unconfigured`"),
    )
)]
pub async fn put_settings(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<PutSipSettingsReq>,
) -> Result<Json<SipSettings>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).save(&caller, req).await?))
}

/// «Ver credenciais»: devolve a password SIP depois de reautenticar quem pede
/// (password da conta, ou código MFA para contas SSO). Cada sucesso e cada
/// falha ficam na auditoria; falhas repetidas bloqueiam 5 minutos.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/telephony/sip-settings/reveal-credentials", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = RevealReq,
    responses(
        (status = 200, body = RevealedCredentials),
        (status = 401, body = crate::openapi::ErrorBody, description = "Sessão inválida."),
        (status = 403, body = crate::openapi::ErrorBody, description = "`telephony.reauth_failed` ou `telephony.reauth_unavailable` (conta sem password e sem MFA)."),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "`telephony.credentials_not_configured`"),
        (status = 429, body = crate::openapi::ErrorBody, description = "`telephony.reauth_rate_limited`"),
    )
)]
pub async fn reveal_credentials(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<RevealReq>,
) -> Result<Json<RevealedCredentials>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).reveal(&caller, req).await?))
}

/// Estado do registo SIP, medido agora no SBC e no media server, com o resumo
/// dos troncos e a qualidade das últimas 24 h de CDRs.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/sip-registration", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = SipRegistration),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn registration(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<SipRegistration>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).registration(&caller).await?))
}

/// «Reiniciar registo»: pede ao FreeSWITCH novo REGISTER de todos os troncos
/// da org. Não espera pelo resultado (lê-se em `sip-registration`).
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/telephony/sip-registration/restart", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 202, body = RestartResp),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "`telephony.not_configured`"),
        (status = 503, body = crate::openapi::ErrorBody, description = "`telephony.media_server_unavailable`"),
    )
)]
pub async fn restart_registration(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<(StatusCode, Json<RestartResp>), ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let asked = service(&state).restart(&caller).await?;
    Ok((StatusCode::ACCEPTED, Json(asked)))
}

// ---------- O bordo autentica a central da organização (ADR-0016) ----------

#[derive(Deserialize)]
pub struct EdgeSipAccountReq {
    /// O realm do digest: o domínio SIP que a central apresentou.
    pub domain: String,
    /// O utilizador do digest.
    pub username: String,
}

/// `POST /internal/v1/telephony/edge/sip-account` — o HA1 da conta SIP de uma
/// organização, para o bordo (Kamailio) verificar o digest de uma central.
///
/// É o primeiro consumidor das credenciais do «Registo SIP» (ADR-0009 §5): até
/// aqui a conta guardava-se e mostrava-se, e nada se autenticava com ela.
///
/// Só no listener interno e com o segredo da media, como o directório dos
/// ramais: o HA1 vale o mesmo que a password para o digest. A resposta é texto
/// simples (o HA1 e mais nada) porque quem a lê é o `http_client` do Kamailio,
/// que entrega a primeira linha do corpo.
///
/// Todas as recusas são o mesmo `404` — domínio desconhecido, utilizador que
/// não é o da conta, conta sem password: quem pergunta não distingue «não
/// existe» de «errou».
pub async fn edge_sip_account(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<EdgeSipAccountReq>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse as _;
    crate::voice::check_media_secret(&state, &headers)?;
    let ha1 = ha1_for_edge(&state, &req.domain, &req.username)
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok((
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )],
        ha1,
    )
        .into_response())
}

/// O HA1 de `(domínio, utilizador)`, se for essa a conta SIP de uma organização.
///
/// O realm entra no HA1 TAL COMO veio: quem ligou calculou a resposta com o
/// realm do desafio, letra por letra. A organização procura-se sem olhar a
/// maiúsculas (o índice é sobre `lower(domain)`).
pub(crate) async fn ha1_for_edge(
    state: &AppState,
    domain: &str,
    username: &str,
) -> Result<Option<String>, ApiError> {
    let password = service(state).password_for_edge(domain, username).await?;
    let (domain, username) = (domain.trim(), username.trim());
    Ok(password.map(|p| crate::ramais::compute_ha1(username, domain, &p)))
}

/// A organização dona de um domínio SIP, se a conta dela estiver completa
/// (utilizador e password): é com essa conta que o bordo autentica a central, e
/// uma conta incompleta não autenticou ninguém.
pub(crate) async fn org_for_sip_domain(
    state: &AppState,
    domain: &str,
) -> Result<Option<Uuid>, ApiError> {
    Ok(service(state).org_for_domain(domain).await?)
}
