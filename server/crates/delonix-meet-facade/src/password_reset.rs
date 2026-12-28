//! Contrato da reposição da palavra-passe emitida por um administrador, e do uso
//! de qualquer reposição.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Serialize, utoipa::ToSchema)]
pub struct IssuedPasswordReset {
    pub id: Uuid,
    pub user_id: Uuid,
    pub expires_at: DateTime<Utc>,
    /// Aparece **uma só vez**, nesta resposta. A base guarda só o hash.
    pub token: String,
    /// `manual`: quem emite entrega o token. Quando o correio existir
    /// (D7), passa a poder ser `email`.
    pub delivery_channel: &'static str,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct AcceptPasswordResetReq {
    pub token: String,
    pub password: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct AcceptedPasswordReset {
    /// Sessões terminadas pela reposição. Todas: a pessoa entra de novo.
    pub sessions_revoked: u64,
}

#[facade(version = "v1")]
pub trait PasswordResets {
    /// `within` é o departamento a que quem emite está limitado.
    #[requires("admin.manage_accounts")]
    async fn issue(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        user_id: Uuid,
    ) -> Result<IssuedPasswordReset, DomainError>;

    /// `#[public]`: quem a usa está fora da conta, e o token é a credencial.
    #[public]
    async fn accept(
        &self,
        cmd: AcceptPasswordResetReq,
    ) -> Result<AcceptedPasswordReset, DomainError>;
}
