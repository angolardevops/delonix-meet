//! Contrato das chaves de acesso (WebAuthn) como segundo factor.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct PasskeyInfo {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PasskeyList {
    pub items: Vec<PasskeyInfo>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct WebauthnOptions {
    /// Id da cerimónia, a devolver no passo seguinte.
    pub ceremony_id: Uuid,
    /// `CredentialCreationOptions` / `CredentialRequestOptions` para
    /// `navigator.credentials.create/get` (campos binários em base64url).
    #[schema(value_type = Object)]
    pub options: serde_json::Value,
    pub expires_at: DateTime<Utc>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FinishRegistrationReq {
    pub ceremony_id: Uuid,
    /// Nome para a pessoa reconhecer a chave (1–60).
    pub name: String,
    /// O `PublicKeyCredential` devolvido por `navigator.credentials.create`.
    #[schema(value_type = Object)]
    pub credential: serde_json::Value,
}

/// `#[public]` aqui quer dizer «sem permissão de organização»: as chaves são da
/// própria pessoa. O `user_id` vem da sessão — ou, no login, do desafio de MFA
/// já verificado — e nunca do pedido. A reautenticação recente que o registo e
/// a remoção exigem é provada por quem chama.
#[facade(version = "v1")]
pub trait Passkeys {
    /// Esta instalação tem chaves de acesso? Senão, `passkeys.not_configured`.
    #[public]
    async fn ready(&self) -> Result<(), DomainError>;

    #[public]
    async fn list(&self, user_id: Uuid) -> Result<PasskeyList, DomainError>;

    #[public]
    async fn get(&self, user_id: Uuid, passkey_id: Uuid) -> Result<PasskeyInfo, DomainError>;

    #[public]
    async fn begin_registration(&self, user_id: Uuid) -> Result<WebauthnOptions, DomainError>;

    #[public]
    async fn finish_registration(
        &self,
        user_id: Uuid,
        cmd: FinishRegistrationReq,
    ) -> Result<PasskeyInfo, DomainError>;

    /// Recusa remover o último factor quando a organização exige 2FA.
    #[public]
    async fn delete(&self, user_id: Uuid, passkey_id: Uuid) -> Result<(), DomainError>;

    /// Login, passo 1: o desafio, restrito às chaves desta conta.
    #[public]
    async fn begin_authentication(&self, user_id: Uuid) -> Result<WebauthnOptions, DomainError>;

    /// Login, passo 2: `Ok` prova a posse da chave. Não abre sessão.
    #[public]
    async fn authenticate(
        &self,
        user_id: Uuid,
        ceremony_id: Uuid,
        credential: serde_json::Value,
    ) -> Result<(), DomainError>;
}
