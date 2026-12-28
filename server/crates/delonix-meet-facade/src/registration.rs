//! Contrato do registo de conta.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Deserialize;

use crate::sign_in::SignedInAccount;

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

/// `#[public]`: quem se regista ainda não tem conta. Quem pode registar-se é a
/// política da instalação que o decide.
#[facade(version = "v1")]
pub trait Registration {
    #[public]
    async fn register(&self, cmd: RegisterReq) -> Result<SignedInAccount, DomainError>;
}
