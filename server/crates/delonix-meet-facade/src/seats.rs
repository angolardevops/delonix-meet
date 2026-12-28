//! Contrato dos lugares de uma organização.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{bulk::BulkItemResult, Caller};

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SeatsQuery {
    /// Omissão 60.
    pub inactive_days: Option<i64>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ReleaseSeatsReq {
    pub inactive_days: i64,
    /// Só lista quem seria suspenso.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ReleaseSeatsResult {
    pub dry_run: bool,
    pub candidates: Vec<Uuid>,
    pub results: Vec<BulkItemResult>,
    pub seats: SeatSummary,
}

/// Resumo de lugares (ADR-0008 §7).
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SeatSummary {
    /// Tecto do operador; `null` = sem tecto.
    pub limit: Option<i64>,
    /// Pessoas activas que ocupam lugar (sem o utilizador de serviço nem convidados externos).
    pub used: i64,
    pub available: Option<i64>,
    /// Ocupantes com entrada desde o início do mês (fuso `Africa/Luanda`).
    pub active_this_month: i64,
    /// Dias usados para `inactive`.
    pub inactive_days: i64,
    /// Ocupantes sem entrar há `inactive_days` (inclui quem nunca entrou e existe há mais do que isso).
    pub inactive: i64,
    pub owner_missing: bool,
}

#[facade(version = "v1")]
pub trait Seats {
    #[requires("admin.manage_accounts")]
    async fn summary(&self, caller: &Caller, query: SeatsQuery)
        -> Result<SeatSummary, DomainError>;

    /// Suspende quem não entra há N dias. Nunca o Proprietário nem quem pede.
    #[requires("admin.manage_accounts")]
    async fn release(
        &self,
        caller: &Caller,
        cmd: ReleaseSeatsReq,
    ) -> Result<ReleaseSeatsResult, DomainError>;
}
