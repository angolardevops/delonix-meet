//! Contrato das sessões da própria conta e da reautenticação.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SessionInfo {
    pub session_id: Uuid,
    pub user_agent: Option<String>,
    pub ip_address: Option<String>,
    pub started_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
    /// A sessão do pedido que fez este pedido — a UI não deixa revogar sem
    /// aviso o dispositivo que está a olhar para o ecrã.
    pub current: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RevokedCount {
    /// Quantas sessões foram terminadas.
    pub revoked: u64,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReauthReq {
    /// A password da conta (verificada no Odoo numa conta gerida).
    pub password: Option<String>,
    /// Ou um código TOTP / de recuperação, se o MFA estiver activo.
    pub code: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Reauthenticated {
    /// Até quando vale para alterar factores.
    pub valid_until: DateTime<Utc>,
}

/// O que o pedido diz sobre a sessão de onde veio.
#[derive(Clone, Debug, Default)]
pub struct CurrentSession {
    /// O `sid` do access token.
    pub session_id: Option<Uuid>,
    /// O hash do refresh token do cookie, quando o pedido o traz.
    pub token_hash: Option<String>,
}

/// `#[public]` aqui quer dizer «sem permissão de organização»: tudo se filtra
/// pelo `user_id` da sessão do pedido. A sessão de outra pessoa responde como
/// uma inexistente, também a um administrador.
#[facade(version = "v1")]
pub trait Sessions {
    #[public]
    async fn list(
        &self,
        user_id: Uuid,
        current: CurrentSession,
    ) -> Result<Vec<SessionInfo>, DomainError>;

    #[public]
    async fn revoke(&self, user_id: Uuid, session_id: Uuid) -> Result<(), DomainError>;

    /// Termina todas menos a do pedido.
    #[public]
    async fn revoke_others(
        &self,
        user_id: Uuid,
        current: Option<Uuid>,
    ) -> Result<RevokedCount, DomainError>;
}

/// Provar a identidade outra vez, para alterar factores.
#[facade(version = "v1")]
pub trait Reauthentication {
    /// Vale só para ESTA sessão.
    #[public]
    async fn reauthenticate(
        &self,
        user_id: Uuid,
        current: Option<Uuid>,
        cmd: ReauthReq,
    ) -> Result<Reauthenticated, DomainError>;
}
