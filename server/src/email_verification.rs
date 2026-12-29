//! Prova do endereço de email (D7, decidido a 2026-10-09; migração 0111).
//!
//! **PORQUE EXISTE.** O `users.email` é afirmado — por quem se regista, ou por um
//! administrador — e nunca confirmado. A reposição de password pela própria
//! pessoa (E3) dá a conta a quem controla o ENDEREÇO, e por isso só pode servir
//! endereços provados: um `joao@gmai.com` mal escrito tornava-se uma porta para
//! uma conta que já tem dados. Este módulo é essa prova, e nada mais.
//!
//! **Duas rotas.** A pessoa, com sessão, pede o email
//! (`POST /api/users/me/email-verification`); abre o link e a web entrega o
//! token SEM sessão (`POST /api/email-verifications/accept`) — o link pode ser
//! aberto noutro aparelho.
//!
//! **O token nunca sai na resposta da API.** Só vai no email: devolvê-lo a quem
//! pede provaria a sessão, não o endereço. E vai no FRAGMENTO do link
//! (`#/verificar-email?token=…`), que o browser não envia a servidor nenhum —
//! nem ao nosso, nem a um proxy pelo caminho, nem a um registo de acessos.
//!
//! **O link sai de `PUBLIC_URL`, nunca do `Host` do pedido** — ver
//! `Config::public_url`.

use std::sync::Arc;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use delonix_meet_application::email_proof::EmailProofService;
use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_facade::email_proof::{
    AcceptEmailVerificationReq, AcceptedEmailVerification, EmailProof, EmailVerificationStatus,
    RequestOutcome, ACCOUNT_NOT_FOUND,
};
use delonix_meet_store::identity::email_proof::PgEmailProof;

use crate::seiva_ports::{AccountMail, AuditTrail};
use crate::{auth::AuthUser, error::ApiError, AppState};

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(status, request, accept),
    components(schemas(
        EmailVerificationStatus,
        AcceptEmailVerificationReq,
        AcceptedEmailVerification
    ))
)]
pub struct ApiDoc;

fn service(state: &Arc<AppState>) -> EmailProofService<PgEmailProof, AccountMail, AuditTrail> {
    EmailProofService {
        repository: PgEmailProof::new(state.db.clone()),
        mailer: AccountMail::new(state.clone(), crate::mail::Purpose::EmailVerification),
        audit: AuditTrail::new(state.db.clone()),
        public_url: state.config.public_url.clone(),
    }
}

fn to_api(e: DomainError) -> ApiError {
    if e.kind == ErrorKind::NotFound && e.code == ACCOUNT_NOT_FOUND {
        ApiError::NotFound
    } else {
        ApiError::Domain(e)
    }
}

// Não vai no `UserPublic` de propósito: a resposta do login constrói-o à mão
// e o seu JSON é contrato da web (`login_response_serializa_como_antes`).
/// O estado da prova do endereço da própria conta.
#[utoipa::path(
    get, path = "/api/users/me/email-verification", operation_id = "get_email_verification", tag = "users",
    security(("session" = [])),
    responses(
        (status = 200, body = EmailVerificationStatus),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn status(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<EmailVerificationStatus>, ApiError> {
    let status = service(&state).status(auth.user_id).await.map_err(to_api)?;
    Ok(Json(status))
}

/// Pede o email de prova do endereço da própria conta.
#[utoipa::path(
    post, path = "/api/users/me/email-verification", operation_id = "request_email_verification", tag = "users",
    security(("session" = [])),
    responses(
        (status = 200, body = EmailVerificationStatus, description = "`verified`: o endereço já estava provado e nada foi enviado."),
        (status = 202, body = EmailVerificationStatus, description = "`sent`: o email saiu para a fila. O token só vai no email."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "`mail.disabled` (sem relay) ou `mail.public_url_missing` (sem `PUBLIC_URL`)"),
        (status = 429, body = crate::openapi::ErrorBody, description = "um pedido há menos de um minuto — `Retry-After` diz quanto falta"),
    )
)]
pub async fn request(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Response, ApiError> {
    match service(&state)
        .request(auth.user_id)
        .await
        .map_err(to_api)?
    {
        RequestOutcome::AlreadyVerified(s) => Ok((StatusCode::OK, Json(s)).into_response()),
        RequestOutcome::Sent(s) => Ok((StatusCode::ACCEPTED, Json(s)).into_response()),
        RequestOutcome::TooSoon { retry_after_secs } => {
            Err(ApiError::RateLimited { retry_after_secs })
        }
    }
}

/// Usa o token do email. **Pública**: o link pode abrir-se noutro aparelho.
#[utoipa::path(
    post, path = "/api/email-verifications/accept", tag = "users",
    request_body = AcceptEmailVerificationReq,
    responses(
        (status = 200, body = AcceptedEmailVerification),
        (status = 404, body = crate::openapi::ErrorBody, description = "`email_verification.not_found` — token errado, já usado ou revogado"),
        (status = 409, body = crate::openapi::ErrorBody, description = "`email_verification.email_changed` — a conta mudou de email depois do pedido"),
        (status = 422, body = crate::openapi::ErrorBody, description = "`email_verification.expired`"),
        (status = 429, body = crate::openapi::ErrorBody, description = "limite por IP"),
    )
)]
pub async fn accept(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AcceptEmailVerificationReq>,
) -> Result<Json<AcceptedEmailVerification>, ApiError> {
    Ok(Json(service(&state).accept(req).await.map_err(to_api)?))
}
