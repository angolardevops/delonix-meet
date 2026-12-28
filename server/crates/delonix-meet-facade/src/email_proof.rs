//! Contrato da prova do endereço de email.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, utoipa::ToSchema)]
pub struct EmailVerificationStatus {
    /// `verified` — o endereço está provado;
    /// `pending` — há um link enviado e ainda válido;
    /// `unverified` — nunca se provou, ou o último link já não vale;
    /// `sent` — (só no POST) saiu agora um email com o link.
    pub status: &'static str,
    pub email: String,
    /// Quando o link enviado deixa de valer (`pending` e `sent`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct AcceptEmailVerificationReq {
    pub token: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct AcceptedEmailVerification {
    pub email: String,
    pub verified_at: DateTime<Utc>,
}

/// O que aconteceu a um pedido de prova.
pub enum RequestOutcome {
    /// O endereço já estava provado: nada foi enviado.
    AlreadyVerified(EmailVerificationStatus),
    /// O email saiu para a fila.
    Sent(EmailVerificationStatus),
    /// Um pedido há pouco tempo.
    TooSoon { retry_after_secs: u64 },
}

/// A conta da sessão já não existe.
pub const ACCOUNT_NOT_FOUND: &str = "account.not_found";

/// `#[public]` aqui quer dizer «sem permissão de organização». `status` e
/// `request` são da própria pessoa: o `user_id` vem da sessão, nunca do pedido.
#[facade(version = "v1")]
pub trait EmailProof {
    #[public]
    async fn status(&self, user_id: Uuid) -> Result<EmailVerificationStatus, DomainError>;

    #[public]
    async fn request(&self, user_id: Uuid) -> Result<RequestOutcome, DomainError>;

    /// Sem sessão: o link pode abrir-se noutro aparelho.
    #[public]
    async fn accept(
        &self,
        cmd: AcceptEmailVerificationReq,
    ) -> Result<AcceptedEmailVerification, DomainError>;
}
