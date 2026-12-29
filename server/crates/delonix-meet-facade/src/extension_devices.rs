//! Contrato dos aparelhos registados num ramal.

use crate::Caller;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// Um aparelho de um ramal. Nunca leva o token.
#[derive(Debug, Serialize, ToSchema)]
pub struct DeviceInfo {
    pub id: Uuid,
    #[schema(example = "android")]
    pub platform: String,
    #[schema(example = "fcm")]
    pub provider: String,
    pub app_version: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
}

/// A resposta a um aparelho NOVO. Com o fornecedor `delonix` e o serviço configurado, traz o que a app precisa
/// para se ligar ao delonix-push; **o segredo só aparece aqui, uma vez**.
#[derive(Serialize, ToSchema)]
pub struct DeviceCreated {
    #[serde(flatten)]
    pub device: DeviceInfo,
    pub delonix_push: Option<DelonixPushGrant>,
}

#[derive(Serialize, ToSchema)]
pub struct DelonixPushGrant {
    /// URL base do serviço delonix-push.
    pub url: String,
    pub device_id: Uuid,
    /// Credencial do aparelho para `GET {url}/v1/connect`. Não volta a ser mostrada.
    pub device_secret: String,
}

#[derive(Deserialize, ToSchema)]
pub struct PutDeviceReq {
    /// `android` ou `ios`.
    #[schema(example = "android")]
    pub platform: String,
    /// `fcm` (Android), `apns_voip` (iOS), `delonix` (o serviço delonix-push, ambos) ou `lab` (só laboratório).
    #[schema(example = "fcm")]
    pub provider: String,
    /// O token que o fornecedor deu à app. Guarda-se cifrado e não volta em nenhuma resposta. Com o fornecedor
    /// `delonix` e o serviço configurado, o servidor cunha o aparelho no delonix-push e **ignora** este valor.
    pub push_token: String,
    /// Versão da app, só para diagnóstico.
    #[serde(default)]
    pub app_version: String,
}

/// O que um registo fez. Sem `Debug`: um aparelho novo leva a credencial.
pub enum DeviceRegistered {
    Created(DeviceCreated),
    /// Já existia: o token foi renovado.
    Renewed(DeviceInfo),
}

/// A própria pessoa, nos aparelhos do seu ramal.
#[facade(version = "v1")]
pub trait MyExtensionDevices {
    #[requires("org.member")]
    async fn mine(&self, caller: &Caller) -> Result<Vec<DeviceInfo>, DomainError>;

    /// O `id` é da app: repetir renova. Um aparelho revogado não ressuscita.
    #[requires("org.member")]
    async fn register(
        &self,
        caller: &Caller,
        session: Option<Uuid>,
        id: Uuid,
        req: PutDeviceReq,
    ) -> Result<DeviceRegistered, DomainError>;

    #[requires("org.member")]
    async fn revoke_mine(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError>;
}

/// O administrador, nos aparelhos de qualquer ramal da organização.
#[facade(version = "v1")]
pub trait ExtensionDevices {
    #[requires("org.administer")]
    async fn list(&self, caller: &Caller, extension: Uuid) -> Result<Vec<DeviceInfo>, DomainError>;

    #[requires("org.administer")]
    async fn revoke(&self, caller: &Caller, extension: Uuid, id: Uuid) -> Result<(), DomainError>;
}
