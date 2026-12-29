//! Contrato das emissões de um canal de TV (RFC-0001).

use crate::Caller;
use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TvBroadcast {
    pub id: Uuid,
    pub org_id: Uuid,
    pub channel_id: Uuid,
    /// A intenção de quem produz: `live` | `stopped`.
    pub desired_state: String,
    /// O que o executor observou: `requested` | `starting` | `live` | `ending` | `ended` | `failed`.
    /// Só `live` quer dizer que o sinal está a sair.
    pub state: String,
    pub failure_reason: Option<String>,
    pub requested_by: Uuid,
    pub requested_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TvBroadcastPage {
    pub items: Vec<TvBroadcast>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// Pedir não é estar no ar: o estado observado é do executor.
#[facade(version = "v1")]
pub trait TvBroadcasts {
    #[requires("broadcast.go_live")]
    async fn request_live(
        &self,
        caller: &Caller,
        channel_id: Uuid,
    ) -> Result<TvBroadcast, DomainError>;

    /// Da mais recente para a mais antiga. Também para quem só põe no ar
    /// (`broadcast.go_live`), como `get`.
    #[requires("broadcast.manage_channels")]
    async fn list(
        &self,
        caller: &Caller,
        channel_id: Uuid,
        page: PageRequest,
    ) -> Result<TvBroadcastPage, DomainError>;

    #[requires("broadcast.manage_channels")]
    async fn get(
        &self,
        caller: &Caller,
        channel_id: Uuid,
        id: Uuid,
    ) -> Result<TvBroadcast, DomainError>;

    /// Parar uma emissão que já acabou devolve-a como está.
    #[requires("broadcast.go_live")]
    async fn request_stop(
        &self,
        caller: &Caller,
        channel_id: Uuid,
        id: Uuid,
    ) -> Result<TvBroadcast, DomainError>;
}
