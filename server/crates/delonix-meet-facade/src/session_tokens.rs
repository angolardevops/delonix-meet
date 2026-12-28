//! Contrato da emissão, renovação e saída de uma sessão.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use uuid::Uuid;

/// O par emitido. Sem `Debug`: são credenciais.
pub struct IssuedTokens {
    pub access_token: String,
    /// Só viaja no cookie HttpOnly, nunca num corpo.
    pub refresh_token: String,
}

/// O dispositivo do pedido.
#[derive(Clone, Debug, Default)]
pub struct Device {
    pub user_agent: Option<String>,
    pub ip: Option<String>,
}

/// A sessão que continua depois de gasto o refresh token dela.
#[derive(Clone, Copy, Debug)]
pub struct ContinuedSession {
    pub user_id: Uuid,
    pub session_id: Uuid,
    pub started_at: DateTime<Utc>,
}

/// `#[public]`: corre antes de haver sessão. Quem autentica é o próprio
/// refresh token.
#[facade(version = "v1")]
pub trait SessionTokens {
    /// Gasta o refresh token. Um token serve uma vez.
    #[public]
    async fn spend(&self, refresh_token: Option<String>) -> Result<ContinuedSession, DomainError>;

    /// O par seguinte de uma sessão que continua.
    #[public]
    async fn renew(
        &self,
        session: ContinuedSession,
        device: Device,
    ) -> Result<IssuedTokens, DomainError>;

    /// Sair termina a SESSÃO do token, e não só o token. Nunca falha.
    #[public]
    async fn sign_out(&self, refresh_token: Option<String>) -> Result<(), DomainError>;
}
