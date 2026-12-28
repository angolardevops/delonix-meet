//! Contrato das organizações vistas pelo operador da plataforma: identidade e
//! tectos do plano.

use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
pub struct SeatLimitReq {
    /// `null` = sem tecto.
    pub max_seats: Option<i64>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ConcurrencyLimitReq {
    /// Participantes concorrentes que a organização pode ter em cada nó de
    /// media. `null` = o valor por omissão do nó (`ORG_MAX_PARTICIPANTS`).
    pub max_concurrent_participants: Option<i32>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ConcurrencyLimit {
    pub max_concurrent_participants: Option<i32>,
}

/// Uma organização vista pelo operador: identidade + os seis tectos de plano.
/// Sem uso agregado (lugares ocupados, bytes ocupados) — isso é só o
/// detalhe (`OperatorOrgDetail`).
#[derive(Serialize, utoipa::ToSchema)]
pub struct OperatorOrgSummary {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub domain: String,
    pub created_at: DateTime<Utc>,
    /// Membros activos (sem convites pendentes nem arquivados).
    pub member_count: i64,
    pub max_groups: Option<i32>,
    pub max_rooms: Option<i32>,
    pub max_meetings: Option<i32>,
    pub max_storage_bytes: Option<i64>,
    pub max_seats: Option<i64>,
    pub max_concurrent_participants: Option<i32>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OperatorOrgPage {
    pub items: Vec<OperatorOrgSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// Corpo de `PUT /api/operator/v1/organizations/{org_id}/quotas`.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct OperatorQuotasReq {
    /// `null`/negativo = ilimitado.
    #[serde(default)]
    pub max_groups: Option<i32>,
    /// `null`/negativo = ilimitado.
    #[serde(default)]
    pub max_rooms: Option<i32>,
    /// `null`/negativo = ilimitado.
    #[serde(default)]
    pub max_meetings: Option<i32>,
    /// `'freeswitch' | 'provider'`. Omisso ou fora do enum mantém o actual.
    #[serde(default)]
    pub voice_media_backend: Option<String>,
    /// `'shared' | 'dedicated'`. Omisso ou fora do enum mantém o actual.
    #[serde(default)]
    pub voice_did_model: Option<String>,
}

/// Só o administrador da PLATAFORMA (`PLATFORM_ADMIN_USER_IDS`), que não é o de
/// nenhuma organização. `operator` é quem pede, já verificado pelo bordo.
#[facade(version = "v1")]
pub trait Tenants {
    #[requires("platform.administer")]
    async fn list(&self, page: PageRequest) -> Result<OperatorOrgPage, DomainError>;

    #[requires("platform.administer")]
    async fn get(&self, org_id: Uuid) -> Result<OperatorOrgSummary, DomainError>;

    #[requires("platform.administer")]
    async fn set_quotas(
        &self,
        operator: Uuid,
        org_id: Uuid,
        cmd: OperatorQuotasReq,
    ) -> Result<OperatorOrgSummary, DomainError>;

    #[requires("platform.administer")]
    async fn set_seat_limit(
        &self,
        operator: Uuid,
        org_id: Uuid,
        cmd: SeatLimitReq,
    ) -> Result<(), DomainError>;

    #[requires("platform.administer")]
    async fn set_concurrency(
        &self,
        operator: Uuid,
        org_id: Uuid,
        cmd: ConcurrencyLimitReq,
    ) -> Result<ConcurrencyLimit, DomainError>;
}
