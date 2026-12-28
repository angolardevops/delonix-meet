//! Contrato da entrada com email e palavra-passe.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
pub struct LoginReq {
    pub email: String,
    pub password: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct MfaReq {
    pub mfa_token: String,
    pub code: String,
}

/// Desafio do segundo factor: a password foi aceite mas a conta tem MFA
/// activo, por isso ainda não há sessão. O `mfa_token` troca-se em
/// `/api/auth/login/mfa` (código) ou `/api/auth/login/mfa/passkey` (chave).
#[derive(Serialize, utoipa::ToSchema)]
pub struct MfaChallenge {
    /// Sempre `true`.
    pub mfa_required: bool,
    /// JWT `typ: "mfa"`, válido 5 minutos; não abre mais nenhum endpoint.
    pub mfa_token: String,
    /// Factores que a conta tem: `totp` e/ou `passkey`.
    pub methods: Vec<String>,
}

/// Quem entrou.
#[derive(Clone, Debug)]
pub struct SignedInAccount {
    pub id: Uuid,
    pub email: String,
    pub username: String,
    pub created_at: DateTime<Utc>,
    pub locale: String,
}

/// O que resulta de uma palavra-passe aceite.
pub enum SignInOutcome {
    /// Identidade provada: pode abrir-se a sessão.
    Proven(SignedInAccount),
    /// Idem, por um Odoo que acabou de criar a conta.
    ProvenByOdoo(SignedInAccount),
    /// Falta o segundo factor. Ainda não há sessão.
    Challenge(MfaChallenge),
}

/// `#[public]`: é aqui que a pessoa prova quem é.
#[facade(version = "v1")]
pub trait SignIn {
    #[public]
    async fn with_password(&self, cmd: LoginReq) -> Result<SignInOutcome, DomainError>;

    /// Responde ao desafio com um código TOTP ou de recuperação.
    #[public]
    async fn with_code(&self, cmd: MfaReq) -> Result<SignedInAccount, DomainError>;
}
