//! Contrato dos destinos de emissão de uma organização.

use crate::Caller;
use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct StreamDestination {
    pub id: Uuid,
    pub org_id: Uuid,
    /// `youtube` | `facebook` | `linkedin` | `rtmp` | `internal`.
    pub kind: String,
    pub label: String,
    pub url: String,
    /// Primeiros caracteres da chave, para a reconhecer.
    pub key_prefix: String,
    pub has_key: bool,
    /// `ready` | `expired` | `error`.
    pub state: String,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// O destino e a chave completa — só na criação e na rotação.
#[derive(Serialize, utoipa::ToSchema)]
pub struct StreamDestinationWithKey {
    #[serde(flatten)]
    pub destination: StreamDestination,
    /// A chave em claro, mostrada esta única vez. Ausente se o destino não tem chave.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_key: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct StreamDestinationPage {
    pub items: Vec<StreamDestination>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateStreamDestinationReq {
    pub kind: String,
    pub label: String,
    pub url: String,
    #[serde(default)]
    pub stream_key: Option<String>,
}

#[derive(Deserialize, Default, utoipa::ToSchema)]
pub struct UpdateStreamDestinationReq {
    pub label: Option<String>,
    pub url: Option<String>,
    pub state: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct RotateKeyReq {
    pub stream_key: String,
}

/// Um destino de outra organização e um que não existe dão a mesma resposta.
#[facade(version = "v1")]
pub trait StreamDestinations {
    #[requires("broadcast.manage_rtmp_keys")]
    async fn list(
        &self,
        caller: &Caller,
        page: PageRequest,
    ) -> Result<StreamDestinationPage, DomainError>;

    #[requires("broadcast.manage_rtmp_keys")]
    async fn one(&self, caller: &Caller, id: Uuid) -> Result<StreamDestination, DomainError>;

    /// A chave só volta a aparecer nesta resposta.
    #[requires("broadcast.manage_rtmp_keys")]
    async fn create(
        &self,
        caller: &Caller,
        request: CreateStreamDestinationReq,
    ) -> Result<StreamDestinationWithKey, DomainError>;

    /// Rótulo, endereço ou estado; nunca a chave.
    #[requires("broadcast.manage_rtmp_keys")]
    async fn change(
        &self,
        caller: &Caller,
        id: Uuid,
        change: UpdateStreamDestinationReq,
    ) -> Result<StreamDestination, DomainError>;

    #[requires("broadcast.manage_rtmp_keys")]
    async fn rotate_key(
        &self,
        caller: &Caller,
        id: Uuid,
        request: RotateKeyReq,
    ) -> Result<StreamDestinationWithKey, DomainError>;

    #[requires("broadcast.manage_rtmp_keys")]
    async fn delete(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError>;
}
