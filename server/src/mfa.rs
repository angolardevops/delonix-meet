//! Camada `interface` do segundo factor por TOTP e dos códigos de recuperação.
//! O algoritmo e as regras vivem em `delonix_meet_domain::identity::mfa`.

use axum::{extract::State, Json};
use std::sync::Arc;
use uuid::Uuid;

use delonix_meet_application::mfa::MfaService;
use delonix_meet_domain::identity::factors::{FactorSource, Factors};
use delonix_meet_domain::identity::mfa::{AttemptGuard, MfaPolicy, MfaRepository, RepositoryError};
use delonix_meet_facade::mfa::{CodigoReq, CodigosRecuperacao, EstadoMfa, Inscricao, Mfa};
use delonix_meet_store::identity::mfa::PgMfa;

use crate::seiva_ports::AuditTrail;
use crate::{auth::AuthUser, error::ApiError, AppState};

struct Limiter<'a>(&'a AppState);

impl AttemptGuard for Limiter<'_> {
    fn is_blocked(&self, user_id: Uuid) -> bool {
        let blocked = self.0.mfa_limiter.is_blocked(&chave_do_travao(user_id));
        if blocked {
            tracing::warn!(%user_id, "MFA: falhas a mais na janela — a bloquear");
        }
        blocked
    }

    fn record_failure(&self, user_id: Uuid) -> bool {
        self.0.mfa_limiter.check(&chave_do_travao(user_id))
    }
}

/// A regra vive em `org.rs` e não se copia.
pub(crate) struct OrgPolicy<'a>(pub &'a AppState);

#[async_trait::async_trait]
impl MfaPolicy for OrgPolicy<'_> {
    async fn is_required(&self, user_id: Uuid) -> Result<bool, RepositoryError> {
        crate::org::any_org_requires_mfa(self.0, user_id)
            .await
            .map_err(|e| RepositoryError::new(format!("{e:?}")))
    }
}

fn service(state: &AppState) -> MfaService<PgMfa, Limiter<'_>, OrgPolicy<'_>, AuditTrail> {
    MfaService {
        repository: PgMfa::new(state.db.clone()),
        attempts: Limiter(state),
        policy: OrgPolicy(state),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Chave do travão de força bruta do MFA desta conta.
fn chave_do_travao(user_id: Uuid) -> String {
    format!("mfa-self:{user_id}")
}

/// Documentação OpenAPI das rotas deste módulo (`openapi.rs` junta-as).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(estado, inscrever, activar, desactivar, regenerar_codigos),
    components(schemas(EstadoMfa, Inscricao, CodigoReq, CodigosRecuperacao))
)]
pub struct ApiDoc;

/// Estado do MFA de quem está autenticado.
#[utoipa::path(
    get, path = "/api/users/me/mfa", tag = "mfa",
    security(("session" = [])),
    responses(
        (status = 200, body = EstadoMfa),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn estado(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<EstadoMfa>, ApiError> {
    Ok(Json(service(&state).status(auth.user_id).await?))
}

/// Começa a inscrição: gera um segredo novo e devolve-o UMA vez.
///
/// Repetir isto antes de confirmar substitui o segredo — é o que permite
/// recomeçar quando o QR foi lido para o autenticador errado. Depois de
/// confirmado, recusa: trocar o segredo de uma conta com MFA activo sem provar
/// posse do actual seria uma forma de o desligar sem o saber.
#[utoipa::path(
    post, path = "/api/users/me/mfa/enroll", tag = "mfa",
    security(("session" = [])),
    responses(
        (status = 200, description = "Segredo novo (mostrado uma vez) e URI `otpauth://` para o QR.", body = Inscricao),
        (status = 400, description = "O MFA já está activo nesta conta.", body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, description = "A conta já não existe.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn inscrever(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<Inscricao>, ApiError> {
    Ok(Json(service(&state).enroll(auth.user_id).await?))
}

/// Confirma a inscrição com um código do autenticador e devolve os códigos de
/// recuperação — a única vez em que são visíveis.
#[utoipa::path(
    post, path = "/api/users/me/mfa/activate", tag = "mfa",
    security(("session" = [])),
    request_body = CodigoReq,
    responses(
        (status = 200, description = "MFA activo; os códigos de recuperação só aparecem aqui.", body = CodigosRecuperacao),
        (status = 400, description = "Não há inscrição em curso, ou o MFA já está activo.", body = crate::openapi::ErrorBody),
        (status = 401, description = "Sessão inválida ou código TOTP errado.", body = crate::openapi::ErrorBody),
        (status = 429, description = "Cinco códigos errados em 5 minutos nesta conta (partilhado com a desactivação). Durante o bloqueio, também o código certo é recusado.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn activar(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<CodigoReq>,
) -> Result<Json<CodigosRecuperacao>, ApiError> {
    Ok(Json(service(&state).activate(auth.user_id, req).await?))
}

/// Desactiva o MFA. Exige um código VÁLIDO (TOTP ou de recuperação): sem isso,
/// um token de sessão roubado bastava para o desligar — e o segundo factor
/// existe precisamente para o caso de a sessão estar comprometida.
#[utoipa::path(
    post, path = "/api/users/me/mfa/disable", tag = "mfa",
    security(("session" = [])),
    request_body = CodigoReq,
    responses(
        (status = 204, description = "MFA desactivado."),
        (status = 401, description = "Sessão inválida, código errado/já usado, ou MFA não inscrito.", body = crate::openapi::ErrorBody),
        (status = 409, description = "É o último factor e uma organização da conta exige 2FA (`security.last_factor_required`).", body = crate::openapi::ErrorBody),
        (status = 429, description = "Cinco códigos errados em 5 minutos nesta conta (partilhado com a activação). Durante o bloqueio, também um código válido é recusado.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn desactivar(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<CodigoReq>,
) -> Result<axum::http::StatusCode, ApiError> {
    service(&state).disable(auth.user_id, req).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Método personalizado: gera um conjunto NOVO de códigos de recuperação (os
/// antigos deixam de valer) e mostra-os uma vez. Exige reautenticação recente
/// e o TOTP activo.
#[utoipa::path(
    post, path = "/api/users/me/mfa/backup-codes/regenerate", tag = "mfa",
    security(("session" = [])),
    responses(
        (status = 200, description = "Códigos novos (mostrados uma vez).", body = CodigosRecuperacao),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Sem reautenticação recente (`auth.reauthentication_required`).", body = crate::openapi::ErrorBody),
        (status = 409, description = "O TOTP não está activo (`mfa.not_enabled`).", body = crate::openapi::ErrorBody),
    )
)]
pub async fn regenerar_codigos(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<CodigosRecuperacao>, ApiError> {
    crate::sessions::require_recent(&auth)?;
    let codes = service(&state)
        .regenerate_backup_codes(auth.user_id)
        .await?;
    Ok(Json(codes))
}

/// O estado do TOTP, para o resumo «Segurança».
pub(crate) async fn status(state: &AppState, user_id: Uuid) -> Result<EstadoMfa, ApiError> {
    Ok(service(state).status(user_id).await?)
}

/// Está o TOTP activo nesta conta? (quem pede um CÓDIGO pergunta isto; o
/// login pergunta por [`factors`], que também conta as chaves de acesso.)
pub async fn activo(db: &sqlx::PgPool, user_id: Uuid) -> Result<bool, ApiError> {
    Ok(factors(db, user_id).await?.totp_enabled)
}

/// Os segundos factores desta conta: TOTP confirmado e chaves de acesso
/// (ADR-0011). Qualquer um deles faz o login pedir o desafio.
pub async fn factors(db: &sqlx::PgPool, user_id: Uuid) -> Result<Factors, ApiError> {
    PgMfa::new(db.clone())
        .factors(user_id)
        .await
        .map_err(ApiError::internal)
}

/// Consome um código — TOTP ou de recuperação. `true` se era válido; um código
/// válido não serve duas vezes. O travão de tentativas é de quem chama.
pub async fn consome_codigo(
    state: &AppState,
    user_id: Uuid,
    codigo: &str,
) -> Result<bool, ApiError> {
    Ok(service(state).consume_code(user_id, codigo).await?)
}
