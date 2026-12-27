//! Contrato das chaves de API de uma organização (`dlx_…`).

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

/// Chave de API como a lista a mostra. Nunca leva a chave nem o hash.
#[derive(Serialize, utoipa::ToSchema)]
pub struct ApiKeyInfo {
    pub id: Uuid,
    pub name: String,
    pub prefix: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Actualizado no máximo uma vez por minuto por chave.
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Escopos concedidos (`org:read`, `rooms:read`, `rooms:write`, `bots:join`,
    /// `meetings:read`, `meetings:write`, `recordings:read`).
    pub scopes: Vec<String>,
    /// Ausente ⇒ não expira.
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateKeyReq {
    /// Rótulo (cortado a 60 caracteres).
    #[serde(default)]
    pub name: String,
    /// Escopos do catálogo (`org:read`, `rooms:read`, `rooms:write`,
    /// `bots:join`, `meetings:read`, `meetings:write`, `recordings:read`).
    /// **Omisso ⇒ o catálogo inteiro** (compatibilidade com os clientes que
    /// já criam chaves sem escopos); `[]` é recusado.
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    /// Expiração opcional: no futuro e a no máximo dois anos. Omissa ⇒ não
    /// expira.
    #[serde(default)]
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CreatedKey {
    pub id: Uuid,
    pub name: String,
    pub prefix: String,
    /// A chave completa — só devolvida AGORA, não fica guardada em claro.
    pub key: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Gestão das chaves. Uma permissão para tudo, `org.administer`: uma chave abre
/// a API em nome da organização inteira.
#[facade(version = "v1")]
pub trait ApiKeys {
    #[requires("org.administer")]
    async fn list(&self, caller: &Caller) -> Result<Vec<ApiKeyInfo>, DomainError>;

    #[requires("org.administer")]
    async fn create(&self, caller: &Caller, cmd: CreateKeyReq) -> Result<CreatedKey, DomainError>;

    #[requires("org.administer")]
    async fn revoke(&self, caller: &Caller, key_id: Uuid) -> Result<(), DomainError>;
}
