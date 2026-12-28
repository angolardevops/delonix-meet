//! Contrato da entrada por SSO (OIDC).

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;
use uuid::Uuid;

use crate::sign_in::SignedInAccount;

/// Resultado da verificação de SSO para um domínio de email.
#[derive(Serialize, utoipa::ToSchema)]
pub struct SsoCheck {
    pub sso_enabled: bool,
    /// Se true, o login por password está bloqueado para este domínio.
    pub enforce_sso: bool,
}

/// O pedido que abre o SSO. `next` inválido ignora-se.
#[derive(Clone, Debug, Default)]
pub struct StartSso {
    pub domain: Option<String>,
    pub next: Option<String>,
}

/// O que o browser traz de volta do IdP.
#[derive(Clone, Debug, Default)]
pub struct SsoReturn {
    pub code: Option<String>,
    pub state: Option<String>,
}

/// Uma identidade federada aceite.
pub struct SsoSignIn {
    pub account: SignedInAccount,
    pub org_id: Uuid,
    pub next: Option<String>,
    /// Com segundo factor LOCAL: o desafio a responder antes de haver sessão.
    pub mfa_token: Option<String>,
}

/// `#[public]`: é aqui que a pessoa prova quem é.
#[facade(version = "v1")]
pub trait Sso {
    #[public]
    async fn check(&self, domain: String) -> Result<SsoCheck, DomainError>;

    /// O endereço do IdP para onde mandar o browser.
    #[public]
    async fn start(&self, cmd: StartSso) -> Result<String, DomainError>;

    #[public]
    async fn finish(&self, cmd: SsoReturn) -> Result<SsoSignIn, DomainError>;
}
