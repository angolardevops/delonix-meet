//! Contrato dos preços por minuto das operadoras e das taxas de câmbio.

use crate::{call_log::MoneyDto, Caller};
use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PriceInput {
    /// Decimal, até 4 casas (`"9.40"`).
    pub amount: String,
    /// `AOA` | `USD`.
    pub currency: String,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Price {
    pub id: Uuid,
    pub trunk_id: Uuid,
    pub price_per_min: MoneyDto,
    pub valid_from: DateTime<Utc>,
    /// Se é o preço em vigor agora.
    pub in_force: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PricePage {
    pub items: Vec<Price>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreatePriceReq {
    pub price_per_min: PriceInput,
    /// Omissão: agora. Nunca no passado (um preço não reescreve chamadas já
    /// taxadas); tolerância de 60 s para relógios.
    #[serde(default)]
    pub valid_from: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ExchangeRate {
    pub id: Uuid,
    /// `USD`.
    pub currency: String,
    /// Kz por unidade, decimal com 6 casas.
    pub aoa_per_unit: String,
    pub valid_from: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ExchangeRatePage {
    pub items: Vec<ExchangeRate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateRateReq {
    /// `USD`.
    pub currency: String,
    /// Kz por unidade (`"912.50"`).
    pub aoa_per_unit: String,
    #[serde(default)]
    pub valid_from: Option<DateTime<Utc>>,
}

/// Um valor novo sucede ao anterior; nenhum se altera nem se apaga.
#[facade(version = "v1")]
pub trait TelephonyPricing {
    #[requires("org.administer")]
    async fn prices(
        &self,
        caller: &Caller,
        trunk_id: Uuid,
        page: PageRequest,
    ) -> Result<PricePage, DomainError>;

    #[requires("org.administer")]
    async fn add_price(
        &self,
        caller: &Caller,
        trunk_id: Uuid,
        req: CreatePriceReq,
    ) -> Result<Price, DomainError>;

    #[requires("org.administer")]
    async fn rates(
        &self,
        caller: &Caller,
        page: PageRequest,
    ) -> Result<ExchangeRatePage, DomainError>;

    #[requires("org.administer")]
    async fn add_rate(
        &self,
        caller: &Caller,
        req: CreateRateReq,
    ) -> Result<ExchangeRate, DomainError>;
}
