//! Adaptador Postgres dos destinos de emissão.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::stream_destination::{
    Change, Cursor, Destination, DestinationRepository, NewDestination, Ready, SealedKey,
};
use sqlx::{postgres::PgArguments, query::QueryAs, PgPool, Postgres};
use uuid::Uuid;

/// Todos os campos de [`Row`].
const COLUMNS: &str = "id, org_id, kind, label, url, key_prefix, \
     (stream_key_sealed <> '') AS has_key, state, created_by, created_at, updated_at";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    org_id: Uuid,
    kind: String,
    label: String,
    url: String,
    key_prefix: String,
    has_key: bool,
    state: String,
    created_by: Uuid,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl From<Row> for Destination {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            kind: r.kind,
            label: r.label,
            url: r.url,
            key_prefix: r.key_prefix,
            has_key: r.has_key,
            state: r.state,
            created_by: r.created_by,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct ReadyRow {
    id: Uuid,
    kind: String,
    label: String,
    url: String,
    stream_key_sealed: String,
}

pub struct PgStreamDestinations {
    pub db: PgPool,
}

impl PgStreamDestinations {
    async fn one(
        &self,
        query: QueryAs<'_, Postgres, Row, PgArguments>,
    ) -> Result<Option<Destination>, DomainError> {
        let row = query.fetch_optional(&self.db).await;
        Ok(row.map_err(DomainError::internal)?.map(Into::into))
    }
}

#[async_trait]
impl DestinationRepository for PgStreamDestinations {
    async fn list(
        &self,
        org: Uuid,
        after: Option<&Cursor>,
        limit: i64,
    ) -> Result<Vec<Destination>, DomainError> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM stream_destinations
              WHERE org_id = $1
                AND ($2::timestamptz IS NULL OR (created_at, id) > ($2, $3))
              ORDER BY created_at, id
              LIMIT $4"
        ))
        .bind(org)
        .bind(after.map(|c| c.at))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn find(&self, org: Uuid, id: Uuid) -> Result<Option<Destination>, DomainError> {
        let sql =
            format!("SELECT {COLUMNS} FROM stream_destinations WHERE id = $1 AND org_id = $2");
        self.one(sqlx::query_as(&sql).bind(id).bind(org)).await
    }

    async fn insert(&self, new: &NewDestination) -> Result<Destination, DomainError> {
        let sql = format!(
            "INSERT INTO stream_destinations
                 (id, org_id, kind, label, url, stream_key_sealed, key_prefix, created_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING {COLUMNS}"
        );
        let query = sqlx::query_as(&sql)
            .bind(new.id)
            .bind(new.org_id)
            .bind(new.kind.as_str())
            .bind(&new.label)
            .bind(&new.url)
            .bind(&new.key.sealed)
            .bind(&new.key.prefix)
            .bind(new.created_by);
        let made = self.one(query).await?;
        made.ok_or_else(|| DomainError::internal("o INSERT não devolveu o destino"))
    }

    async fn change(
        &self,
        org: Uuid,
        id: Uuid,
        change: &Change,
    ) -> Result<Option<Destination>, DomainError> {
        let sql = format!(
            "UPDATE stream_destinations SET
                label = COALESCE($3, label), url = COALESCE($4, url),
                state = COALESCE($5, state), updated_at = now()
              WHERE id = $1 AND org_id = $2 RETURNING {COLUMNS}"
        );
        let query = sqlx::query_as(&sql)
            .bind(id)
            .bind(org)
            .bind(&change.label)
            .bind(&change.url)
            .bind(&change.state);
        self.one(query).await
    }

    async fn replace_key(
        &self,
        org: Uuid,
        id: Uuid,
        key: &SealedKey,
    ) -> Result<Option<Destination>, DomainError> {
        let sql = format!(
            "UPDATE stream_destinations SET stream_key_sealed = $3, key_prefix = $4,
                state = 'ready', updated_at = now()
              WHERE id = $1 AND org_id = $2 RETURNING {COLUMNS}"
        );
        let query = sqlx::query_as(&sql).bind(id).bind(org);
        self.one(query.bind(&key.sealed).bind(&key.prefix)).await
    }

    async fn delete(&self, org: Uuid, id: Uuid) -> Result<bool, DomainError> {
        let done = sqlx::query("DELETE FROM stream_destinations WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(org)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(done.rows_affected() > 0)
    }

    async fn ready(&self, org: Uuid, ids: &[Uuid]) -> Result<Vec<Ready>, DomainError> {
        let rows: Vec<ReadyRow> = sqlx::query_as(
            "SELECT id, kind, label, url, stream_key_sealed FROM stream_destinations
              WHERE org_id = $1 AND id = ANY($2) AND state = 'ready'",
        )
        .bind(org)
        .bind(ids)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let ready = rows.into_iter().map(|r| Ready {
            id: r.id,
            kind: r.kind,
            label: r.label,
            url: r.url,
            sealed_key: r.stream_key_sealed,
        });
        Ok(ready.collect())
    }
}
