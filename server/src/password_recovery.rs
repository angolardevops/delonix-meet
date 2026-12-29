//! Reposição de password pedida pela própria pessoa, por email (E3; migração
//! 0112).
//!
//! **Só para endereços PROVADOS** (`users.email_verified_at`, D7). A reposição
//! por email dá a conta a quem controla o endereço: um endereço afirmado e mal
//! escrito era uma porta para uma conta que já tem dados.
//!
//! **A resposta é a mesma para toda a gente, e sai logo.** Conta inexistente,
//! endereço por provar, conta do Odoo, pedido repetido no mesmo minuto, ou
//! email enfileirado: tudo `202` com o mesmo corpo. E o trabalho da conta corre
//! numa tarefa à parte, DEPOIS da resposta — a conta existente faz escritas e
//! enfileira um email, a inexistente não faz nada, e um `202` que demorasse mais
//! num caso do que no outro dizia quem tem conta só pelo relógio.
//!
//! **O token vive na mesma tabela da reposição por administrador** e é usado
//! pela mesma rota (`POST /api/password-resets/accept`). Pedir uma revoga a
//! pendente do outro canal: dois tokens válidos para a mesma conta eram duas
//! portas.

use std::sync::Arc;

use axum::{extract::State, http::StatusCode, Json};
use uuid::Uuid;

use delonix_meet_application::password_recovery::PasswordRecoveryService;
use delonix_meet_domain::identity::password_recovery::{PasswordAuthority, RepositoryError};
use delonix_meet_facade::password_recovery::{
    PasswordRecovery, PasswordRecoveryAccepted, PasswordRecoveryReq,
};
use delonix_meet_store::identity::password_recovery::PgPasswordRecovery;

use crate::seiva_ports::{AccountMail, AuditTrail};
use crate::{error::ApiError, AppState};

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(request),
    components(schemas(PasswordRecoveryReq, PasswordRecoveryAccepted))
)]
pub struct ApiDoc;

/// A regra vive em `account.rs` e não se copia.
struct OdooAuthority {
    state: Arc<AppState>,
}

#[async_trait::async_trait]
impl PasswordAuthority for OdooAuthority {
    async fn is_external(&self, user_id: Uuid) -> Result<bool, RepositoryError> {
        crate::account::is_odoo_managed(&self.state, user_id)
            .await
            .map_err(|e| RepositoryError::new(format!("{e:?}")))
    }
}

type Service = PasswordRecoveryService<PgPasswordRecovery, OdooAuthority, AccountMail, AuditTrail>;

fn service(state: &Arc<AppState>) -> Service {
    PasswordRecoveryService {
        repository: PgPasswordRecovery::new(state.db.clone()),
        authority: OdooAuthority {
            state: state.clone(),
        },
        mailer: AccountMail::new(state.clone(), crate::mail::Purpose::PasswordReset),
        audit: AuditTrail::new(state.db.clone()),
        public_url: state.config.public_url.clone(),
    }
}

/// Pede um email de reposição. **Pública**: quem a usa está fora da conta.
#[utoipa::path(
    post, path = "/api/password-resets/request", operation_id = "request_password_reset", tag = "directory",
    request_body = PasswordRecoveryReq,
    responses(
        (status = 202, body = PasswordRecoveryAccepted, description = "Sempre o mesmo, exista a conta ou não: se o endereço for de uma conta com o email provado, sai um link."),
        (status = 422, body = crate::openapi::ErrorBody, description = "`mail.disabled` ou `mail.public_url_missing` — estado do SERVIDOR, igual para qualquer endereço"),
        (status = 429, body = crate::openapi::ErrorBody, description = "limite por IP"),
    )
)]
pub async fn request(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PasswordRecoveryReq>,
) -> Result<(StatusCode, Json<PasswordRecoveryAccepted>), ApiError> {
    let service = service(&state);
    service.ready().await?;
    tokio::spawn(async move {
        if let Err(e) = service.issue(req.email).await {
            tracing::warn!(error = %e, "reposição por email: o pedido não foi tratado");
        }
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(PasswordRecoveryAccepted { status: "accepted" }),
    ))
}
