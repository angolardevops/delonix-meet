use axum::{
    extract::{ConnectInfo, FromRequestParts, State},
    http::{header, request::Parts, HeaderMap},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use uuid::Uuid;

use crate::{error::ApiError, AppState};

// ---------- JWT ----------

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: Uuid,
    pub typ: String, // "access" | "room"
    pub exp: i64,
    pub iat: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub topo: Option<String>,
    /// Room token: este utilizador é o dono da sala (anfitrião).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owner: bool,
    /// Room token: a sala tem sala de espera ativa.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait: bool,
    /// Room token: este utilizador pode admitir convidados (anfitrião ou
    /// co-anfitrião de admissões persistido em `room_admitters`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adm: bool,
    /// Room token: indica que este participante é um bot headless.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_bot: bool,
    /// Room token: como a pessoa chegou (`sso`|`password`|`guest`|`pstn`|`bot`),
    /// decidido no servidor ao emitir o token. `guest` diz só «entrou pelo
    /// link, sem pertença nem convite» — vale também para quem TEM conta; o
    /// convidado SEM conta é o `guest` abaixo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Room token: cargo (`org_members.title`) na organização do dono da sala.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Room token: sem entrada directa (nem dono, nem convite, nem
    /// co-anfitrião) — espera SEMPRE, com ou sem sala de espera ligada.
    /// Ausente num token antigo: vale o `wait`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lobby: Option<bool>,
    /// Room token: a sala de espera configurada na sala (BD).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wr: Option<bool>,
    /// Sessão de onde o token vem (`user_sessions.id`, o mesmo valor que
    /// `refresh_tokens.session_id`). Os access e room tokens emitidos desde a
    /// migração 0078 levam-no, e é o que permite terminar uma sessão de
    /// imediato. Ausente num token anterior (expira sozinho em minutos) e nos
    /// tokens de bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<Uuid>,
    /// Room token: convidado SEM conta (`guests.rs`). O `sub` é um
    /// identificador gerado para esta entrada, que não existe em `users` e não
    /// abre nenhuma rota `/api/*`. É um claim próprio, e não só
    /// `origin: "guest"`, porque o `join_room` já dá essa origem a quem TEM
    /// conta e entrou pelo link sem convite — e esse pode receber papéis.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guest: bool,
    /// Room token: emitido por bilhete para a sala embebida (`entry.rs`). É o
    /// único token de sala que abre rotas `/api`, e só as DAQUELA sala que
    /// levam `entry::RoomCaller`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub embed: bool,
}

/// Valor de `Claims::origin` de quem entrou pelo link (com ou sem conta).
pub const ORIGIN_GUEST: &str = "guest";

impl Claims {
    /// Este token é de um convidado sem conta?
    pub fn is_guest(&self) -> bool {
        self.guest
    }
}

/// Assina um conjunto de claims qualquer com o segredo do servidor.
///
/// Existe para que um token com OUTRA forma — o do agente MCP, que leva
/// público e escopos (ADR-0028 §4) — não precise de copiar o `encode`/`decode`
/// e o segredo para outro módulo. [`sign_jwt`] é a especialização para
/// [`Claims`].
pub(crate) fn sign_claims<T: Serialize>(secret: &str, claims: &T) -> Result<String, ApiError> {
    encode(
        &Header::default(),
        claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(ApiError::internal)
}

/// Verifica a assinatura e a expiração, e devolve as claims desenhadas por
/// quem chama. **Não verifica o `typ` nem o `aud`**: quem conhece a forma é
/// que os confere, e nenhum extractor deve aceitar um token sem o fazer.
pub(crate) fn verify_claims<T: serde::de::DeserializeOwned>(
    secret: &str,
    token: &str,
) -> Result<T, ApiError> {
    let mut validation = Validation::default();
    // O `aud` é conferido por quem chama (o nosso é um identificador de
    // recurso, RFC 8707); deixá-lo aqui a `None` com validação ligada recusava
    // todo o token que o traga.
    validation.validate_aud = false;
    decode::<T>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .map(|d| d.claims)
    .map_err(|_| ApiError::Unauthorized)
}

pub fn sign_jwt(secret: &str, claims: &Claims) -> Result<String, ApiError> {
    sign_claims(secret, claims)
}

pub fn verify_jwt(secret: &str, token: &str, expected_typ: &str) -> Result<Claims, ApiError> {
    let claims: Claims = verify_claims(secret, token)?;
    if claims.typ != expected_typ {
        return Err(ApiError::Unauthorized);
    }
    Ok(claims)
}

pub fn access_token(state: &AppState, user_id: Uuid, sid: Uuid) -> Result<String, ApiError> {
    let now = Utc::now().timestamp();
    sign_jwt(
        &state.config.jwt_secret,
        &Claims {
            sub: user_id,
            typ: "access".into(),
            iat: now,
            exp: now + state.config.access_ttl_secs,
            room: None,
            name: None,
            topo: None,
            owner: false,
            wait: false,
            adm: false,
            is_bot: false,
            origin: None,
            title: None,
            lobby: None,
            wr: None,
            sid: Some(sid),
            guest: false,
            embed: false,
        },
    )
}

// ---------- Passwords ----------

pub fn hash_password(password: &str) -> Result<String, ApiError> {
    delonix_meet_core::crypto::hash_password(password).map_err(ApiError::internal)
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    delonix_meet_core::crypto::verify_password(password, hash)
}

// ---------- Refresh tokens ----------

pub fn new_refresh_token() -> (String, String) {
    let token = delonix_meet_core::crypto::random_hex(32);
    (token.clone(), hash_refresh_token(&token))
}

pub fn hash_refresh_token(token: &str) -> String {
    delonix_meet_core::crypto::sha256_hex(token)
}

// ---------- Extractor ----------

/// O token de `Authorization: Bearer <token>`, se o cabeçalho existir e tiver
/// esse esquema. Os extractores chamam isto em vez de lerem o cabeçalho à mão
/// (ADR-0004 §5, regra 2).
pub(crate) fn bearer_token(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
}

/// Authenticated user, extracted from `Authorization: Bearer <access token>`.
///
/// Um token com `sid` só passa se a sessão estiver activa: terminar uma sessão
/// (`DELETE /api/users/me/sessions/{id}`) corta-a já, não quando o JWT expirar.
pub struct AuthUser {
    pub user_id: Uuid,
    /// A sessão do pedido. `None` num access token anterior à migração 0078.
    pub session_id: Option<Uuid>,
    /// Última prova de identidade NESTA sessão (login ou reautenticação).
    pub reauthenticated_at: Option<chrono::DateTime<Utc>>,
}

impl FromRequestParts<Arc<AppState>> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let token = bearer_token(&parts.headers).ok_or(ApiError::Unauthorized)?;
        let claims = verify_jwt(&state.config.jwt_secret, token, "access")?;
        let reauthenticated_at = match claims.sid {
            Some(sid) => {
                crate::sessions::ensure_active(state, claims.sub, sid)
                    .await?
                    .reauthenticated_at
            }
            None => None,
        };
        Ok(AuthUser {
            user_id: claims.sub,
            session_id: claims.sid,
            reauthenticated_at,
        })
    }
}

// ---------- Handlers ----------

#[derive(Deserialize, utoipa::ToSchema)]
pub struct RegisterReq {
    /// Nome da organização. Obrigatório em tenancy `multi` (o registo cria
    /// uma organização); opcional na edição pessoal e ao juntar-se à org
    /// única da instalação.
    #[serde(default)]
    pub org_name: String,
    pub email: String,
    #[serde(default)]
    pub username: String,
    pub password: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct LoginReq {
    pub email: String,
    pub password: String,
}

#[derive(Serialize)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub user: crate::users::UserPublic,
}

/// Resposta de auth ao cliente: o access token vai no corpo (usado no header
/// Authorization); o refresh token NUNCA vai no corpo — vai num cookie
/// HttpOnly (inacessível a JS, imune a roubo por XSS).
#[derive(Serialize, utoipa::ToSchema)]
pub struct AuthOk {
    pub access_token: String,
    pub user: crate::users::UserPublic,
}

/// Desafio do segundo factor: a password foi aceite mas a conta tem MFA
/// activo, por isso ainda não há sessão. O `mfa_token` troca-se em
/// `/api/auth/login/mfa` (código) ou `/api/auth/login/mfa/passkey` (chave).
#[derive(Serialize, utoipa::ToSchema)]
pub struct MfaChallenge {
    /// Sempre `true`.
    pub mfa_required: bool,
    /// JWT `typ: "mfa"`, válido 5 minutos; não abre mais nenhum endpoint.
    pub mfa_token: String,
    /// Factores que a conta tem: `totp` e/ou `passkey`.
    pub methods: Vec<String>,
}

/// Resposta do login: sessão aberta OU desafio de MFA (sem discriminador — o
/// cliente distingue pela presença de `mfa_required`).
#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
pub enum LoginResponse {
    Session(AuthOk),
    MfaRequired(MfaChallenge),
}

const REFRESH_COOKIE: &str = "dlx_refresh";

fn refresh_cookie(token: &str, secure: bool, max_age: i64) -> String {
    let sec = if secure { "; Secure" } else { "" };
    // Path restrito a /api/auth: o cookie só é enviado para refresh/logout.
    format!("{REFRESH_COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/api/auth; Max-Age={max_age}{sec}")
}

/// Constrói a resposta de auth: define o cookie de refresh + devolve o access.
pub(crate) fn auth_ok_response(state: &AppState, pair: TokenPair) -> Response {
    auth_ok(state, pair)
}

fn auth_ok(state: &AppState, pair: TokenPair) -> Response {
    let cookie = refresh_cookie(
        &pair.refresh_token,
        state.config.cookie_secure,
        state.config.refresh_ttl_secs,
    );
    (
        [(header::SET_COOKIE, cookie)],
        // `untagged`: serializa exactamente como o `AuthOk` sozinho.
        Json(LoginResponse::Session(AuthOk {
            access_token: pair.access_token,
            user: pair.user,
        })),
    )
        .into_response()
}

/// Lê o refresh token do cookie HttpOnly (`dlx_refresh`).
fn read_refresh_cookie(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|p| {
        p.trim()
            .strip_prefix(&format!("{REFRESH_COOKIE}="))
            .filter(|v| !v.is_empty())
            .map(String::from)
    })
}

/// Identidade de uma sessão de conta, vista em "A minha conta" ➜ sessões
/// activas. O refresh token roda a cada renovação (linha nova, `token_hash`
/// diferente), mas `id`/`started_at` nascem uma vez no login e viajam para
/// cada linha seguinte — é o que deixa a sessão "o portátil de casa"
/// reconhecível ao longo do tempo, em vez de desaparecer a cada refresh.
pub(crate) struct SessionMeta {
    id: Uuid,
    started_at: DateTime<Utc>,
    user_agent: Option<String>,
    ip: Option<String>,
    /// Como a sessão foi aberta. `None` num refresh: a sessão já existe e o
    /// método dela não muda (uma sessão anterior à 0078 nasce `legacy`).
    method: Option<crate::sessions::AuthMethod>,
}

impl SessionMeta {
    /// Sessão nova (login/registo/SSO): id e início gerados agora.
    pub(crate) fn fresh(
        headers: &HeaderMap,
        ip: String,
        method: crate::sessions::AuthMethod,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            started_at: Utc::now(),
            user_agent: request_user_agent(headers),
            ip: Some(ip),
            method: Some(method),
        }
    }

    /// Continuação de uma sessão existente (refresh): mantém id/início,
    /// actualiza o agente/IP para reflectir o pedido actual.
    fn continued(id: Uuid, started_at: DateTime<Utc>, headers: &HeaderMap, ip: String) -> Self {
        Self {
            id,
            started_at,
            user_agent: request_user_agent(headers),
            ip: Some(ip),
            method: None,
        }
    }
}

fn request_user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.chars().take(300).collect())
}

/// Abre uma SESSÃO nova (login) e emite o primeiro par de tokens dela. É a
/// porta dos logins que vivem fora deste módulo (chave de acesso).
pub(crate) async fn open_session(
    state: &AppState,
    user: crate::users::UserPublic,
    session: SessionMeta,
) -> Result<TokenPair, ApiError> {
    issue_tokens(state, user, session).await
}

async fn issue_tokens(
    state: &AppState,
    user: crate::users::UserPublic,
    session: SessionMeta,
) -> Result<TokenPair, ApiError> {
    // O estado da sessão (`user_sessions`, 0078) nasce no login e é tocado em
    // cada refresh; o access token leva o id dela.
    crate::sessions::upsert(
        state,
        session.id,
        user.id,
        session.method,
        session.user_agent.as_deref().unwrap_or(""),
        session.ip.as_deref().unwrap_or(""),
        session.started_at,
    )
    .await?;
    let access = access_token(state, user.id, session.id)?;
    // Último acesso (ADR-0008 §7): escrito aqui, num só sítio, porque todas as
    // entradas com sucesso emitem tokens por esta função.
    let _ = sqlx::query("UPDATE users SET last_access_at = now() WHERE id = $1")
        .bind(user.id)
        .execute(&state.db)
        .await;
    let (refresh, refresh_hash) = new_refresh_token();
    let expires = Utc::now() + chrono::Duration::seconds(state.config.refresh_ttl_secs);
    sqlx::query(
        "INSERT INTO refresh_tokens
            (token_hash, user_id, expires_at, session_id, session_started_at, user_agent, ip_address)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(&refresh_hash)
    .bind(user.id)
    .bind(expires)
    .bind(session.id)
    .bind(session.started_at)
    .bind(&session.user_agent)
    .bind(&session.ip)
    .execute(&state.db)
    .await?;
    Ok(TokenPair {
        access_token: access,
        refresh_token: refresh,
        user,
    })
}

/// Documentação OpenAPI das rotas deste módulo (`openapi.rs` junta-as).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        register,
        login,
        mfa_login,
        refresh,
        logout,
        sso_check,
        sso_login,
        sso_callback
    ),
    components(schemas(
        RegisterReq,
        LoginReq,
        MfaReq,
        AuthOk,
        MfaChallenge,
        LoginResponse,
        SsoCheck
    ))
)]
pub struct ApiDoc;

/// Registo de conta. O QUE acontece decide-o a política da instalação
/// (`delonix_meet_domain::identity::registration`, ADR-0006 §2); aqui só se lê
/// o retrato da instalação e se executa o plano.
///
/// No perfil histórico (`saas` + `open` + `multi`) o registo cria uma
/// organização com o primeiro utilizador como admin, e o domínio do email passa
/// a ser o domínio da organização (único) — igual ao que sempre foi.
///
/// Abre sessão: O refresh token vai no cabeçalho `Set-Cookie: dlx_refresh=…; HttpOnly; SameSite=Strict; Path=/api/auth` — nunca no corpo.
#[utoipa::path(
    post, path = "/api/auth/register", tag = "auth",
    request_body = RegisterReq,
    responses(
        (status = 200, description = "Conta criada e sessão aberta. Define o cookie de refresh `dlx_refresh`.", body = AuthOk),
        (status = 400, description = "Email, password ou nome da organização inválidos (`registration.invalid_*`, `registration.corporate_email_required`).", body = crate::openapi::ErrorBody),
        (status = 403, description = "A política da instalação não admite este registo (`registration.closed`, `registration.invite_only`, `registration.domain_not_allowed`).", body = crate::openapi::ErrorBody),
        (status = 409, description = "Email/username já em uso, ou já existe organização para o domínio (`registration.domain_taken`).", body = crate::openapi::ErrorBody),
        (status = 429, description = "Limite de pedidos de autenticação por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn register(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<RegisterReq>,
) -> Result<Response, ApiError> {
    use delonix_meet_domain::identity::registration::{
        self, RegistrationPlan, RegistrationRequest,
    };
    use delonix_meet_domain::identity::validation;

    let ip = crate::rate_limit::client_ip(&headers, addr.ip(), state.config.trusted_proxy_hops);
    let email = validation::normalize_email(&req.email);
    // Sem username explícito → deriva da parte local do email.
    let username = if req.username.trim().len() >= 2 {
        req.username.trim().to_string()
    } else {
        email.split('@').next().unwrap_or("admin").to_string()
    };
    let request = RegistrationRequest {
        email: email.clone(),
        org_name: Some(req.org_name.clone()).filter(|n| !n.trim().is_empty()),
        username: username.clone(),
        password: req.password.clone(),
    };
    let policy = state.config.registration_policy();

    // 1.ª decisão sem trinco: recusa cedo, antes do argon2 (caro), o que já se
    // sabe que não entra.
    let snapshot = installation_snapshot(&state.db, &email).await?;
    registration::plan(&policy, &request, &snapshot)?;
    let password_hash = hash_password(&req.password)?;

    // 2.ª decisão, a que conta: dentro da transação e com trinco, para que duas
    // contas a nascer ao mesmo tempo numa instalação vazia não sejam ambas «a
    // primeira».
    let mut tx = state.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('delonix.registration'))")
        .execute(&mut *tx)
        .await?;
    let snapshot = installation_snapshot(&mut *tx, &email).await?;
    let plan = registration::plan(&policy, &request, &snapshot)?;

    let user: crate::users::UserPublic = sqlx::query_as(&format!(
        "INSERT INTO users (email, username, password_hash) VALUES ($1, $2, $3)
         RETURNING {}",
        crate::users::USER_PUBLIC_COLUMNS
    ))
    .bind(&email)
    .bind(&username)
    .bind(&password_hash)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            ApiError::Conflict("email ou nome de utilizador já em uso".into())
        }
        _ => e.into(),
    })?;

    let (org_id, action, target) = match plan {
        RegistrationPlan::CreateOrganization {
            name,
            email_domain,
            kind,
        } => {
            let base = crate::org::slugify(&name);
            // slug único: sufixo do domínio (histórico) ou aleatório (sem domínio).
            let slug = match &email_domain {
                Some(d) => format!("{base}-{}", d.replace('.', "-")),
                None => format!("{base}-{}", delonix_meet_core::crypto::random_hex(3)),
            };
            let (org_id,): (uuid::Uuid,) = sqlx::query_as(
                "INSERT INTO organizations (name, slug, created_by, email_domain, kind)
                 VALUES ($1, $2, $3, $4, $5) RETURNING id",
            )
            .bind(&name)
            .bind(&slug)
            .bind(user.id)
            .bind(email_domain.as_deref().unwrap_or(""))
            .bind(kind.as_str())
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(db) if db.is_unique_violation() => {
                    ApiError::Conflict("já existe uma organização para este domínio".into())
                }
                _ => e.into(),
            })?;

            crate::org::insert_member_tx(&mut tx, org_id, user.id, "admin", "Administrador")
                .await?;
            (org_id, "org.created", name)
        }
        RegistrationPlan::JoinOrganization { org_id, as_admin } => {
            let role = if as_admin { "admin" } else { "member" };
            crate::org::insert_member_tx(&mut tx, org_id, user.id, role, "").await?;
            (org_id, "member.registered", email.clone())
        }
    };
    tx.commit().await?;

    crate::audit::log(&state.db, Some(org_id), user.id, action, &target).await;
    // O auto-registo NÃO dá ramal (R278): ninguém da organização decidiu esta
    // entrada e o email não foi verificado — com o registo aberto numa
    // instalação de organização única, um desconhecido ficava com uma conta SIP.
    let session = SessionMeta::fresh(&headers, ip, crate::sessions::AuthMethod::Password);
    Ok(auth_ok(&state, issue_tokens(&state, user, session).await?))
}

/// O que a política de registo precisa de saber sobre a instalação.
async fn installation_snapshot<'e, E>(
    db: E,
    email: &str,
) -> Result<delonix_meet_domain::identity::registration::InstallationSnapshot, ApiError>
where
    E: sqlx::PgExecutor<'e>,
{
    let domain = email.split('@').nth(1).unwrap_or("");
    // As contas técnicas (`…@delonix.internal`, ex.: a de provisionamento) não
    // fazem de uma instalação vazia uma instalação com utilizadores.
    let (has_users, domain_taken, single_org): (bool, bool, Option<uuid::Uuid>) = sqlx::query_as(
        "SELECT
            EXISTS (SELECT 1 FROM users WHERE email NOT LIKE '%@delonix.internal'),
            EXISTS (SELECT 1 FROM organizations WHERE email_domain = $1 AND email_domain <> ''),
            (SELECT id FROM organizations ORDER BY created_at, id LIMIT 1)",
    )
    .bind(domain)
    .fetch_one(db)
    .await?;
    Ok(
        delonix_meet_domain::identity::registration::InstallationSnapshot {
            has_users,
            domain_taken,
            single_org,
        },
    )
}

/// Login por email e password.
///
/// Sem MFA, abre sessão: O refresh token vai no cabeçalho `Set-Cookie: dlx_refresh=…; HttpOnly; SameSite=Strict; Path=/api/auth` — nunca no corpo. Com MFA activo devolve só o desafio
/// (`MfaChallenge`) e nenhum cookie; os tokens saem em `/api/auth/login/mfa`. Sem
/// conta local, tenta o primeiro login pelo Odoo da plataforma.
#[utoipa::path(
    post, path = "/api/auth/login", tag = "auth",
    request_body = LoginReq,
    responses(
        (status = 200, description = "Sessão aberta (`AuthOk` + cookie `dlx_refresh`) ou desafio de MFA (`MfaChallenge`, sem cookie).", body = LoginResponse),
        (status = 400, description = "A organização do domínio exige SSO exclusivo.", body = crate::openapi::ErrorBody),
        (status = 401, description = "Credenciais inválidas.", body = crate::openapi::ErrorBody),
        (status = 429, description = "Demasiadas tentativas (por IP ou por conta).", body = crate::openapi::ErrorBody),
    )
)]
pub async fn login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<LoginReq>,
) -> Result<Response, ApiError> {
    let ip = crate::rate_limit::client_ip(&headers, addr.ip(), state.config.trusted_proxy_hops);
    let email = req.email.trim().to_lowercase();

    // Anti-brute-force por conta (complementa o limite por IP): trava após
    // demasiadas tentativas na mesma conta, mesmo vindas de vários IPs. É a
    // PRIMEIRA coisa que responde (R132): nenhuma resposta específica da conta
    // ou do domínio sai antes dele, senão essas respostas ficam sem travão.
    if !state.login_limiter.check(&format!("acct:{email}")) {
        return Err(ApiError::TooManyRequests);
    }

    let row: Option<(Uuid, String, String, String, chrono::DateTime<Utc>)> = sqlx::query_as(
        "SELECT id, email, username, password_hash, created_at FROM users WHERE email = $1",
    )
    .bind(&email)
    .fetch_optional(&state.db)
    .await?;

    // Bloquear login por password se a organização exige SSO exclusivo.
    //
    // A3 (revisão de segurança, 2026-10-09): bloquear por DOMÍNIO sozinho
    // trancava o login por password de QUALQUER conta desse domínio,
    // mesmo quem nunca teve nada a ver com a organização que activou o
    // `enforce_sso` -- bastava uma org estranha reivindicar o domínio
    // (o registo não verifica o email) para bloquear plataforma inteira.
    // Uma conta que já existe só é bloqueada se for membro de PLENO
    // DIREITO da organização que o impõe. Quem ainda não tem conta
    // continua a ser empurrado para SSO -- é o que evita um empregado
    // novo criar uma conta de password à parte da empresa que já exige SSO.
    let domain = email.rsplit_once('@').map(|(_, d)| d).unwrap_or("");
    let sso_enforced = match &row {
        Some((id, ..)) => sso_enforced_for_account(&state, *id, domain).await?,
        None => is_sso_enforced(&state.db, &email).await,
    };
    if sso_enforced {
        return Err(ApiError::BadRequest(
            "Esta organização exige login via SSO — usa o botão «Entrar com SSO»".into(),
        ));
    }

    // Verify against a dummy hash when the user doesn't exist so timing
    // doesn't leak account existence.
    const DUMMY: &str = "$argon2id$v=19$m=19456,t=2,p=1$YWFhYWFhYWFhYWFhYWFhYQ$m6vRnxkbG10eB0QdjqfLd8Y6M3holKAAvfeFXTiXBdU";

    let Some((id, user_email, username, password_hash, created_at)) = row else {
        // Sem conta local: antes de recusar, tenta o Odoo da plataforma. É o
        // que faz o PRIMEIRO login criar a organização e trazer os colegas —
        // sem isto, alguém teria de provisionar antes de alguém poder entrar.
        // Devolve `None` quando o login por Odoo está desligado ou as
        // credenciais não servem, e aí o 401 mantém-se.
        if let Some(user) = crate::odoo_sso::try_first_login(&state, &email, &req.password).await {
            crate::audit::log(&state.db, None, user.id, "auth.login_odoo", &user.email).await;
            let session = SessionMeta::fresh(&headers, ip, crate::sessions::AuthMethod::Odoo);
            return Ok(auth_ok(&state, issue_tokens(&state, user, session).await?));
        }
        let _ = verify_password(&req.password, DUMMY);
        return Err(ApiError::Unauthorized);
    };

    let authenticated = password_matches(&state, id, &email, &password_hash, &req.password).await;

    if authenticated {
        let user = crate::users::UserPublic {
            id,
            email: user_email,
            username,
            created_at,
            locale: "pt".into(),
        };
        // Segundo factor: com MFA activo, a password sozinha NÃO produz sessão.
        // Devolve-se um desafio de curta duração, e os tokens só saem no
        // `/api/auth/login/mfa`. É o ponto todo do segundo factor — se a password
        // bastasse para obter o access token, o resto era teatro.
        let factors = crate::mfa::factors(&state.db, user.id).await?;
        if factors.any() {
            crate::audit::log(&state.db, None, user.id, "auth.mfa_challenge", &user.email).await;
            let mut methods = Vec::new();
            if factors.totp_enabled {
                methods.push("totp".to_string());
            }
            if factors.passkeys > 0 {
                methods.push("passkey".to_string());
            }
            return Ok(Json(LoginResponse::MfaRequired(MfaChallenge {
                mfa_required: true,
                mfa_token: mfa_challenge_token(&state, user.id)?,
                methods,
            }))
            .into_response());
        }
        crate::audit::log(&state.db, None, user.id, "auth.login", &user.email).await;
        let session = SessionMeta::fresh(&headers, ip, crate::sessions::AuthMethod::Password);
        Ok(auth_ok(&state, issue_tokens(&state, user, session).await?))
    } else {
        Err(ApiError::Unauthorized)
    }
}

/// Resultado de verificar a password de uma conta.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PasswordCheck {
    Valid,
    Invalid,
    /// A password não confere e a conta entra por SSO: não tem password local
    /// que a pessoa conheça.
    NoLocalPassword,
}

/// A regra ÚNICA de «esta password é a desta conta», partilhada pelo login e
/// pela reautenticação (ADR-0004 §5 regra 8).
async fn password_matches(
    state: &Arc<AppState>,
    id: Uuid,
    email: &str,
    password_hash: &str,
    password: &str,
) -> bool {
    // Verify against a dummy hash so timing doesn't leak which branch ran.
    const DUMMY: &str = "$argon2id$v=19$m=19456,t=2,p=1$YWFhYWFhYWFhYWFhYWFhYQ$m6vRnxkbG10eB0QdjqfLd8Y6M3holKAAvfeFXTiXBdU";
    // Integração Odoo: se a org do utilizador tem integração activa, validar
    // contra o Odoo primeiro. Em modo offline (Odoo inacessível), usa o hash
    // Argon2 guardado na última autenticação online bem-sucedida.
    let odoo_cfg = crate::odoo::org_odoo_config(&state.db, email).await;
    if let Some((org_id, odoo_url, odoo_db)) = odoo_cfg {
        // Usa o mesmo cliente do primeiro login (odoo_sso): além do uid, dá a
        // SESSÃO, e é ela que permite reler o directório. Sem isso, os
        // colegas admitidos no Odoo depois do primeiro login nunca chegavam
        // aqui — a sincronização era um evento único, não um estado.
        match crate::odoo_sso::login(&state.outbound, &odoo_url, &odoo_db, email, password).await {
            Ok(Some(session)) => {
                // Online: guarda o hash para o modo offline seguinte.
                if let Ok(h) = hash_password(password) {
                    let _ = sqlx::query(
                        "UPDATE users SET password_hash = $1, odoo_uid = $2 WHERE id = $3",
                    )
                    .bind(&h)
                    .bind(session.uid)
                    .bind(id)
                    .execute(&state.db)
                    .await;
                }
                // Re-sincroniza o directório se estiver velho (>1h). Corre em
                // segundo plano: o login não paga a leitura.
                crate::odoo_sso::spawn_directory_sync(
                    state.clone(),
                    org_id,
                    odoo_url.clone(),
                    session,
                    false,
                );
                true
            }
            Ok(None) => {
                // Senha alterada/revogada no Odoo — rejeitar mesmo que o hash
                // local ainda coincida. O Odoo é a fonte de verdade.
                let _ = verify_password(password, DUMMY);
                false
            }
            Err(_) => {
                // Odoo inacessível: vale o hash Argon2 da última autenticação
                // online. É o que mantém as reuniões a funcionar quando é o
                // ERP que está em baixo.
                !password_hash.is_empty() && verify_password(password, password_hash)
            }
        }
    } else {
        verify_password(password, password_hash)
    }
}

/// A password `password` é a da conta `user_id`? Para a reautenticação.
pub(crate) async fn check_password_of(
    state: &Arc<AppState>,
    user_id: Uuid,
    password: &str,
) -> Result<PasswordCheck, ApiError> {
    let (email, password_hash, sso_provider): (String, String, String) =
        sqlx::query_as("SELECT email, password_hash, sso_provider FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?
            .ok_or(ApiError::Unauthorized)?;
    if password_matches(state, user_id, &email, &password_hash, password).await {
        Ok(PasswordCheck::Valid)
    } else if !sso_provider.is_empty() {
        Ok(PasswordCheck::NoLocalPassword)
    } else {
        Ok(PasswordCheck::Invalid)
    }
}

/// Token de DESAFIO do segundo factor.
///
/// JWT separado, `typ: "mfa"`, válido 5 minutos. Não serve para mais nada: o
/// `verify_jwt` do resto da API exige `typ: "access"`, por isso este token não
/// abre um único endpoint. Prova só que a password foi aceite.
fn mfa_challenge_token(state: &AppState, user_id: Uuid) -> Result<String, ApiError> {
    let now = Utc::now().timestamp();
    sign_jwt(
        &state.config.jwt_secret,
        &Claims {
            sub: user_id,
            typ: "mfa".into(),
            iat: now,
            exp: now + 5 * 60,
            room: None,
            name: None,
            topo: None,
            owner: false,
            wait: false,
            adm: false,
            is_bot: false,
            origin: None,
            title: None,
            lobby: None,
            wr: None,
            sid: None,
            guest: false,
            embed: false,
        },
    )
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct MfaReq {
    pub mfa_token: String,
    pub code: String,
}

/// Segunda metade do login: troca o desafio + código pelos tokens de sessão.
///
/// O código pode ser TOTP ou de recuperação. O refresh token vai no cabeçalho `Set-Cookie: dlx_refresh=…; HttpOnly; SameSite=Strict; Path=/api/auth` — nunca no corpo.
#[utoipa::path(
    post, path = "/api/auth/login/mfa", tag = "auth",
    request_body = MfaReq,
    responses(
        (status = 200, description = "Sessão aberta. Define o cookie de refresh `dlx_refresh`.", body = AuthOk),
        (status = 401, description = "Desafio inválido/expirado ou código errado/já usado.", body = crate::openapi::ErrorBody),
        (status = 404, description = "A conta do desafio já não existe.", body = crate::openapi::ErrorBody),
        (status = 429, description = "Demasiadas tentativas (por IP ou por conta).", body = crate::openapi::ErrorBody),
    )
)]
pub async fn mfa_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<MfaReq>,
) -> Result<Response, ApiError> {
    let ip = crate::rate_limit::client_ip(&headers, addr.ip(), state.config.trusted_proxy_hops);
    // O `verify_jwt` exige o `typ` esperado: um access token NÃO serve de
    // desafio, nem o desafio serve de access token. É a mesma chave a assinar
    // os dois, e sem esta verificação seriam intermutáveis.
    let claims = verify_jwt(&state.config.jwt_secret, &req.mfa_token, "mfa")
        .map_err(|_| ApiError::Unauthorized)?;
    let user_id = claims.sub;

    // Anti-força-bruta: seis dígitos são um milhão de hipóteses, e sem travão
    // uma rede rápida percorre-as em minutos. O limitador é POR CONTA, não por
    // IP — distribuir as tentativas por vários IPs não deve ajudar.
    if !state.login_limiter.check(&format!("mfa:{user_id}")) {
        return Err(ApiError::TooManyRequests);
    }
    if !crate::mfa::consome_codigo(&state, user_id, &req.code).await? {
        crate::audit::log(&state.db, None, user_id, "auth.mfa_failed", "").await;
        return Err(ApiError::Unauthorized);
    }
    let user = crate::users::fetch_public(&state.db, user_id).await?;
    crate::audit::log(&state.db, None, user.id, "auth.login_mfa", &user.email).await;
    let session = SessionMeta::fresh(&headers, ip, crate::sessions::AuthMethod::Mfa);
    Ok(auth_ok(&state, issue_tokens(&state, user, session).await?))
}

/// Roda a sessão: consome o refresh token do cookie `dlx_refresh` (revoga-o)
/// e emite um par novo.
///
/// Autentica-se pelo cookie HttpOnly, não por header. O refresh token vai no cabeçalho `Set-Cookie: dlx_refresh=…; HttpOnly; SameSite=Strict; Path=/api/auth` — nunca no corpo.
#[utoipa::path(
    post, path = "/api/auth/refresh", tag = "auth",
    responses(
        (status = 200, description = "Access token novo. Define o cookie `dlx_refresh` rodado.", body = AuthOk),
        (status = 401, description = "Cookie ausente, revogado ou expirado.", body = crate::openapi::ErrorBody),
        (status = 404, description = "A conta do token já não existe.", body = crate::openapi::ErrorBody),
        (status = 429, description = "Limite de pedidos de autenticação por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn refresh(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let ip = crate::rate_limit::client_ip(&headers, addr.ip(), state.config.trusted_proxy_hops);
    // O refresh token vem do cookie HttpOnly (não do corpo — imune a XSS).
    let token = read_refresh_cookie(&headers).ok_or(ApiError::Unauthorized)?;
    let hash = hash_refresh_token(&token);
    // A sessão do token tem de estar activa: terminar uma sessão revoga os
    // tokens dela, e esta junção é a segunda barreira.
    let row: Option<(Uuid, Uuid, DateTime<Utc>)> = sqlx::query_as(
        "SELECT t.user_id, t.session_id, t.session_started_at FROM refresh_tokens t
           LEFT JOIN user_sessions s ON s.id = t.session_id
         WHERE t.token_hash = $1 AND NOT t.revoked AND t.expires_at > now()
           AND s.revoked_at IS NULL",
    )
    .bind(&hash)
    .fetch_optional(&state.db)
    .await?;
    let (user_id, session_id, session_started_at) = row.ok_or(ApiError::Unauthorized)?;

    // Rotate: revoke the used token, issue a fresh pair. Condicional: dois
    // refresh simultâneos com o mesmo token — só um roda.
    let rotated = sqlx::query(
        "UPDATE refresh_tokens SET revoked = TRUE WHERE token_hash = $1 AND NOT revoked",
    )
    .bind(&hash)
    .execute(&state.db)
    .await?
    .rows_affected();
    if rotated == 0 {
        return Err(ApiError::Unauthorized);
    }

    let user = crate::users::fetch_public(&state.db, user_id).await?;
    let session = SessionMeta::continued(session_id, session_started_at, &headers, ip);
    Ok(auth_ok(&state, issue_tokens(&state, user, session).await?))
}

/// Termina a sessão: revoga o refresh token (se presente) e limpa o cookie.
///
/// Responde sempre 200, com ou sem cookie; o `Set-Cookie` devolvido expira o
/// `dlx_refresh` (`Max-Age=0`).
#[utoipa::path(
    post, path = "/api/auth/logout", tag = "auth",
    responses(
        (status = 204, description = "Sessão terminada. Limpa o cookie `dlx_refresh` (e revoga-o, se vier)."),
        (status = 429, description = "Limite de pedidos de autenticação por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(token) = read_refresh_cookie(&headers) {
        let hash = hash_refresh_token(&token);
        // Sair termina a SESSÃO do token (e os WebSockets dela), não só o token.
        let owner: Option<(Uuid, Uuid)> = sqlx::query_as(
            "UPDATE refresh_tokens SET revoked = TRUE WHERE token_hash = $1
             RETURNING user_id, session_id",
        )
        .bind(&hash)
        .fetch_optional(&state.db)
        .await
        .unwrap_or(None);
        if let Some((user_id, sid)) = owner {
            let _ = crate::sessions::revoke(&state, user_id, sid, "logout").await;
        }
    }
    let clear = refresh_cookie("", state.config.cookie_secure, 0);
    Ok((
        axum::http::StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, clear)],
    )
        .into_response())
}

// ---------- SSO / OIDC ----------

/// Estado PKCE pendente entre o redirect e o callback. TTL de 10 minutos.
///
/// A2 (revisão de segurança, 2026-10-09): isto vivia num `DashMap` estático,
/// na memória de UM processo. A instalação de produção corre várias réplicas
/// sem afinidade de sessão -- um `authorize` numa réplica e o `callback` a
/// cair noutra (o normal, sem sticky sessions) respondia 401 sem motivo
/// nenhum visível para quem entra. Fica em Postgres, o ponto de encontro de
/// todas as réplicas -- mesmo papel do `webauthn_ceremonies` (migração 0079)
/// para o desafio WebAuthn.
struct PkceEntry {
    verifier: String,
    org_id: Uuid,
    nonce: String,
    /// Para onde voltar depois do SSO (lacuna 7 do Delonix 360): um caminho
    /// relativo já passado por [`sso_safe_next`]. Vive aqui, preso ao `state`
    /// do pedido, e nunca no browser: o callback não lê `next` nenhum.
    next: Option<String>,
}

/// Tecto do `next` do SSO. Um link de sala (`/#/r/<código>?voice`) cabe com
/// folga; o que passar disto não é um destino desta aplicação.
const SSO_NEXT_MAX_LEN: usize = 256;

/// O `next` do SSO, só se for um caminho RELATIVO desta aplicação; `None`
/// para tudo o resto, sem dizer porquê (um `next` inválido ignora-se, nunca
/// dá um erro que revele o que se verifica).
///
/// Lista de permissões, não de proibições: começa por `/` (e não por `//`
/// nem `/\`), e só leva `A-Za-z0-9 - _ . ~ / # ? = &`. Sem `:` não há
/// esquema (`javascript:`, `https:`); sem `\`, `%`, `@`, espaços nem
/// caracteres de controlo não há anfitrião escondido nem bytes que um
/// browser normalize. `//` em lado nenhum, no máximo um `#`, e nunca de
/// volta aos ecrãs do próprio fluxo (`#/sso-…`).
pub(crate) fn sso_safe_next(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > SSO_NEXT_MAX_LEN {
        return None;
    }
    if !raw.starts_with('/') || raw.starts_with("//") || raw.starts_with("/\\") {
        return None;
    }
    let allowed = |c: char| {
        c.is_ascii_alphanumeric()
            || matches!(c, '-' | '_' | '.' | '~' | '/' | '#' | '?' | '=' | '&')
    };
    if !raw.chars().all(allowed) || raw.contains("//") || raw.matches('#').count() > 1 {
        return None;
    }
    if let Some((_, fragment)) = raw.split_once('#') {
        if fragment.starts_with("/sso-") {
            return None;
        }
    }
    Some(raw.to_string())
}

/// O endereço do frontend no fim do SSO: `<origem>/#/<ecrã>?…`, com o `next`
/// guardado (se houver) codificado como parâmetro ANTES dos outros. Codificado,
/// nem `&` nem `=` do destino se confundem com os parâmetros do ecrã.
fn sso_frontend_redirect(origin: &str, screen: &str, next: Option<&str>, params: &str) -> String {
    match next {
        Some(next) => {
            let next: String = url::form_urlencoded::byte_serialize(next.as_bytes()).collect();
            format!("{origin}/#/{screen}?next={next}&{params}")
        }
        None => format!("{origin}/#/{screen}?{params}"),
    }
}

/// Grava o estado pendente (chamado por `sso_login` a seguir a emitir o
/// `state`). Único escritor: um `state` repetido é uma colisão de
/// `CsrfToken::new_random` (impraticável) e fica melhor a dar erro do que a
/// sobrescrever silenciosamente a entrada de outro login em curso.
async fn sso_pending_insert(
    db: &sqlx::PgPool,
    state: &str,
    entry: &PkceEntry,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO sso_pending_states (state, org_id, verifier, nonce, next)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(state)
    .bind(entry.org_id)
    .bind(&entry.verifier)
    .bind(&entry.nonce)
    .bind(&entry.next)
    .execute(db)
    .await?;
    Ok(())
}

/// Consome o estado pendente de uma só vez: o `DELETE ... RETURNING` é
/// atómico, por isso duas réplicas a receber o MESMO callback em paralelo
/// (replay do `code`+`state`) nunca conseguem as duas uma entrada válida --
/// só a primeira apaga a linha. `created_at` fora da janela de 10 minutos
/// conta como "não encontrado", o mesmo 401 de sempre.
async fn sso_pending_take(db: &sqlx::PgPool, state: &str) -> Result<Option<PkceEntry>, ApiError> {
    let row: Option<(Uuid, String, String, Option<String>)> = sqlx::query_as(
        "DELETE FROM sso_pending_states
          WHERE state = $1 AND created_at > now() - interval '10 minutes'
          RETURNING org_id, verifier, nonce, next",
    )
    .bind(state)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(org_id, verifier, nonce, next)| PkceEntry {
        verifier,
        org_id,
        nonce,
        next,
    }))
}

/// Resultado da verificação de SSO para um domínio de email.
#[derive(Serialize, utoipa::ToSchema)]
pub struct SsoCheck {
    pub sso_enabled: bool,
    /// Se true, o login por password está bloqueado para este domínio.
    pub enforce_sso: bool,
}

/// `GET /api/auth/sso/discovery?domain=example.com`
/// O frontend chama isto ao preencher o email para decidir se mostra o campo
/// de password ou redireciona para o IdP.
#[utoipa::path(
    get, path = "/api/auth/sso/discovery", tag = "auth",
    params(("domain" = Option<String>, Query, description = "Domínio de email (ex.: `example.com`). Vazio ou omisso ⇒ tudo `false`.")),
    responses(
        (status = 200, body = SsoCheck),
        (status = 429, description = "Limite de pedidos de autenticação por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn sso_check(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Json<SsoCheck>, ApiError> {
    let domain = params
        .get("domain")
        .map(|d| d.trim().to_lowercase())
        .unwrap_or_default();
    if domain.is_empty() {
        return Ok(Json(SsoCheck {
            sso_enabled: false,
            enforce_sso: false,
        }));
    }

    let row: Option<(bool,)> = sqlx::query_as(
        "SELECT s.enforce_sso FROM org_sso_configs s
         JOIN organizations o ON o.id = s.org_id
         WHERE o.email_domain = $1",
    )
    .bind(&domain)
    .fetch_optional(&state.db)
    .await?;

    match row {
        Some((enforce,)) => Ok(Json(SsoCheck {
            sso_enabled: true,
            enforce_sso: enforce,
        })),
        None => Ok(Json(SsoCheck {
            sso_enabled: false,
            enforce_sso: false,
        })),
    }
}

/// O endereço público CONFIGURADO: `PUBLIC_URL`, ou o primeiro `CORS_ORIGINS`
/// por compatibilidade com as instalações que só têm esse.
fn sso_configured_origin(state: &AppState) -> Option<String> {
    state
        .config
        .public_url
        .clone()
        .or_else(|| state.config.cors_origins.first().cloned())
        .map(|o| o.trim_end_matches('/').to_string())
}

/// O endereço público da web, de onde saem o `redirect_uri` do SSO e o
/// regresso ao frontend. Sem nenhum configurado, em produção RECUSA: até aqui
/// caía em silêncio para `localhost`, e um servidor mal configurado mandava o
/// browser de quem entra para a sua própria máquina. Só em modo inseguro
/// (laboratório, testes) o `localhost` de desenvolvimento continua a servir.
fn sso_public_origin(state: &AppState, dev_fallback: &str) -> Result<String, ApiError> {
    match sso_configured_origin(state) {
        Some(o) => Ok(o),
        None if state.config.allow_insecure => Ok(dev_fallback.to_string()),
        None => Err(delonix_meet_core::DomainError::precondition(
            "sso.public_url_missing",
            "o servidor não sabe o seu endereço público (PUBLIC_URL) e não completa o SSO",
        )
        .into()),
    }
}

/// O `redirect_uri` registado no IdP (servido pelo servidor).
const DEV_API_ORIGIN: &str = "http://localhost:8180";
/// O frontend de desenvolvimento (vite).
const DEV_WEB_ORIGIN: &str = "https://localhost:5173";

/// O fornecedor de identidade não respondeu como devia (descoberta, JWKS,
/// troca do código). É do LADO DELE, e diz-se: um 500 «internal error» punha a
/// procurar a avaria no servidor errado. O detalhe fica no log, não na resposta.
fn sso_provider_unavailable(stage: &str, e: impl std::fmt::Display) -> ApiError {
    tracing::warn!(stage, error = %e, "SSO: o fornecedor de identidade falhou");
    delonix_meet_core::DomainError::new(
        delonix_meet_core::ErrorKind::Unavailable,
        "sso.provider_unavailable",
        "o fornecedor de identidade da organização não respondeu — tente mais tarde ou fale com o administrador",
    )
    .into()
}

/// Erro da descoberta OIDC. Um emissor recusado pela guarda de saída é um erro
/// de CONFIGURAÇÃO da organização (400, com razão), não uma avaria do servidor.
fn oidc_discovery_error(
    e: openidconnect::DiscoveryError<crate::net_guard::OidcHttpError>,
) -> ApiError {
    match e {
        openidconnect::DiscoveryError::Request(crate::net_guard::OidcHttpError::Blocked(why)) => {
            ApiError::BadRequest(format!("emissor OIDC recusado pela guarda de saída: {why}"))
        }
        e => sso_provider_unavailable("descoberta", e),
    }
}

/// O `authorize` e o `callback` do SSO são NAVEGAÇÕES do browser, não pedidos
/// de API: um erro em JSON deixava a pessoa num ecrã de texto cru. Volta ao
/// login com o código, e a web diz a frase. Sem endereço público conhecido não
/// há para onde voltar, e o erro sai como sempre.
fn sso_error_to_login(state: &AppState, e: ApiError) -> Response {
    match sso_configured_origin(state) {
        Some(origin) => (
            [(
                header::LOCATION,
                format!("{origin}/#/login?sso_error={}", e.code()),
            )],
            axum::http::StatusCode::FOUND,
        )
            .into_response(),
        None => e.into_response(),
    }
}

/// `GET /api/auth/sso/authorize?domain=example.com`
/// Descobre o IdP OIDC da organização, gera state+PKCE e redireciona (302)
/// o browser do utilizador para o IdP (Google/Microsoft/Okta).
#[utoipa::path(
    get, path = "/api/auth/sso/authorize", tag = "auth",
    params(
        ("domain" = String, Query, description = "Domínio de email da organização."),
        ("next" = Option<String>, Query, description = "Para onde voltar depois do SSO: só um caminho relativo desta aplicação (ex.: `/#/r/<código>`), até 256 caracteres, começado por `/` e só com `A-Za-z0-9-_.~/#?=&`. Fica guardado no servidor com o `state` do pedido e volta no fim como `next` de `#/sso-complete` (ou de `#/sso-mfa`). Um `next` inválido ignora-se, sem erro."),
    ),
    responses(
        (status = 302, description = "Redirecção (`Location`) para o endpoint de autorização do IdP, com state + PKCE. É uma navegação do browser: um erro também redirecciona, para `#/login?sso_error=<código>` no endereço público (`sso.provider_unavailable` quando o IdP não responde, `invalid_argument` quando o emissor é recusado pela guarda de saída, `not_found` sem SSO para o domínio)."),
        (status = 422, description = "`sso.public_url_missing` — sem `PUBLIC_URL` nem `CORS_ORIGINS` não há para onde voltar (em produção; em modo inseguro serve o `localhost` de desenvolvimento). Sem endereço configurado, os erros saem em JSON e não redireccionam.", body = crate::openapi::ErrorBody),
        (status = 429, description = "Limite de pedidos de autenticação por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn sso_login(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    match sso_login_inner(state.clone(), params).await {
        Ok(r) => r,
        Err(e) => sso_error_to_login(&state, e),
    }
}

async fn sso_login_inner(
    state: Arc<AppState>,
    params: std::collections::HashMap<String, String>,
) -> Result<Response, ApiError> {
    // O endereço público PRIMEIRO: é configuração deste servidor, e sem ela
    // não vale a pena ir ao fornecedor (nem, no callback, gastar o `state`).
    let callback_url = format!(
        "{}/api/auth/sso/callback",
        sso_public_origin(&state, DEV_API_ORIGIN)?
    );
    let domain = params
        .get("domain")
        .map(|d| d.trim().to_lowercase())
        .ok_or_else(|| ApiError::BadRequest("domain is required".into()))?;
    // Inválido ⇒ ignorado, sem erro: quem chega por um link mal feito entra
    // na mesma e vai para o Início.
    let next = params.get("next").and_then(|n| sso_safe_next(n));

    let sso: Option<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT s.org_id, s.issuer_url, s.client_id, s.client_secret
         FROM org_sso_configs s
         JOIN organizations o ON o.id = s.org_id
         WHERE o.email_domain = $1",
    )
    .bind(&domain)
    .fetch_optional(&state.db)
    .await?;

    let (org_id, issuer_url, client_id, client_secret) = sso.ok_or(ApiError::NotFound)?;
    // Guardado cifrado (S5); o herdado em claro passa como está.
    let client_secret = crate::secrets_at_rest::open(
        &state.config,
        &client_secret,
        &crate::org::sso_client_secret_aad(org_id),
    )?;

    // OIDC Discovery (cached pelo crate; contacta <issuer>/.well-known/openid-configuration).
    use openidconnect::{
        core::CoreClient, AuthenticationFlow, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce,
        RedirectUrl, Scope,
    };

    let issuer = IssuerUrl::new(issuer_url.clone())
        .map_err(|e| ApiError::Internal(format!("issuer URL inválido: {e}")))?;

    // Sem redirects, com timeout e guarda anti-SSRF em cada pedido do fluxo
    // (descoberta, JWKS, troca do código) — ver `net_guard::OidcHttp`.
    let http_client = state.outbound.oidc();

    let provider_metadata =
        openidconnect::core::CoreProviderMetadata::discover_async(issuer, &http_client)
            .await
            .map_err(oidc_discovery_error)?;

    let client = CoreClient::from_provider_metadata(
        provider_metadata,
        ClientId::new(client_id),
        Some(ClientSecret::new(client_secret)),
    )
    .set_redirect_uri(
        RedirectUrl::new(callback_url)
            .map_err(|e| ApiError::Internal(format!("redirect URL inválido: {e}")))?,
    );

    let (pkce_challenge, pkce_verifier) = openidconnect::PkceCodeChallenge::new_random_sha256();
    let (auth_url, csrf_token, nonce) = client
        .authorize_url(
            AuthenticationFlow::<openidconnect::core::CoreResponseType>::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .add_scope(Scope::new("email".to_string()))
        .add_scope(Scope::new("profile".to_string()))
        .set_pkce_challenge(pkce_challenge)
        .url();

    // Guardar o verifier PKCE para validar no callback (Postgres: ver A2).
    sso_pending_insert(
        &state.db,
        csrf_token.secret(),
        &PkceEntry {
            verifier: pkce_verifier.secret().clone(),
            org_id,
            nonce: nonce.secret().clone(),
            next,
        },
    )
    .await?;

    tracing::info!(%domain, %org_id, "SSO login redirect → IdP");

    Ok((
        [(header::LOCATION, auth_url.to_string())],
        axum::http::StatusCode::FOUND,
    )
        .into_response())
}

/// `GET /api/auth/sso/callback?code=...&state=...`
/// Recebe o código de autorização do IdP, troca-o pelo id_token, e faz
/// Just-in-Time Provisioning se o utilizador não existir.
///
/// Abre sessão e redirecciona para o frontend com o access token no fragmento
/// (`/#/sso-complete?token=…`). O refresh token vai no cabeçalho `Set-Cookie: dlx_refresh=…; HttpOnly; SameSite=Strict; Path=/api/auth` — nunca no corpo.
#[utoipa::path(
    get, path = "/api/auth/sso/callback", tag = "auth",
    params(
        ("code" = String, Query, description = "Código de autorização do IdP."),
        ("state" = String, Query, description = "State anti-CSRF emitido por `/api/auth/sso/authorize` (uso único, 10 min)."),
    ),
    responses(
        (status = 302, description = "Redirecção para o frontend com o access token no fragmento (`#/sso-complete`). Define o cookie `dlx_refresh`. Com um segundo factor LOCAL activo (TOTP/chave de acesso), redirecciona antes para `#/sso-mfa` com um `mfa_token` -- sem cookie nem access token; os tokens só saem de `/api/auth/login/mfa` (A4). É uma navegação do browser: uma recusa ou falha também redirecciona, para `#/login?sso_error=<código>` -- `sso.domain_not_verified`, `sso.account_not_in_org`, `sso.identity_mismatch` (a conta já está ligada a outra identidade), `sso.link_unproven` (conta por ligar sem prova de que é desta identidade), `sso.identity_ambiguous` (a identidade está ligada a mais do que uma conta), `sso.email_domain_mismatch`, `sso.provider_unavailable` (o IdP não respondeu na troca do código), `sso.invalid_id_token` (o id_token não verifica), `auth.unauthenticated` (state desconhecido, usado ou expirado), `conflict` (o JIT colidiu)."),
        (status = 422, description = "`sso.public_url_missing` — sem `PUBLIC_URL` nem `CORS_ORIGINS` não há para onde voltar (em produção; em modo inseguro serve o `localhost` de desenvolvimento). Sem endereço configurado, os erros saem em JSON e não redireccionam.", body = crate::openapi::ErrorBody),
        (status = 429, description = "Limite de pedidos de autenticação por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn sso_callback(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    match sso_callback_inner(state.clone(), addr, headers, params).await {
        Ok(r) => r,
        Err(e) => sso_error_to_login(&state, e),
    }
}

async fn sso_callback_inner(
    state: Arc<AppState>,
    addr: SocketAddr,
    headers: HeaderMap,
    params: std::collections::HashMap<String, String>,
) -> Result<Response, ApiError> {
    // O endereço público PRIMEIRO: é configuração deste servidor, e sem ela
    // não vale a pena ir ao fornecedor (nem, no callback, gastar o `state`).
    let callback_url = format!(
        "{}/api/auth/sso/callback",
        sso_public_origin(&state, DEV_API_ORIGIN)?
    );
    let ip = crate::rate_limit::client_ip(&headers, addr.ip(), state.config.trusted_proxy_hops);
    let code = params
        .get("code")
        .ok_or_else(|| ApiError::BadRequest("code is required".into()))?;
    let csrf_state = params
        .get("state")
        .ok_or_else(|| ApiError::BadRequest("state is required".into()))?;

    // Recuperar e consumir o PKCE entry (uso único, atómico — ver A2).
    // A janela de 10 minutos já é parte da condição do DELETE: uma entrada
    // vencida não é devolvida, conta como "não encontrada".
    let entry = sso_pending_take(&state.db, csrf_state)
        .await?
        .ok_or(ApiError::Unauthorized)?;

    // Recarregar config do IdP da org.
    let sso: (String, String, String) = sqlx::query_as(
        "SELECT s.issuer_url, s.client_id, s.client_secret
         FROM org_sso_configs s WHERE s.org_id = $1",
    )
    .bind(entry.org_id)
    .fetch_one(&state.db)
    .await?;
    let (issuer_url, client_id, client_secret) = sso;
    let client_secret = crate::secrets_at_rest::open(
        &state.config,
        &client_secret,
        &crate::org::sso_client_secret_aad(entry.org_id),
    )?;

    use openidconnect::{
        core::CoreClient, AuthorizationCode, ClientId, ClientSecret, IssuerUrl, Nonce,
        PkceCodeVerifier, RedirectUrl, TokenResponse,
    };

    let issuer =
        IssuerUrl::new(issuer_url).map_err(|e| ApiError::Internal(format!("issuer URL: {e}")))?;

    // Sem redirects, com timeout e guarda anti-SSRF em cada pedido do fluxo
    // (descoberta, JWKS, troca do código) — ver `net_guard::OidcHttp`.
    let http_client = state.outbound.oidc();

    let provider_metadata =
        openidconnect::core::CoreProviderMetadata::discover_async(issuer, &http_client)
            .await
            .map_err(oidc_discovery_error)?;

    let client = CoreClient::from_provider_metadata(
        provider_metadata,
        ClientId::new(client_id),
        Some(ClientSecret::new(client_secret)),
    )
    .set_redirect_uri(
        RedirectUrl::new(callback_url)
            .map_err(|e| ApiError::Internal(format!("redirect URL: {e}")))?,
    );

    // Trocar o authorization code pelo token set.
    let token_response = client
        .exchange_code(AuthorizationCode::new(code.clone()))
        .map_err(|e| ApiError::Internal(format!("oidc config: {e}")))?
        .set_pkce_verifier(PkceCodeVerifier::new(entry.verifier))
        .request_async(&http_client)
        .await
        .map_err(|e| sso_provider_unavailable("troca do código", e))?;

    // Verificar o id_token (assinatura + nonce + issuer + audience).
    let id_token = token_response
        .id_token()
        .ok_or_else(|| ApiError::Internal("IdP não devolveu id_token".into()))?;

    let verifier = client.id_token_verifier();
    let claims = id_token
        .claims(&verifier, &Nonce::new(entry.nonce))
        .map_err(|e| {
            // Um id_token que não verifica (assinatura, nonce, emissor,
            // audiência) é uma afirmação RECUSADA, não uma avaria.
            tracing::warn!(error = %e, "SSO: id_token recusado");
            ApiError::from(delonix_meet_core::DomainError::forbidden(
                "sso.invalid_id_token",
            ))
        })?;

    // Extrair email e nome do id_token.
    let email = claims
        .email()
        .map(|e| e.to_string().to_lowercase())
        .ok_or_else(|| {
            ApiError::BadRequest("O IdP não devolveu o email — verifica os scopes".into())
        })?;
    let name = claims
        .name()
        .and_then(|n| n.get(None).map(|v| v.to_string()))
        .unwrap_or_else(|| email.split('@').next().unwrap_or("user").to_string());

    let sso_provider = claims.issuer().to_string();
    let sso_subject = claims.subject().to_string();

    // Just-in-Time Provisioning: procurar ou criar o utilizador — mas só dentro
    // da regra de pertença (R130). O IdP é escolhido pelo administrador da org
    // e pode afirmar o email que quiser: o email não é prova de pertença.
    //
    // A conta encontra-se PRIMEIRO pela identidade federada (iss, sub), e só
    // depois pelo email. Um IdP pode deixar o utilizador mudar o próprio email
    // (o Odoo deixa, nas preferências): procurar pelo email primeiro entregava
    // a conta de um colega a quem lhe copiasse o endereço, e partia a conta de
    // quem o mudasse legitimamente. O `sub` é o identificador estável.
    let by_subject: Vec<crate::users::UserPublic> = sqlx::query_as(&format!(
        "SELECT {} FROM users WHERE sso_provider = $1 AND sso_subject = $2 LIMIT 2",
        crate::users::USER_PUBLIC_COLUMNS
    ))
    .bind(&sso_provider)
    .bind(&sso_subject)
    .fetch_all(&state.db)
    .await?;
    if by_subject.len() > 1 {
        // Duas contas presas à mesma identidade (herança de quando se
        // procurava pelo email: quem mudou de email no IdP ganhava uma conta
        // nova com o mesmo sub). Escolher uma seria autoridade por sorteio
        // (invariante 9): recusa-se, e a trilha diz qual identidade.
        tracing::warn!(%email, org_id = %entry.org_id, %sso_provider, %sso_subject,
            "SSO recusado: identidade federada ligada a mais do que uma conta");
        crate::audit::log(
            &state.db,
            Some(entry.org_id),
            by_subject[0].id,
            "auth.sso_refused",
            &email,
        )
        .await;
        return Err(ApiError::Domain(
            delonix_meet_core::DomainError::forbidden(SSO_IDENTITY_AMBIGUOUS).with_message(
                "Esta identidade está ligada a mais do que uma conta — um administrador tem de as juntar.",
            ),
        ));
    }
    let existing: Option<crate::users::UserPublic> = match by_subject.into_iter().next() {
        Some(u) => Some(u),
        None => {
            sqlx::query_as(&format!(
                "SELECT {} FROM users WHERE email = $1",
                crate::users::USER_PUBLIC_COLUMNS
            ))
            .bind(&email)
            .fetch_optional(&state.db)
            .await?
        }
    };

    let account = match &existing {
        Some(u) => {
            // Pertença decide-se em org.rs (catraca, regra 1): `is_full_member`
            // já filtra `archived_at` E exclui `external_guest` -- um
            // convidado externo desta org não abre, com o IdP dela, uma
            // sessão completa da conta (que pode ser admin noutra org:
            // achado C1 da revisão de 2026-10-09).
            let active = crate::org::is_full_member(&state, entry.org_id, u.id).await?;
            Some(active)
        }
        None => None,
    };

    // Identidade federada já ligada (achado A1): depois do primeiro login
    // SSO, a conta fica presa ao (iss, sub) que a autenticou -- nunca ao
    // email sozinho, que qualquer IdP (inclusive um de outra org) pode
    // afirmar livremente. Sem isto, o IdP de uma segunda org "herdava" a
    // conta na primeira vez que o email coincidisse.
    if let Some(u) = &existing {
        let bound: Option<(String, String, Option<Uuid>, Option<i32>)> = sqlx::query_as(
            "SELECT sso_provider, sso_subject, odoo_org_id, odoo_uid FROM users WHERE id = $1",
        )
        .bind(u.id)
        .fetch_optional(&state.db)
        .await?;
        if let Some((bound_provider, bound_subject, odoo_org_id, odoo_uid)) = &bound {
            // Conta ainda por ligar (local, ou nunca entrou por SSO), achada
            // pelo email: ligá-la a este (iss, sub) é dá-la a quem o IdP diz
            // que tem aquele email. Um IdP que não verifica emails -- o Odoo
            // não verifica, e o utilizador muda o seu -- ligava a conta de um
            // colega a quem lhe copiasse o endereço, para sempre. Liga-se só
            // com uma de duas provas:
            // - o directório: a conta é gerida pelo Odoo DESTA org e é esse
            //   mesmo Odoo, como IdP, que afirma o `odoo_uid` dela;
            // - o IdP GARANTE o email (`email_verified: true`, OIDC Core
            //   §5.1), e a conta não é gerida pelo Odoo de OUTRA org
            //   (invariante 9: uma conta, uma autoridade).
            if bound_provider.is_empty() {
                let by_directory = sso_directory_proves_identity(
                    &state,
                    entry.org_id,
                    &sso_provider,
                    &sso_subject,
                    *odoo_org_id,
                    *odoo_uid,
                )
                .await?;
                let by_verified_email = claims.email_verified() == Some(true)
                    && odoo_org_id.is_none_or(|o| o == entry.org_id);
                if !by_directory && !by_verified_email {
                    tracing::warn!(
                        %email, org_id = %entry.org_id, %sso_provider,
                        "SSO recusado: a ligação de uma conta existente não está provada"
                    );
                    crate::audit::log(
                        &state.db,
                        Some(entry.org_id),
                        u.id,
                        "auth.sso_refused",
                        &email,
                    )
                    .await;
                    return Err(ApiError::Domain(
                        delonix_meet_core::DomainError::forbidden(SSO_LINK_UNPROVEN).with_message(
                            "Já existe uma conta com este email, e não foi possível provar \
                                 que é sua — entre com a palavra-passe.",
                        ),
                    ));
                }
            }
            if !bound_provider.is_empty()
                && (*bound_provider != sso_provider || *bound_subject != sso_subject)
            {
                tracing::warn!(
                    %email, org_id = %entry.org_id, %sso_provider,
                    "SSO recusado: identidade federada não corresponde à já ligada"
                );
                crate::audit::log(
                    &state.db,
                    Some(entry.org_id),
                    u.id,
                    "auth.sso_refused",
                    &email,
                )
                .await;
                return Err(ApiError::Domain(
                    delonix_meet_core::DomainError::forbidden(SSO_IDENTITY_MISMATCH).with_message(
                        "Esta conta já está ligada a outro fornecedor de identidade.",
                    ),
                ));
            }
        }
    }
    let org_domain: String =
        sqlx::query_scalar("SELECT email_domain FROM organizations WHERE id = $1")
            .bind(entry.org_id)
            .fetch_one(&state.db)
            .await?;
    let domain_verified = crate::org::email_domain_is_verified(&state, entry.org_id).await?;

    match sso_login_decision(&email, &org_domain, account, domain_verified) {
        SsoLoginDecision::LogIn | SsoLoginDecision::Provision => {}
        SsoLoginDecision::Refuse(code) => {
            tracing::warn!(%email, org_id = %entry.org_id, code, "SSO recusado: fora da regra de pertença");
            crate::audit::log(
                &state.db,
                Some(entry.org_id),
                existing.as_ref().map(|u| u.id).unwrap_or(Uuid::nil()),
                "auth.sso_refused",
                &email,
            )
            .await;
            let message = match code {
                SSO_ACCOUNT_NOT_IN_ORG => {
                    "Esta conta não é membro activo desta organização — o SSO dela não a abre."
                }
                SSO_DOMAIN_NOT_VERIFIED => {
                    "Esta organização ainda não provou a posse do domínio de email \
                     (Definições → Domínio) — um admin tem de publicar o registo DNS TXT \
                     antes de novas contas poderem entrar por SSO."
                }
                _ => "O email devolvido pelo IdP não é do domínio desta organização.",
            };
            return Err(ApiError::Domain(
                delonix_meet_core::DomainError::forbidden(code).with_message(message),
            ));
        }
    }

    let user = match existing {
        Some(u) => {
            // Atualizar os campos SSO se estiverem vazios (migração de conta local → SSO).
            if u.id != Uuid::nil() {
                let _ = sqlx::query(
                    "UPDATE users SET sso_provider = $1, sso_subject = $2
                     WHERE id = $3 AND sso_provider = ''",
                )
                .bind(&sso_provider)
                .bind(&sso_subject)
                .bind(u.id)
                .execute(&state.db)
                .await;
            }
            u
        }
        None => {
            // JIT: criar conta + adicionar como membro da org.
            let dummy_hash = hash_password(&Uuid::new_v4().to_string())?;
            let mut tx = state.db.begin().await?;
            let new_user: crate::users::UserPublic = sqlx::query_as(&format!(
                "INSERT INTO users (email, username, password_hash, sso_provider, sso_subject)
                 VALUES ($1, $2, $3, $4, $5)
                 RETURNING {}",
                crate::users::USER_PUBLIC_COLUMNS
            ))
            .bind(&email)
            .bind(&name)
            .bind(&dummy_hash)
            .bind(&sso_provider)
            .bind(&sso_subject)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(db) if db.is_unique_violation() => {
                    ApiError::Conflict("email ou username já em uso".into())
                }
                _ => e.into(),
            })?;

            // Adicionar como membro da org (role = member; admins são promovidos manualmente).
            sqlx::query(
                "INSERT INTO org_members (org_id, user_id, role, title)
                 VALUES ($1, $2, 'member', '')
                 ON CONFLICT DO NOTHING",
            )
            .bind(entry.org_id)
            .bind(new_user.id)
            .execute(&mut *tx)
            .await?;

            tx.commit().await?;
            tracing::info!(%email, org_id = %entry.org_id, "SSO JIT provisioned new user");
            crate::audit::log(
                &state.db,
                Some(entry.org_id),
                new_user.id,
                "auth.sso_provisioned",
                &email,
            )
            .await;
            crate::ramais::assign_on_join(&state, entry.org_id, new_user.id).await;
            new_user
        }
    };

    // A4 (revisão de segurança, 2026-10-09): o SSO emitia sessão directa,
    // mesmo para uma conta com um segundo factor LOCAL activo -- ao
    // contrário do login por password (acima, `factors.any()`), que nunca
    // dá sessão sem ele. O IdP ser "o" factor de quem o administra não é o
    // mesmo que ser o segundo factor DESTA conta: se alguém activou TOTP ou
    // uma chave de acesso aqui, é porque quer os dois, e o SSO não lho pode
    // retirar em silêncio -- sobretudo depois de C1/A1 (identidade federada
    // já ter sido o caminho de uma tomada de conta nesta mesma revisão).
    let factors = crate::mfa::factors(&state.db, user.id).await?;
    if factors.any() {
        crate::audit::log(
            &state.db,
            Some(entry.org_id),
            user.id,
            "auth.mfa_challenge",
            &email,
        )
        .await;
        let mfa_token = mfa_challenge_token(&state, user.id)?;
        let redirect_url = sso_frontend_redirect(
            &sso_public_origin(&state, DEV_WEB_ORIGIN)?,
            "sso-mfa",
            entry.next.as_deref(),
            &format!("mfa_token={mfa_token}"),
        );
        tracing::info!(%email, org_id = %entry.org_id, "SSO: desafio do segundo factor local");
        return Ok((
            [(header::LOCATION, redirect_url)],
            axum::http::StatusCode::FOUND,
        )
            .into_response());
    }

    // Emitir tokens nativos do Delonix e redirecionar para o frontend.
    let session = SessionMeta::fresh(&headers, ip, crate::sessions::AuthMethod::Sso);
    let pair = issue_tokens(&state, user, session).await?;
    let cookie = refresh_cookie(
        &pair.refresh_token,
        state.config.cookie_secure,
        state.config.refresh_ttl_secs,
    );

    // Redirecionar para o frontend com o access_token como fragment (nunca na query
    // string, para não aparecer em logs do servidor). O frontend lê o hash fragment.
    // O destino é o `next` guardado com o `state` deste pedido, e só esse.
    let redirect_url = sso_frontend_redirect(
        &sso_public_origin(&state, DEV_WEB_ORIGIN)?,
        "sso-complete",
        entry.next.as_deref(),
        &format!("token={}", pair.access_token),
    );

    tracing::info!(email = %pair.user.email, "SSO login success");
    // A entrada por SSO fica na trilha como o login por password
    // (`auth.login`): até aqui só a RECUSA ficava (`auth.sso_refused`).
    crate::audit::log(
        &state.db,
        Some(entry.org_id),
        pair.user.id,
        "auth.sso_login",
        &pair.user.email,
    )
    .await;

    Ok((
        [
            (header::LOCATION, redirect_url),
            (header::SET_COOKIE, cookie),
        ],
        axum::http::StatusCode::FOUND,
    )
        .into_response())
}

/// Código estável: a conta existe mas não é membro ACTIVO da org do IdP.
pub(crate) const SSO_ACCOUNT_NOT_IN_ORG: &str = "sso.account_not_in_org";
/// Código estável: conta nova de um domínio que não é o da org do IdP.
pub(crate) const SSO_EMAIL_DOMAIN_MISMATCH: &str = "sso.email_domain_mismatch";
/// Código estável: a conta já está ligada a um (issuer, subject) diferente
/// do que este IdP afirmou -- nunca se re-liga por email sozinho (achado A1).
pub(crate) const SSO_IDENTITY_MISMATCH: &str = "sso.identity_mismatch";
/// Código estável: a conta existe pelo email, ainda não está ligada a nenhuma
/// identidade federada, e nada prova que é desta identidade -- nem o
/// directório do Odoo que a gere, nem um email que o IdP garanta.
pub(crate) const SSO_LINK_UNPROVEN: &str = "sso.link_unproven";
/// Código estável: a mesma identidade federada (iss, sub) está ligada a mais
/// do que uma conta -- não se escolhe uma (invariante 9).
pub(crate) const SSO_IDENTITY_AMBIGUOUS: &str = "sso.identity_ambiguous";
/// Código estável: domínio ainda sem prova de posse (DNS TXT) -- JIT recusado
/// até lá (achado A3, raiz). `enforce_sso` tem a mesma guarda, noutro sítio
/// (`sso_enforced_for_account`), porque entra pelo login por password, não
/// pelo callback.
pub(crate) const SSO_DOMAIN_NOT_VERIFIED: &str = "sso.domain_not_verified";

/// O directório prova que esta conta (ainda por ligar) é desta identidade
/// federada? Só quando as três coisas batem: a conta é gerida pelo Odoo
/// desta org (`odoo_org_id`), o `sub` é o `odoo_uid` que a sincronização
/// gravou (o `nk_oidc_provider` afirma o id do `res.users`), e o IdP é esse
/// mesmo Odoo -- a origem do issuer é a do `odoo_url` da org, com a
/// integração ligada. Qualquer outra combinação é `false`: falha fechada.
async fn sso_directory_proves_identity(
    state: &AppState,
    org_id: Uuid,
    issuer: &str,
    subject: &str,
    account_odoo_org: Option<Uuid>,
    account_odoo_uid: Option<i32>,
) -> Result<bool, ApiError> {
    let Some(uid) = account_odoo_uid else {
        return Ok(false);
    };
    if account_odoo_org != Some(org_id) || subject != uid.to_string() {
        return Ok(false);
    }
    let odoo_url: Option<Option<String>> =
        sqlx::query_scalar("SELECT odoo_url FROM organizations WHERE id = $1 AND odoo_enabled")
            .bind(org_id)
            .fetch_optional(&state.db)
            .await?;
    Ok(odoo_url
        .flatten()
        .is_some_and(|odoo_url| same_origin(&odoo_url, issuer)))
}

/// Esquema, anfitrião (sem distinguir maiúsculas) e porta iguais.
fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => {
            a.scheme() == b.scheme()
                && a.host_str().map(str::to_ascii_lowercase)
                    == b.host_str().map(str::to_ascii_lowercase)
                && a.port_or_known_default() == b.port_or_known_default()
        }
        _ => false,
    }
}

/// O que o callback SSO pode fazer com o email que o IdP afirmou.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SsoLoginDecision {
    /// Conta existente e membro activo da org: abre sessão.
    LogIn,
    /// Sem conta, email do domínio da org: cria a conta como membro.
    Provision,
    /// Recusa, com o código estável.
    Refuse(&'static str),
}

/// Regra de pertença do SSO (R130, família R25/R122) — a mais restritiva.
///
/// O IdP de uma organização é configurado pelo administrador DELA, por isso o
/// email que devolve só vale dentro da organização:
/// - conta existente → só se for membro ACTIVO desta org (`account =
///   Some(true)`). Membro de outra org, arquivado, ou órfã: recusa. Nunca se
///   junta à org pelo SSO — isso seria o próprio ataque.
/// - conta nova → só se o domínio do email for o `email_domain` da org, e a
///   org tiver domínio (uma org sem domínio não cria contas por SSO).
///
/// `account`: `None` = não há conta com este email; `Some(activo)`.
/// `domain_verified`: a org já provou o domínio por DNS TXT (A3, raiz)?
/// Só importa no ramo `None` -- o JIT é o que cria confiança do nada; o
/// `LogIn` de uma conta já membro não precisa de prova nenhuma extra.
pub(crate) fn sso_login_decision(
    email: &str,
    org_domain: &str,
    account: Option<bool>,
    domain_verified: bool,
) -> SsoLoginDecision {
    match account {
        Some(true) => SsoLoginDecision::LogIn,
        Some(false) => SsoLoginDecision::Refuse(SSO_ACCOUNT_NOT_IN_ORG),
        None => {
            let org_domain = org_domain.trim().to_lowercase();
            let email_domain = match email.rsplit_once('@') {
                Some((local, domain)) if !local.is_empty() => domain.to_lowercase(),
                _ => String::new(),
            };
            if org_domain.is_empty() || email_domain != org_domain {
                SsoLoginDecision::Refuse(SSO_EMAIL_DOMAIN_MISMATCH)
            } else if !domain_verified {
                SsoLoginDecision::Refuse(SSO_DOMAIN_NOT_VERIFIED)
            } else {
                SsoLoginDecision::Provision
            }
        }
    }
}

/// `GET /api/auth/sso/enforce?domain=...`
/// O handler de login local consulta isto para bloquear password quando
/// a org exige SSO exclusivo. Só conta se o domínio já tiver prova de posse
/// por DNS TXT (A3, raiz) -- senão um domínio alheio reivindicado por uma
/// org estranha empurrava gente sem conta nenhuma para o SSO de outrem.
pub async fn is_sso_enforced(db: &sqlx::PgPool, email: &str) -> bool {
    let domain = email.split('@').nth(1).unwrap_or("");
    if domain.is_empty() {
        return false;
    }
    let row: Option<(bool,)> = sqlx::query_as(
        "SELECT s.enforce_sso FROM org_sso_configs s
         JOIN organizations o ON o.id = s.org_id
         WHERE o.email_domain = $1 AND s.enforce_sso = TRUE
           AND o.email_domain_verified_at IS NOT NULL",
    )
    .bind(domain)
    .fetch_optional(db)
    .await
    .unwrap_or(None);
    row.is_some()
}

/// `true` se a CONTA `user_id` deve ser bloqueada do login por password,
/// porque é membro de pleno direito (achado C1: nunca `external_guest`) de
/// uma organização que exige SSO para o domínio do seu próprio email.
///
/// Ao contrário de `is_sso_enforced` (usada só para quem ainda não tem
/// conta), esta NÃO basta o domínio bater certo com alguma organização --
/// é a organização inteira que pode ter sido reivindicada por um estranho
/// (achado A3). Uma conta só fica presa ao SSO da organização de que é
/// realmente membro.
async fn sso_enforced_for_account(
    state: &AppState,
    user_id: Uuid,
    domain: &str,
) -> Result<bool, ApiError> {
    if domain.is_empty() {
        return Ok(false);
    }
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT o.id FROM org_sso_configs s
         JOIN organizations o ON o.id = s.org_id
         WHERE o.email_domain = $1 AND s.enforce_sso = TRUE
           AND o.email_domain_verified_at IS NOT NULL",
    )
    .bind(domain)
    .fetch_optional(&state.db)
    .await?;
    let Some((org_id,)) = row else {
        return Ok(false);
    };
    crate::org::is_full_member(state, org_id, user_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lacuna 7 — o `next` do SSO só passa se for um caminho relativo desta
    /// aplicação; tudo o resto ignora-se.
    #[test]
    fn sso_safe_next_accepts_only_relative_app_paths() {
        for ok in [
            "/",
            "/#/r/abc-DEF_123",
            "/#/r/abc?voice",
            "/#/rooms",
            "/#/r/x?voice=1&a=b",
        ] {
            assert_eq!(sso_safe_next(ok).as_deref(), Some(ok), "{ok}");
        }
        let enorme = format!("/#/r/{}", "a".repeat(SSO_NEXT_MAX_LEN));
        for mau in [
            "",
            "//evil.com",
            "//evil.com/#/r/abc",
            "/\\evil.com",
            "/\\/evil.com",
            "https://evil.com",
            "http:/evil.com",
            "javascript:alert(1)",
            "/javascript:alert(1)",
            "#/r/abc",
            "r/abc",
            "/#//evil.com",
            "/#/r/abc//x",
            "/#/r/abc#x",
            "/#/r/a b",
            "/#/r/a\tb",
            "/#/r/a\nb",
            "/#/r/a\u{0}b",
            "/#/r/%2F%2Fevil.com",
            "/#/r/user@evil.com",
            "/#/r/çé",
            "/#/sso-complete?token=x",
            "/#/sso-mfa?mfa_token=x",
            enorme.as_str(),
        ] {
            assert_eq!(sso_safe_next(mau), None, "{mau:?}");
        }
        // No tecto exacto ainda passa: o limite é «até», não «abaixo de».
        let no_tecto = format!("/#/r/{}", "a".repeat(SSO_NEXT_MAX_LEN - 5));
        assert_eq!(no_tecto.len(), SSO_NEXT_MAX_LEN);
        assert!(sso_safe_next(&no_tecto).is_some());
    }

    #[test]
    fn sso_frontend_redirect_encodes_next_before_the_screen_params() {
        assert_eq!(
            sso_frontend_redirect("https://m.ao", "sso-complete", None, "token=t"),
            "https://m.ao/#/sso-complete?token=t"
        );
        assert_eq!(
            sso_frontend_redirect(
                "https://m.ao",
                "sso-complete",
                Some("/#/r/abc?voice=1&x=y"),
                "token=t"
            ),
            "https://m.ao/#/sso-complete?next=%2F%23%2Fr%2Fabc%3Fvoice%3D1%26x%3Dy&token=t"
        );
    }

    /// R130 — a regra de pertença do SSO, caso a caso.
    #[test]
    fn sso_login_decision_is_the_most_restrictive_rule() {
        use SsoLoginDecision::*;
        // Membro activo entra; qualquer outra conta existente é recusada,
        // mesmo com o email no domínio da org. `domain_verified` não entra
        // nestes ramos -- por isso passa-se `false` de propósito, para
        // provar que não muda o resultado.
        assert_eq!(
            sso_login_decision("ana@alfa.ao", "alfa.ao", Some(true), false),
            LogIn
        );
        assert_eq!(
            sso_login_decision("ana@alfa.ao", "alfa.ao", Some(false), false),
            Refuse(SSO_ACCOUNT_NOT_IN_ORG)
        );
        assert_eq!(
            sso_login_decision("admin@beta.ao", "alfa.ao", Some(false), false),
            Refuse(SSO_ACCOUNT_NOT_IN_ORG)
        );
        // Conta nova: só do domínio da org, só se a org tiver domínio, e só
        // com o domínio provado por DNS TXT (A3, raiz).
        assert_eq!(
            sso_login_decision("nova@alfa.ao", "alfa.ao", None, true),
            Provision
        );
        assert_eq!(
            sso_login_decision("nova@alfa.ao", "Alfa.AO ", None, true),
            Provision
        );
        assert_eq!(
            sso_login_decision("nova@alfa.ao", "alfa.ao", None, false),
            Refuse(SSO_DOMAIN_NOT_VERIFIED),
            "domínio certo mas não verificado"
        );
        for (email, dom) in [
            ("nova@beta.ao", "alfa.ao"),
            ("nova@sub.alfa.ao", "alfa.ao"),
            ("nova@alfa.ao", ""),
            ("@alfa.ao", "alfa.ao"),
            ("sem-arroba", "alfa.ao"),
            ("x@evil.ao@alfa.ao", "evil.ao"),
        ] {
            // O domínio errado vem SEMPRE antes da prova de posse: mesmo
            // "verificado" (true) não abre a porta a quem nem domínio tem.
            assert_eq!(
                sso_login_decision(email, dom, None, true),
                Refuse(SSO_EMAIL_DOMAIN_MISMATCH),
                "{email} em {dom:?}"
            );
        }
    }

    /// As respostas de login passaram de `json!` a tipos (OpenAPI): o JSON
    /// tem de continuar igual ao que o web já lê.
    #[test]
    fn login_response_serializa_como_antes() {
        let user = crate::users::UserPublic {
            id: Uuid::nil(),
            email: "a@b.c".into(),
            username: "a".into(),
            created_at: chrono::DateTime::from_timestamp(0, 0).unwrap(),
            locale: "pt".into(),
        };
        let sessao = serde_json::to_value(LoginResponse::Session(AuthOk {
            access_token: "t".into(),
            user,
        }))
        .unwrap();
        assert_eq!(
            sessao,
            serde_json::json!({
                "access_token": "t",
                "user": {"id": Uuid::nil(), "email": "a@b.c", "username": "a",
                         "created_at": "1970-01-01T00:00:00Z", "locale": "pt"},
            })
        );
        let desafio = serde_json::to_value(LoginResponse::MfaRequired(MfaChallenge {
            mfa_required: true,
            mfa_token: "m".into(),
            methods: vec!["totp".into()],
        }))
        .unwrap();
        // `methods` acrescenta (ADR-0011); os dois campos de sempre ficam iguais.
        assert_eq!(
            desafio,
            serde_json::json!({ "mfa_required": true, "mfa_token": "m", "methods": ["totp"] })
        );
    }

    #[test]
    fn password_hash_roundtrip() {
        let hash = hash_password("s3cret-password").unwrap();
        assert!(verify_password("s3cret-password", &hash));
        assert!(!verify_password("wrong", &hash));
    }

    #[test]
    fn jwt_roundtrip_and_type_check() {
        let secret = "test-secret";
        let now = Utc::now().timestamp();
        let user = Uuid::new_v4();
        let token = sign_jwt(
            secret,
            &Claims {
                sub: user,
                typ: "access".into(),
                iat: now,
                exp: now + 60,
                room: None,
                name: None,
                topo: None,
                owner: false,
                wait: false,
                adm: false,
                is_bot: false,
                origin: None,
                title: None,
                lobby: None,
                wr: None,
                sid: None,
                guest: false,
                embed: false,
            },
        )
        .unwrap();
        let claims = verify_jwt(secret, &token, "access").unwrap();
        assert_eq!(claims.sub, user);
        // Wrong expected type must fail (an access token is not a room token).
        assert!(verify_jwt(secret, &token, "room").is_err());
        // Tampered secret must fail.
        assert!(verify_jwt("other-secret", &token, "access").is_err());
    }

    #[test]
    fn expired_jwt_rejected() {
        let secret = "test-secret";
        let now = Utc::now().timestamp();
        let token = sign_jwt(
            secret,
            &Claims {
                sub: Uuid::new_v4(),
                typ: "access".into(),
                iat: now - 3600,
                exp: now - 120,
                room: None,
                name: None,
                topo: None,
                owner: false,
                wait: false,
                adm: false,
                is_bot: false,
                origin: None,
                title: None,
                lobby: None,
                wr: None,
                sid: None,
                guest: false,
                embed: false,
            },
        )
        .unwrap();
        assert!(verify_jwt(secret, &token, "access").is_err());
    }

    #[test]
    fn refresh_token_hash_is_stable_and_opaque() {
        let (token, hash) = new_refresh_token();
        assert_eq!(hash, hash_refresh_token(&token));
        assert_ne!(token, hash);
        assert_eq!(token.len(), 64);
    }
}
