//! Contrato da configuração do SSO de uma organização.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SsoConfigPublic {
    pub org_id: Uuid,
    pub issuer_url: String,
    pub client_id: String,
    pub enforce_sso: bool,
    /// Há `client_secret` guardado? (o segredo nunca é devolvido).
    pub has_client_secret: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct SsoConfigReq {
    pub issuer_url: String,
    pub client_id: String,
    /// Vazio → mantém o segredo existente (no-op em update sem nova rotação).
    /// Guarda-se cifrado; não vazio sem `DATA_ENCRYPTION_KEYS` → `422`.
    #[serde(default)]
    pub client_secret: String,
    pub enforce_sso: bool,
}

/// O segredo entra e nunca sai: lê-se só se existe.
#[facade(version = "v1")]
pub trait SsoSettings {
    #[requires("org.administer")]
    async fn get(&self, caller: &Caller) -> Result<Option<SsoConfigPublic>, DomainError>;

    #[requires("org.administer")]
    async fn save(
        &self,
        caller: &Caller,
        cmd: SsoConfigReq,
    ) -> Result<Option<SsoConfigPublic>, DomainError>;

    #[requires("org.administer")]
    async fn delete(&self, caller: &Caller) -> Result<(), DomainError>;
}
