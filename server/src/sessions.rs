//! O ESTADO das sessões da própria conta e a reautenticação recente.
//!
//! A lista e o «terminar uma» já existiam em [`crate::account`]
//! (`GET /api/users/me/sessions`, `DELETE /api/users/me/sessions/{session_id}`,
//! lidas de `refresh_tokens.session_id`, migração 0065) e ficam lá. Este módulo
//! acrescenta o que faltava (ADR-0011):
//! - `POST /api/users/me/sessions/revoke-others`   método personalizado: termina todas menos a actual
//! - `POST /api/users/me/reauthentication`         prova a identidade de novo (password ou código)
//!
//! **Terminar é imediato.** Uma sessão terminada:
//! 1. revoga os refresh tokens dela (o próximo `/api/auth/refresh` dá `401`);
//! 2. deixa de abrir a API já — o access token leva o `sid` e o extractor
//!    [`crate::auth::AuthUser`] consulta o estado da sessão em cada pedido;
//! 3. fecha os WebSockets dessa sessão (`/rtc` e `/ws` da sala) neste nó, e
//!    publica no Redis para os outros nós fazerem o mesmo ([`KillRegistry`]).
//!
//! **Isolamento.** Tudo é filtrado pelo `user_id` da sessão: uma sessão de
//! outra pessoa dá a mesma resposta que uma inexistente (`404`), também para
//! um administrador da organização — terminar sessões de outros é uma acção de
//! administração (suspender a conta), não desta superfície.

use axum::{extract::State, Json};
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use delonix_meet_application::session::{ReauthenticationService, SessionService};
use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::identity::mfa::AttemptGuard;
use delonix_meet_domain::identity::session as rules;
use delonix_meet_facade::session::{
    CurrentSession, ReauthReq, Reauthenticated, Reauthentication, RevokedCount, SessionInfo,
    Sessions,
};
use delonix_meet_store::identity::session::PgSessions;
use std::sync::Arc;
use uuid::Uuid;

use crate::seiva_ports::AuditTrail;
use crate::{auth::AuthUser, error::ApiError, AppState};

pub use delonix_meet_domain::identity::session::AuthMethod;

pub(crate) struct Closer<'a>(&'a AppState);

#[async_trait::async_trait]
impl rules::ConnectionCloser for Closer<'_> {
    async fn close(&self, session_id: Uuid) {
        kill_everywhere(self.0, session_id).await;
    }
}

/// Cinco provas erradas em cinco minutos, partilhadas entre a reautenticação e
/// a mudança de password: quem adivinha não ganha tentativas por mudar de rota.
struct Limiter<'a>(&'a AppState);

impl AttemptGuard for Limiter<'_> {
    fn is_blocked(&self, user_id: Uuid) -> bool {
        self.0.mfa_limiter.is_blocked(&format!("reauth:{user_id}"))
    }

    fn record_failure(&self, user_id: Uuid) -> bool {
        self.0.mfa_limiter.check(&format!("reauth:{user_id}"))
    }
}

/// As provas do login e do MFA, sem as copiar.
pub(crate) struct Proofs<'a>(pub &'a Arc<AppState>);

pub(crate) fn to_domain(e: ApiError) -> DomainError {
    match e {
        ApiError::Domain(e) => e,
        ApiError::Unauthorized => DomainError::new(
            ErrorKind::Unauthenticated,
            "auth.unauthenticated",
            "unauthorized",
        ),
        ApiError::BadRequest(m) => DomainError::invalid("invalid_argument", m),
        ApiError::NotFound => DomainError::new(ErrorKind::NotFound, "not_found", "not found"),
        ApiError::Forbidden => {
            DomainError::forbidden("permission_denied").with_message("forbidden")
        }
        ApiError::Conflict(m) => DomainError::conflict("conflict", m),
        ApiError::Unprocessable(m) => DomainError::precondition("failed_precondition", m),
        other => DomainError::internal(format!("{other:?}")),
    }
}

#[async_trait::async_trait]
impl rules::IdentityProofs for Proofs<'_> {
    async fn check_password(
        &self,
        user_id: Uuid,
        password: &str,
    ) -> Result<rules::PasswordCheck, DomainError> {
        crate::auth::check_password_of(self.0, user_id, password)
            .await
            .map_err(to_domain)
    }

    async fn consume_code(&self, user_id: Uuid, code: &str) -> Result<bool, DomainError> {
        crate::mfa::consome_codigo(self.0, user_id, code)
            .await
            .map_err(to_domain)
    }
}

pub(crate) type Service<'a> = SessionService<PgSessions, Closer<'a>, AuditTrail>;

pub(crate) fn service(state: &AppState) -> Service<'_> {
    SessionService {
        repository: PgSessions::new(state.db.clone()),
        connections: Closer(state),
        audit: AuditTrail::new(state.db.clone()),
    }
}

type ReauthService<'a> = ReauthenticationService<PgSessions, Limiter<'a>, Proofs<'a>, AuditTrail>;

fn reauthentication(state: &Arc<AppState>) -> ReauthService<'_> {
    ReauthenticationService {
        repository: PgSessions::new(state.db.clone()),
        attempts: Limiter(state),
        proofs: Proofs(state),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Regista o estado da sessão `id` (o `refresh_tokens.session_id` da 0065).
///
/// Com `method` (um login), a sessão nasce. Sem ele (um refresh), já existe; se
/// não existir (token emitido antes da 0078), nasce `legacy`.
pub(crate) async fn upsert(
    state: &AppState,
    id: Uuid,
    user_id: Uuid,
    method: Option<AuthMethod>,
    user_agent: &str,
    ip: &str,
    started_at: DateTime<Utc>,
) -> Result<(), ApiError> {
    let session = rules::SessionRecord {
        id,
        user_id,
        method: method.unwrap_or(AuthMethod::Legacy),
        user_agent: user_agent.to_string(),
        ip: ip.to_string(),
        started_at,
    };
    Ok(service(state).record_session(session).await?)
}

/// A sessão `sid` de `user_id` está activa? Senão, `auth.session_revoked`.
pub(crate) async fn ensure_active(
    state: &AppState,
    user_id: Uuid,
    sid: Uuid,
) -> Result<rules::SessionState, ApiError> {
    Ok(service(state).ensure_active(user_id, sid).await?)
}

// ---------------------------------------------------------------------------
//  Fecho de WebSockets por sessão
// ---------------------------------------------------------------------------

/// Ligações de tempo real de cada sessão NESTE nó. Cada ligação regista o seu
/// `Notify` de encerramento; terminar a sessão acorda-os todos, e o laço da
/// ligação sai pelo mesmo caminho ordenado de sempre (limpeza do peer, aviso
/// de saída aos outros).
#[derive(Default)]
pub struct KillRegistry {
    conns: DashMap<Uuid, Vec<Arc<tokio::sync::Notify>>>,
}

/// Remove o registo quando a ligação termina.
pub struct KillGuard<'a> {
    registry: &'a KillRegistry,
    sid: Uuid,
    notify: Arc<tokio::sync::Notify>,
}

impl Drop for KillGuard<'_> {
    fn drop(&mut self) {
        if let Some(mut v) = self.registry.conns.get_mut(&self.sid) {
            v.retain(|n| !Arc::ptr_eq(n, &self.notify));
        }
        self.registry
            .conns
            .remove_if(&self.sid, |_, v| v.is_empty());
    }
}

impl KillRegistry {
    pub fn register(&self, sid: Uuid, notify: Arc<tokio::sync::Notify>) -> KillGuard<'_> {
        self.conns.entry(sid).or_default().push(notify.clone());
        KillGuard {
            registry: self,
            sid,
            notify,
        }
    }

    /// Acorda as ligações locais da sessão. Devolve quantas eram.
    pub fn kill_local(&self, sid: Uuid) -> usize {
        match self.conns.get(&sid) {
            Some(v) => {
                for n in v.iter() {
                    n.notify_one();
                }
                v.len()
            }
            None => 0,
        }
    }

    pub fn local_count(&self, sid: Uuid) -> usize {
        self.conns.get(&sid).map(|v| v.len()).unwrap_or(0)
    }
}

/// Fecha as ligações da sessão aqui e nos outros nós.
pub(crate) async fn kill_everywhere(state: &AppState, sid: Uuid) {
    let n = state.session_kills.kill_local(sid);
    if n > 0 {
        tracing::info!(%sid, ligações = n, "sessão terminada: a fechar ligações locais");
    }
    if let Some(bus) = &state.redis_bus {
        bus.publish_session_revoked(sid).await;
    }
}

/// Termina uma sessão de `user_id`. `false` se não havia nada a terminar.
pub(crate) async fn revoke(
    state: &AppState,
    user_id: Uuid,
    sid: Uuid,
    reason: &str,
) -> Result<bool, ApiError> {
    Ok(service(state).end(user_id, sid, reason).await?)
}

/// Termina todas as sessões activas de `user_id` menos `keep` — a regra ÚNICA
/// de «terminar as outras». Com `keep = None` termina todas. Devolve quantas.
pub(crate) async fn revoke_all_except(
    state: &AppState,
    user_id: Uuid,
    keep: Option<Uuid>,
) -> Result<u64, ApiError> {
    Ok(service(state).end_all_except(user_id, keep).await?)
}

pub(crate) use delonix_meet_store::identity::session::sweep;

/// As sessões activas da conta (a rota vive em `account.rs`).
pub(crate) async fn list(
    state: &AppState,
    user_id: Uuid,
    current: CurrentSession,
) -> Result<Vec<SessionInfo>, ApiError> {
    Ok(service(state).list(user_id, current).await?)
}

/// Termina uma sessão a pedido da própria pessoa (a rota vive em `account.rs`).
pub(crate) async fn revoke_own(state: &AppState, user_id: Uuid, sid: Uuid) -> Result<(), ApiError> {
    Ok(Sessions::revoke(&service(state), user_id, sid).await?)
}

// ---------------------------------------------------------------------------
//  Endpoints
// ---------------------------------------------------------------------------

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(revoke_others, reauthenticate),
    components(schemas(RevokedCount, ReauthReq, Reauthenticated))
)]
pub struct ApiDoc;

/// Método personalizado: termina todas as minhas sessões excepto a deste
/// pedido.
#[utoipa::path(
    post, path = "/api/users/me/sessions/revoke-others", tag = "sessions",
    security(("session" = [])),
    responses(
        (status = 200, body = RevokedCount),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 422, description = "O access token é anterior às sessões e não diz qual é a actual (`sessions.current_unknown`): renove a sessão e repita.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn revoke_others(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<RevokedCount>, ApiError> {
    let revoked = service(&state)
        .revoke_others(auth.user_id, auth.session_id)
        .await?;
    Ok(Json(revoked))
}

/// Prova a identidade outra vez, para alterar factores (chaves de acesso,
/// códigos de recuperação). Vale `REAUTH_WINDOW_SECS` para ESTA sessão.
///
/// Aceita a password (numa conta gerida pelo Odoo, verificada no Odoo; com o
/// Odoo em baixo, o hash da última entrada, como no login) ou um código TOTP /
/// de recuperação. Uma conta só com SSO e sem MFA não tem como se
/// reautenticar aqui (`reauthentication.no_method`).
#[utoipa::path(
    post, path = "/api/users/me/reauthentication", tag = "sessions",
    security(("session" = [])),
    request_body = ReauthReq,
    responses(
        (status = 200, body = Reauthenticated),
        (status = 400, description = "Nem `password` nem `code` (`reauthentication.missing_proof`).", body = crate::openapi::ErrorBody),
        (status = 401, description = "Prova errada (`reauthentication.failed`) ou sessão terminada.", body = crate::openapi::ErrorBody),
        (status = 422, description = "Access token anterior às sessões (`sessions.current_unknown`), ou conta sem método (`reauthentication.no_method`).", body = crate::openapi::ErrorBody),
        (status = 429, description = "Cinco provas erradas em 5 minutos.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn reauthenticate(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<ReauthReq>,
) -> Result<Json<Reauthenticated>, ApiError> {
    let proven = reauthentication(&state)
        .reauthenticate(auth.user_id, auth.session_id, req)
        .await?;
    Ok(Json(proven))
}

/// Prova a identidade com a password ACTUAL, no próprio pedido — para a
/// mudança de password. Mesma regra do login, mesmo travão e mesmo registo da
/// reautenticação. Não abre a janela de reautenticação.
pub(crate) async fn prove_current_password(
    state: &Arc<AppState>,
    user_id: Uuid,
    password: &str,
) -> Result<(), ApiError> {
    Ok(reauthentication(state)
        .prove_password(user_id, password)
        .await?)
}

/// Exige reautenticação recente NESTA sessão (para alterar factores).
pub(crate) fn require_recent(auth: &AuthUser) -> Result<(), ApiError> {
    rules::require_recent_reauth(auth.reauthenticated_at, Utc::now()).map_err(ApiError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn kill_registry_wakes_only_that_session_and_cleans_up() {
        let reg = KillRegistry::default();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let na = Arc::new(tokio::sync::Notify::new());
        let na2 = Arc::new(tokio::sync::Notify::new());
        let nb = Arc::new(tokio::sync::Notify::new());
        {
            let _ga = reg.register(a, na.clone());
            let _ga2 = reg.register(a, na2.clone());
            let _gb = reg.register(b, nb.clone());
            assert_eq!(reg.kill_local(a), 2);
            // o permit fica guardado: quem esperar a seguir acorda já
            tokio::time::timeout(std::time::Duration::from_millis(50), na.notified())
                .await
                .expect("a ligação A acorda");
            tokio::time::timeout(std::time::Duration::from_millis(50), na2.notified())
                .await
                .expect("a segunda ligação de A acorda");
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), nb.notified())
                    .await
                    .is_err(),
                "a sessão B não é tocada"
            );
        }
        assert_eq!(reg.local_count(a), 0, "os guards limpam");
        assert_eq!(reg.kill_local(a), 0);
    }
}
