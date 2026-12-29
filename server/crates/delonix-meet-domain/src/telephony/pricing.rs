//! Preços por minuto e taxas de câmbio, com história: um valor novo sucede ao
//! anterior e nunca muda uma chamada já taxada.

use super::money::{Currency, Money};
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use delonix_meet_core::DomainError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Folga para relógios desacertados.
const CLOCK_SLACK_SECS: i64 = 60;

#[derive(Debug, Clone)]
pub struct Price {
    pub id: Uuid,
    pub trunk_id: Uuid,
    pub price_per_min: Money,
    pub valid_from: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewPrice {
    pub id: Uuid,
    pub org_id: Uuid,
    pub trunk_id: Uuid,
    pub price_per_min: Money,
    pub valid_from: DateTime<Utc>,
    pub created_by: Uuid,
}

#[derive(Debug, Clone)]
pub struct ExchangeRate {
    pub id: Uuid,
    pub currency: String,
    pub aoa_per_unit_e6: i64,
    pub valid_from: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewRate {
    pub id: Uuid,
    pub org_id: Uuid,
    pub currency: Currency,
    pub aoa_per_unit_e6: i64,
    pub valid_from: DateTime<Utc>,
    pub created_by: Uuid,
}

/// Quando começa a valer. Omisso, já; nunca no passado.
pub fn starts_at(
    wanted: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, DomainError> {
    match wanted {
        None => Ok(now),
        Some(at) if at >= now - Duration::seconds(CLOCK_SLACK_SECS) => Ok(at),
        Some(_) => Err(DomainError::invalid(
            "telephony.price_backdated",
            "um preço ou taxa não pode começar no passado — as chamadas já taxadas não mudam",
        )
        .with_field("valid_from", "agora ou no futuro")),
    }
}

/// A moeda de uma taxa para Kz.
pub fn foreign(currency: &str) -> Result<Currency, DomainError> {
    match Currency::parse(currency)? {
        Currency::Aoa => Err(DomainError::invalid(
            "telephony.invalid_currency",
            "a taxa é de uma moeda estrangeira para Kz",
        )),
        other => Ok(other),
    }
}

/// Descendente por `(valid_from, id)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cursor {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

#[async_trait]
pub trait PricingRepository: Send + Sync {
    async fn trunk_exists(&self, org: Uuid, trunk: Uuid) -> Result<bool, DomainError>;
    async fn prices(
        &self,
        org: Uuid,
        trunk: Uuid,
        after: Option<&Cursor>,
        limit: i64,
    ) -> Result<Vec<Price>, DomainError>;
    /// `telephony.price_exists` se já há um com o mesmo início.
    async fn add_price(&self, new: &NewPrice) -> Result<(), DomainError>;
    async fn rates(
        &self,
        org: Uuid,
        after: Option<&Cursor>,
        limit: i64,
    ) -> Result<Vec<ExchangeRate>, DomainError>;
    /// `telephony.rate_exists` se já há uma com o mesmo início.
    async fn add_rate(&self, new: &NewRate) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_starts_in_the_past_but_clocks_may_drift() {
        let now = Utc::now();
        assert_eq!(starts_at(None, now).unwrap(), now);
        let drift = now - Duration::seconds(CLOCK_SLACK_SECS);
        assert_eq!(starts_at(Some(drift), now).unwrap(), drift);
        let past = starts_at(Some(drift - Duration::seconds(1)), now);
        assert_eq!(past.unwrap_err().code, "telephony.price_backdated");
    }

    #[test]
    fn a_rate_is_from_another_currency() {
        assert_eq!(foreign("USD").unwrap(), Currency::Usd);
        assert!(foreign("AOA").is_err());
        assert!(foreign("EUR").is_err());
    }
}
