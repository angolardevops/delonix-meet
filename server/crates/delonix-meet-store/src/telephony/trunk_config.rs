//! Adaptador Postgres da configuração das operadoras.

use super::pricing::insert_price;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    cost::PricePoint,
    money::{Currency, Money},
    pricing::NewPrice,
    trunk::validate_order,
    trunk_config::{
        ensure_room_for_another, CallCounts, Cursor, NewTrunk, TrunkChange, TrunkConfig,
        TrunkRepository,
    },
};
use sqlx::{PgConnection, PgPool};
use std::collections::HashMap;
use uuid::Uuid;

const COLUMNS: &str = "id, name, short_code, scope, host, port, transport, srtp, register, username, \
     (password_sealed <> '') AS password_configured, prefixes, max_channels, position, enabled, created_at, updated_at";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    name: String,
    short_code: String,
    scope: String,
    host: String,
    port: i32,
    transport: String,
    srtp: String,
    register: bool,
    username: String,
    password_configured: bool,
    prefixes: Vec<String>,
    max_channels: i32,
    position: i32,
    enabled: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl From<Row> for TrunkConfig {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            name: r.name,
            short_code: r.short_code,
            scope: r.scope,
            host: r.host,
            port: r.port,
            transport: r.transport,
            srtp: r.srtp,
            register: r.register,
            username: r.username,
            password_configured: r.password_configured,
            prefixes: r.prefixes,
            max_channels: r.max_channels,
            position: r.position,
            enabled: r.enabled,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

pub struct PgTrunks {
    pub db: PgPool,
}

/// Uma organização mexe na ordem dos seus troncos uma vez de cada vez.
async fn lock_order(conn: &mut PgConnection, org: Uuid) -> Result<(), DomainError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('telephony_trunks:' || $1::text))")
        .bind(org)
        .execute(conn)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
}

fn name_error(e: sqlx::Error) -> DomainError {
    match e {
        sqlx::Error::Database(d) if d.is_unique_violation() => DomainError::conflict(
            "telephony.trunk_name_taken",
            "já existe uma operadora com esse nome nesta organização",
        ),
        other => DomainError::internal(other),
    }
}

#[async_trait]
impl TrunkRepository for PgTrunks {
    async fn page(
        &self,
        org: Uuid,
        after: Option<&Cursor>,
        limit: i64,
    ) -> Result<Vec<TrunkConfig>, DomainError> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM telephony_trunks
              WHERE org_id = $1 AND ($2::int IS NULL OR (position, id) > ($2, $3))
              ORDER BY position, id LIMIT $4"
        ))
        .bind(org)
        .bind(after.map(|c| c.position))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn get(&self, org: Uuid, id: Uuid) -> Result<Option<TrunkConfig>, DomainError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM telephony_trunks WHERE id = $1 AND org_id = $2"
        ))
        .bind(id)
        .bind(org)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn create(&self, new: &NewTrunk, price: Option<&NewPrice>) -> Result<(), DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        lock_order(&mut tx, new.org_id).await?;
        // Dentro do cadeado, para duas criações não passarem o tecto.
        let (existing, next): (i64, i32) = sqlx::query_as(
            "SELECT count(*), COALESCE(MAX(position) + 1, 0)
               FROM telephony_trunks WHERE org_id = $1",
        )
        .bind(new.org_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        ensure_room_for_another(existing)?;
        sqlx::query(
            "INSERT INTO telephony_trunks
                (id, org_id, name, short_code, scope, host, port, transport, srtp, register, username,
                 password_sealed, prefixes, max_channels, position, enabled, created_by)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)",
        )
        .bind(new.id)
        .bind(new.org_id)
        .bind(&new.name)
        .bind(&new.short_code)
        .bind(&new.scope)
        .bind(&new.host)
        .bind(new.port)
        .bind(&new.transport)
        .bind(&new.srtp)
        .bind(new.register)
        .bind(&new.username)
        .bind(&new.password_sealed)
        .bind(&new.prefixes)
        .bind(new.max_channels)
        .bind(next)
        .bind(new.enabled)
        .bind(new.created_by)
        .execute(&mut *tx)
        .await
        .map_err(name_error)?;
        if let Some(price) = price {
            insert_price(&mut tx, price).await?;
        }
        tx.commit().await.map_err(DomainError::internal)
    }

    async fn change(&self, org: Uuid, id: Uuid, change: &TrunkChange) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE telephony_trunks SET
                name = COALESCE($3, name), short_code = COALESCE($4, short_code),
                scope = COALESCE($5, scope), host = COALESCE($6, host), port = COALESCE($7, port),
                transport = COALESCE($8, transport), srtp = COALESCE($9, srtp),
                register = COALESCE($10, register), username = COALESCE($11, username),
                password_sealed = COALESCE($12, password_sealed), prefixes = COALESCE($13, prefixes),
                max_channels = COALESCE($14, max_channels), enabled = COALESCE($15, enabled),
                updated_at = now()
              WHERE id = $1 AND org_id = $2",
        )
        .bind(id)
        .bind(org)
        .bind(&change.name)
        .bind(&change.short_code)
        .bind(&change.scope)
        .bind(&change.host)
        .bind(change.port)
        .bind(&change.transport)
        .bind(&change.srtp)
        .bind(change.register)
        .bind(&change.username)
        .bind(&change.password_sealed)
        .bind(&change.prefixes)
        .bind(change.max_channels)
        .bind(change.enabled)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(name_error)
    }

    async fn delete(&self, org: Uuid, id: Uuid) -> Result<bool, DomainError> {
        let deleted = sqlx::query("DELETE FROM telephony_trunks WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(org)
            .execute(&self.db)
            .await;
        match deleted {
            Ok(done) => Ok(done.rows_affected() > 0),
            Err(sqlx::Error::Database(d)) if d.is_foreign_key_violation() => {
                Err(DomainError::conflict(
                    "telephony.trunk_in_use",
                    "o plano de marcação usa esta operadora — tira-a das regras primeiro",
                ))
            }
            Err(e) => Err(DomainError::internal(e)),
        }
    }

    async fn reorder(&self, org: Uuid, order: &[Uuid]) -> Result<Vec<Uuid>, DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        lock_order(&mut tx, org).await?;
        let before: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM telephony_trunks WHERE org_id = $1 ORDER BY position, id",
        )
        .bind(org)
        .fetch_all(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        validate_order(order, &before)?;
        for (position, id) in (0_i32..).zip(order) {
            sqlx::query(
                "UPDATE telephony_trunks SET position = $3, updated_at = now()
                  WHERE id = $1 AND org_id = $2",
            )
            .bind(id)
            .bind(org)
            .bind(position)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        }
        tx.commit().await.map_err(DomainError::internal)?;
        Ok(before)
    }

    async fn national_order(&self, org: Uuid) -> Result<Vec<Uuid>, DomainError> {
        sqlx::query_scalar(
            "SELECT id FROM telephony_trunks
              WHERE org_id = $1 AND scope = 'national' ORDER BY position, id",
        )
        .bind(org)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn outbound_counts(
        &self,
        org: Uuid,
        hours: i32,
    ) -> Result<HashMap<Uuid, CallCounts>, DomainError> {
        let rows: Vec<(Uuid, i64, i64)> = sqlx::query_as(
            "SELECT trunk_id, COUNT(*)::bigint, COUNT(*) FILTER (WHERE outcome = 'answered')::bigint
               FROM telephony_call_records
              WHERE org_id = $1 AND direction = 'outbound' AND trunk_id IS NOT NULL
                AND started_at >= now() - make_interval(hours => $2)
              GROUP BY trunk_id",
        )
        .bind(org)
        .bind(hours)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let counts = rows
            .into_iter()
            .map(|(trunk, attempts, answered)| (trunk, CallCounts { attempts, answered }));
        Ok(counts.collect())
    }

    async fn prices(&self, org: Uuid) -> Result<HashMap<Uuid, Vec<PricePoint>>, DomainError> {
        let rows: Vec<(Uuid, Uuid, DateTime<Utc>, i64, String)> = sqlx::query_as(
            "SELECT trunk_id, id, valid_from, price_per_min_e4, currency
               FROM telephony_trunk_prices WHERE org_id = $1",
        )
        .bind(org)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let mut prices: HashMap<Uuid, Vec<PricePoint>> = HashMap::new();
        for (trunk, id, valid_from, amount, currency) in rows {
            prices.entry(trunk).or_default().push(PricePoint {
                id,
                valid_from,
                price_per_min: Money::new(amount, Currency::parse(&currency)?),
            });
        }
        Ok(prices)
    }
}
