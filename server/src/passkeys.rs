//! Chaves de acesso (WebAuthn / passkeys) como SEGUNDO factor — ADR-0011 — e o
//! resumo «Segurança» da conta.
//!
//! Contrato (BFF, sessão, sempre a própria conta):
//! - `GET    /api/users/me/security`                          resumo: password, TOTP, chaves, exigência da org
//! - `GET    /api/users/me/passkeys`                          as minhas chaves
//! - `GET    /api/users/me/passkeys/{passkey_id}`             uma
//! - `POST   /api/users/me/passkeys/begin-registration`       método personalizado: opções para o browser (exige reautenticação)
//! - `POST   /api/users/me/passkeys`                          conclui o registo → `201` + `Location`
//! - `DELETE /api/users/me/passkeys/{passkey_id}`             remove (exige reautenticação; protege o último factor)
//!
//! Login (sem sessão, com o desafio de MFA do `/api/auth/login`):
//! - `POST /api/auth/login/mfa/passkey-options`  opções de autenticação para as chaves da conta
//! - `POST /api/auth/login/mfa/passkey`          conclui → sessão
//!
//! **Sem palavra-passe NÃO** (ADR-0011): a chave de acesso substitui o código
//! TOTP, não a password. Numa conta gerida pelo Odoo, a password é o que prova
//! que a pessoa continua activa no ERP; entrar só com a chave contornava isso.
//!
//! O estado de cada cerimónia vive na base (`webauthn_ceremonies`), é consumido
//! UMA vez e expira ao fim de cinco minutos: um desafio reutilizável seria um
//! replay, e guardá-lo em memória partia com duas réplicas.

use axum::{
    extract::{ConnectInfo, Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;
use webauthn_rs::prelude::{
    Passkey, PublicKeyCredential, RegisterPublicKeyCredential, Webauthn, WebauthnBuilder,
};

use delonix_meet_application::passkeys::PasskeyService;
use delonix_meet_domain::identity::passkeys::{
    AccountLabel, Authenticator, AuthenticatorError, Challenge, StoredCredential,
};
use delonix_meet_facade::passkeys::{
    FinishRegistrationReq, PasskeyInfo, PasskeyList, Passkeys, WebauthnOptions,
};
use delonix_meet_store::identity::{mfa::PgMfa, passkeys::PgPasskeys};

use crate::mfa::OrgPolicy;
use crate::seiva_ports::AuditTrail;
use crate::{auth::AuthUser, error::ApiError, AppState};

/// Constrói o `Webauthn` a partir da configuração. `None` sem RP ID e origem —
/// e aí as rotas respondem `passkeys.not_configured` em vez de inventar.
pub fn build(config: &crate::config::Config) -> Option<Arc<Webauthn>> {
    let rp_id = config.webauthn_rp_id.as_deref()?;
    let origin = config.webauthn_rp_origin.as_deref()?;
    let origin = match webauthn_rs::prelude::Url::parse(origin) {
        Ok(u) => u,
        Err(e) => {
            tracing::error!(error = %e, "WEBAUTHN_RP_ORIGIN inválido — chaves de acesso desligadas");
            return None;
        }
    };
    match WebauthnBuilder::new(rp_id, &origin).and_then(|b| b.rp_name("Delonix Meet").build()) {
        Ok(w) => Some(Arc::new(w)),
        Err(e) => {
            tracing::error!(error = %e, "WEBAUTHN_RP_ID/ORIGIN incoerentes — chaves de acesso desligadas");
            None
        }
    }
}

/// O porto [`Authenticator`] sobre a `webauthn-rs`.
struct WebauthnRs(Arc<Webauthn>);

fn broken(e: impl std::fmt::Display) -> AuthenticatorError {
    AuthenticatorError::Broken(e.to_string())
}

fn refused(e: impl std::fmt::Display) -> AuthenticatorError {
    tracing::info!(error = %e, "WebAuthn recusado");
    AuthenticatorError::Refused(e.to_string())
}

fn malformed(e: impl std::fmt::Display) -> AuthenticatorError {
    tracing::info!(error = %e, "WebAuthn ilegível");
    AuthenticatorError::Malformed(e.to_string())
}

fn parse(stored: &[StoredCredential]) -> Result<Vec<(Uuid, Passkey)>, AuthenticatorError> {
    stored
        .iter()
        .map(|c| {
            serde_json::from_value(c.credential.clone())
                .map(|p| (c.id, p))
                .map_err(broken)
        })
        .collect()
}

fn challenge(
    options: impl Serialize,
    state: impl Serialize,
) -> Result<Challenge, AuthenticatorError> {
    Ok(Challenge {
        options: serde_json::to_value(options).map_err(broken)?,
        state: serde_json::to_value(state).map_err(broken)?,
    })
}

impl Authenticator for WebauthnRs {
    fn start_registration(
        &self,
        user_id: Uuid,
        account: &AccountLabel,
        existing: &[StoredCredential],
    ) -> Result<Challenge, AuthenticatorError> {
        let exclude = parse(existing)?
            .iter()
            .map(|(_, p)| p.cred_id().clone())
            .collect();
        let (options, state) = self
            .0
            .start_passkey_registration(user_id, &account.email, &account.name, Some(exclude))
            .map_err(broken)?;
        challenge(options, state)
    }

    fn verify_registration(
        &self,
        state: Value,
        response: Value,
    ) -> Result<(String, Value), AuthenticatorError> {
        let state = serde_json::from_value(state).map_err(broken)?;
        let response: RegisterPublicKeyCredential =
            serde_json::from_value(response).map_err(malformed)?;
        let passkey = self
            .0
            .finish_passkey_registration(&response, &state)
            .map_err(refused)?;
        let credential_id = serde_json::to_value(passkey.cred_id())
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .ok_or_else(|| broken("credential id"))?;
        Ok((
            credential_id,
            serde_json::to_value(&passkey).map_err(broken)?,
        ))
    }

    fn start_authentication(
        &self,
        existing: &[StoredCredential],
    ) -> Result<Challenge, AuthenticatorError> {
        let passkeys: Vec<Passkey> = parse(existing)?.into_iter().map(|(_, p)| p).collect();
        let (options, state) = self
            .0
            .start_passkey_authentication(&passkeys)
            .map_err(broken)?;
        challenge(options, state)
    }

    fn verify_authentication(
        &self,
        state: Value,
        response: Value,
        existing: &[StoredCredential],
    ) -> Result<Vec<StoredCredential>, AuthenticatorError> {
        let state = serde_json::from_value(state).map_err(broken)?;
        let response: PublicKeyCredential = serde_json::from_value(response).map_err(malformed)?;
        let result = self
            .0
            .finish_passkey_authentication(&response, &state)
            .map_err(refused)?;
        parse(existing)?
            .into_iter()
            .filter(|(_, p)| p.cred_id() == result.cred_id())
            .map(|(id, mut p)| {
                p.update_credential(&result);
                serde_json::to_value(&p)
                    .map(|credential| StoredCredential { id, credential })
                    .map_err(broken)
            })
            .collect()
    }
}

type Service<'a> = PasskeyService<PgPasskeys, PgMfa, WebauthnRs, OrgPolicy<'a>, AuditTrail>;

fn service(state: &AppState) -> Service<'_> {
    PasskeyService {
        repository: PgPasskeys::new(state.db.clone()),
        factors: PgMfa::new(state.db.clone()),
        authenticator: state.webauthn.clone().map(WebauthnRs),
        policy: OrgPolicy(state),
        audit: AuditTrail::new(state.db.clone()),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasskeyChallengeReq {
    /// O `mfa_token` do desafio devolvido por `/api/auth/login`.
    pub mfa_token: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasskeyLoginReq {
    pub mfa_token: String,
    pub ceremony_id: Uuid,
    /// O `PublicKeyCredential` devolvido por `navigator.credentials.get`.
    #[schema(value_type = Object)]
    pub credential: serde_json::Value,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TotpStatus {
    pub enabled: bool,
    pub pending: bool,
    pub backup_codes_left: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PasskeysStatus {
    pub count: i64,
    /// `available` | `not_configured` (sem RP ID/origem nesta instalação).
    pub availability: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SecurityOverview {
    /// Há pelo menos um segundo factor (TOTP ou chave de acesso).
    pub two_factor_enabled: bool,
    /// Uma organização activa da pessoa exige 2FA: o último factor não se remove.
    pub required_by_organization: bool,
    pub password: crate::account::PasswordStatus,
    pub totp: TotpStatus,
    pub passkeys: PasskeysStatus,
    /// Reautenticação recente NESTA sessão (para alterar factores).
    pub reauthenticated_until: Option<DateTime<Utc>>,
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        security,
        list,
        get_one,
        begin_registration,
        finish_registration,
        delete,
        login_options,
        login
    ),
    components(schemas(
        PasskeyInfo,
        PasskeyList,
        WebauthnOptions,
        FinishRegistrationReq,
        PasskeyChallengeReq,
        PasskeyLoginReq,
        TotpStatus,
        PasskeysStatus,
        SecurityOverview
    ))
)]
pub struct ApiDoc;

// ---------------------------------------------------------------------------
//  Endpoints da conta
// ---------------------------------------------------------------------------

/// «Segurança»: o estado da password, do TOTP e das chaves de acesso.
#[utoipa::path(
    get, path = "/api/users/me/security", tag = "security",
    security(("session" = [])),
    responses(
        (status = 200, body = SecurityOverview),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn security(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<SecurityOverview>, ApiError> {
    let totp = crate::mfa::status(&state, auth.user_id).await?;
    let factors = crate::mfa::factors(&state.db, auth.user_id).await?;
    let password = crate::account::password_status(&state, auth.user_id).await?;
    let reauth_until = auth.reauthenticated_at.and_then(|t| {
        let until = t + chrono::Duration::seconds(
            delonix_meet_domain::identity::session::REAUTH_WINDOW_SECS,
        );
        (until > Utc::now()).then_some(until)
    });
    Ok(Json(SecurityOverview {
        two_factor_enabled: factors.any(),
        required_by_organization: crate::org::any_org_requires_mfa(&state, auth.user_id).await?,
        password,
        totp: TotpStatus {
            enabled: totp.enabled,
            pending: totp.pending,
            backup_codes_left: totp.backup_codes_left,
        },
        passkeys: PasskeysStatus {
            count: factors.passkeys,
            availability: if state.webauthn.is_some() {
                "available"
            } else {
                "not_configured"
            }
            .into(),
        },
        reauthenticated_until: reauth_until,
    }))
}

/// As minhas chaves de acesso (no máximo 20 por conta).
#[utoipa::path(
    get, path = "/api/users/me/passkeys", operation_id = "list_passkeys", tag = "security",
    security(("session" = [])),
    responses(
        (status = 200, body = PasskeyList),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<PasskeyList>, ApiError> {
    Ok(Json(service(&state).list(auth.user_id).await?))
}

/// Uma chave de acesso minha.
#[utoipa::path(
    get, path = "/api/users/me/passkeys/{passkey_id}", operation_id = "get_passkey", tag = "security",
    security(("session" = [])),
    params(("passkey_id" = Uuid, Path)),
    responses(
        (status = 200, body = PasskeyInfo),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, description = "Não existe ou é de outra pessoa (`passkeys.not_found`).", body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(passkey_id): Path<Uuid>,
) -> Result<Json<PasskeyInfo>, ApiError> {
    Ok(Json(service(&state).get(auth.user_id, passkey_id).await?))
}

/// Método personalizado: começa o registo de uma chave de acesso. Devolve as
/// opções para `navigator.credentials.create`. Exige reautenticação recente.
#[utoipa::path(
    post, path = "/api/users/me/passkeys/begin-registration", tag = "security",
    security(("session" = [])),
    responses(
        (status = 200, body = WebauthnOptions),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Sem reautenticação recente (`auth.reauthentication_required`).", body = crate::openapi::ErrorBody),
        (status = 409, description = "Já tem 20 chaves (`passkeys.limit_reached`).", body = crate::openapi::ErrorBody),
        (status = 503, description = "`passkeys.not_configured`.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn begin_registration(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<WebauthnOptions>, ApiError> {
    let service = service(&state);
    service.ready().await?;
    crate::sessions::require_recent(&auth)?;
    Ok(Json(service.begin_registration(auth.user_id).await?))
}

/// Conclui o registo com a resposta do autenticador. A cerimónia é consumida
/// (uma tentativa por cerimónia).
#[utoipa::path(
    post, path = "/api/users/me/passkeys", tag = "security",
    security(("session" = [])),
    request_body = FinishRegistrationReq,
    responses(
        (status = 201, body = PasskeyInfo, headers(("Location" = String))),
        (status = 400, description = "Nome inválido (`passkeys.invalid_name`).", body = crate::openapi::ErrorBody),
        (status = 401, description = "Resposta do autenticador recusada (`passkeys.registration_failed`).", body = crate::openapi::ErrorBody),
        (status = 403, description = "`auth.reauthentication_required`.", body = crate::openapi::ErrorBody),
        (status = 404, description = "Cerimónia inexistente, usada, vencida ou de outra pessoa (`passkeys.ceremony_not_found`).", body = crate::openapi::ErrorBody),
        (status = 409, description = "Esta credencial já está registada (`passkeys.already_registered`).", body = crate::openapi::ErrorBody),
        (status = 503, description = "`passkeys.not_configured`.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn finish_registration(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<FinishRegistrationReq>,
) -> Result<Response, ApiError> {
    let service = service(&state);
    service.ready().await?;
    crate::sessions::require_recent(&auth)?;
    let info = service.finish_registration(auth.user_id, req).await?;
    Ok((
        StatusCode::CREATED,
        [(
            header::LOCATION,
            format!("/api/users/me/passkeys/{}", info.id),
        )],
        Json(info),
    )
        .into_response())
}

/// Remove uma chave de acesso. Exige reautenticação recente, e recusa remover
/// o último factor quando a organização exige 2FA.
#[utoipa::path(
    delete, path = "/api/users/me/passkeys/{passkey_id}", operation_id = "delete_passkey", tag = "security",
    security(("session" = [])),
    params(("passkey_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Removida."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "`auth.reauthentication_required`.", body = crate::openapi::ErrorBody),
        (status = 404, description = "`passkeys.not_found`.", body = crate::openapi::ErrorBody),
        (status = 409, description = "É o último factor e a organização exige 2FA (`security.last_factor_required`).", body = crate::openapi::ErrorBody),
    )
)]
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(passkey_id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    crate::sessions::require_recent(&auth)?;
    service(&state).delete(auth.user_id, passkey_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
//  Login: a chave de acesso como segundo factor
// ---------------------------------------------------------------------------

fn challenge_user(state: &AppState, mfa_token: &str) -> Result<Uuid, ApiError> {
    crate::auth::verify_jwt(&state.config.jwt_secret, mfa_token, "mfa")
        .map(|c| c.sub)
        .map_err(|_| ApiError::Unauthorized)
}

/// Segunda metade do login com chave de acesso, passo 1: as opções para
/// `navigator.credentials.get`, restritas às chaves da conta do desafio.
#[utoipa::path(
    post, path = "/api/auth/login/mfa/passkey-options", tag = "auth",
    request_body = PasskeyChallengeReq,
    responses(
        (status = 200, body = WebauthnOptions),
        (status = 401, description = "Desafio de MFA inválido ou expirado.", body = crate::openapi::ErrorBody),
        (status = 422, description = "A conta não tem chaves de acesso (`passkeys.none_registered`).", body = crate::openapi::ErrorBody),
        (status = 429, body = crate::openapi::ErrorBody),
        (status = 503, description = "`passkeys.not_configured`.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn login_options(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PasskeyChallengeReq>,
) -> Result<Json<WebauthnOptions>, ApiError> {
    let service = service(&state);
    service.ready().await?;
    let user_id = challenge_user(&state, &req.mfa_token)?;
    Ok(Json(service.begin_authentication(user_id).await?))
}

/// Passo 2: verifica a asserção e abre a sessão. O refresh token vai no
/// cabeçalho `Set-Cookie: dlx_refresh=…; HttpOnly; SameSite=Strict; Path=/api/auth`.
#[utoipa::path(
    post, path = "/api/auth/login/mfa/passkey", operation_id = "login_with_passkey", tag = "auth",
    request_body = PasskeyLoginReq,
    responses(
        (status = 200, description = "Sessão aberta. Define o cookie `dlx_refresh`.", body = crate::auth::AuthOk),
        (status = 401, description = "Desafio inválido, ou asserção recusada (`passkeys.authentication_failed`).", body = crate::openapi::ErrorBody),
        (status = 404, description = "`passkeys.ceremony_not_found`.", body = crate::openapi::ErrorBody),
        (status = 429, description = "Demasiadas tentativas nesta conta.", body = crate::openapi::ErrorBody),
        (status = 503, description = "`passkeys.not_configured`.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<PasskeyLoginReq>,
) -> Result<Response, ApiError> {
    let ip = crate::rate_limit::client_ip(&headers, addr.ip(), state.config.trusted_proxy_hops);
    let service = service(&state);
    service.ready().await?;
    let user_id = challenge_user(&state, &req.mfa_token)?;
    // O mesmo travão por conta do código TOTP.
    if !state.login_limiter.check(&format!("mfa:{user_id}")) {
        return Err(ApiError::TooManyRequests);
    }
    service
        .authenticate(user_id, req.ceremony_id, req.credential)
        .await?;
    let user = crate::users::fetch_public(&state.db, user_id).await?;
    crate::audit::log(&state.db, None, user.id, "auth.login_passkey", &user.email).await;
    let session =
        crate::auth::SessionMeta::fresh(&headers, ip, crate::sessions::AuthMethod::Passkey);
    let pair = crate::auth::open_session(&state, user, session).await?;
    Ok(crate::auth::auth_ok_response(&state, pair))
}
