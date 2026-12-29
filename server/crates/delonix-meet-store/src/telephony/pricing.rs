//! Adaptador Postgres dos preços e das taxas de câmbio.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    money::{Currency, Money},
    pricing::{Cursor, ExchangeRate, NewPrice, NewRate, Price, PricingRepository},
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub struct PgPricing {
    pub db: PgPool,
}

/// O mesmo início duas vezes é um conflito, e não uma falha.
fn write_error(e: sqlx::Error, code: &'static str, message: &str) -> DomainError {
    match e {
        sqlx::Error::Database(d) if d.is_unique_violation() => DomainError::conflict(code, message),
        other => DomainError::internal(other),
    }
}

/// Na transacção de quem chama: um tronco novo nasce com o preço.
pub async fn insert_price(conn: &mut PgConnection, new: &NewPrice) -> Result<(), DomainError> {
    sqlx::query(
        "INSERT INTO telephony_trunk_prices
            (id, org_id, trunk_id, currency, price_per_min_e4, valid_from, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(new.id)
    .bind(new.org_id)
    .bind(new.trunk_id)
    .bind(new.price_per_min.currency.as_str())
    .bind(new.price_per_min.amount_e4)
    .bind(new.valid_from)
    .bind(new.created_by)
    .execute(conn)
    .await
    .map(|_| ())
    .map_err(|e| {
        write_error(
            e,
            "telephony.price_exists",
            "já há um preço com esse início",
        )
    })
}

#[async_trait]
impl PricingRepository for PgPricing {
    async fn trunk_exists(&self, org: Uuid, trunk: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM telephony_trunks WHERE id = $1 AND org_id = $2)",
        )
        .bind(trunk)
        .bind(org)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn prices(
        &self,
        org: Uuid,
        trunk: Uuid,
        after: Option<&Cursor>,
        limit: i64,
    ) -> Result<Vec<Price>, DomainError> {
        let rows: Vec<(Uuid, DateTime<Utc>, i64, String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT id, valid_from, price_per_min_e4, currency, created_at
               FROM telephony_trunk_prices
              WHERE trunk_id = $1 AND org_id = $2
                AND ($3::timestamptz IS NULL OR (valid_from, id) < ($3, $4))
              ORDER BY valid_from DESC, id DESC LIMIT $5",
        )
        .bind(trunk)
        .bind(org)
        .bind(after.map(|c| c.at))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let prices = rows
            .into_iter()
            .map(|(id, valid_from, amount, currency, created_at)| {
                Ok(Price {
                    id,
                    trunk_id: trunk,
                    price_per_min: Money::new(amount, Currency::parse(&currency)?),
                    valid_from,
                    created_at,
                })
            });
        prices.collect()
    }

    async fn add_price(&self, new: &NewPrice) -> Result<(), DomainError> {
        let mut conn = self.db.acquire().await.map_err(DomainError::internal)?;
        insert_price(&mut conn, new).await
    }

    async fn rates(
        &self,
        org: Uuid,
        after: Option<&Cursor>,
        limit: i64,
    ) -> Result<Vec<ExchangeRate>, DomainError> {
        let rows: Vec<(Uuid, String, i64, DateTime<Utc>, DateTime<Utc>)> = sqlx::query_as(
            "SELECT id, currency, aoa_per_unit_e6, valid_from, created_at
               FROM telephony_exchange_rates
              WHERE org_id = $1 AND ($2::timestamptz IS NULL OR (valid_from, id) < ($2, $3))
              ORDER BY valid_from DESC, id DESC LIMIT $4",
        )
        .bind(org)
        .bind(after.map(|c| c.at))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let rates =
            rows.into_iter()
                .map(
                    |(id, currency, aoa_per_unit_e6, valid_from, created_at)| ExchangeRate {
                        id,
                        currency,
                        aoa_per_unit_e6,
                        valid_from,
                        created_at,
                    },
                );
        Ok(rates.collect())
    }

    async fn add_rate(&self, new: &NewRate) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO telephony_exchange_rates
                (id, org_id, currency, aoa_per_unit_e6, valid_from, created_by)
             VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(new.id)
        .bind(new.org_id)
        .bind(new.currency.as_str())
        .bind(new.aoa_per_unit_e6)
        .bind(new.valid_from)
        .bind(new.created_by)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(|e| write_error(e, "telephony.rate_exists", "já há uma taxa com esse início"))
    }
}
