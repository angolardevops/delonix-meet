//! Adaptador Postgres das chaves de API (`org_api_keys`). Só SQL e tradução: as
//! regras vivem em `delonix_meet_domain::identity::api_key`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_domain::identity::api_key as rules;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct StoredRow {
    id: Uuid,
    org_id: Uuid,
    created_by: Uuid,
    scopes: Vec<String>,
    expires_at: Option<DateTime<Utc>>,
    last_used_at: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct SummaryRow {
    id: Uuid,
    name: String,
    prefix: String,
    created_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
    scopes: Vec<String>,
    expires_at: Option<DateTime<Utc>>,
}

fn boom(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

pub struct PgApiKeys {
    db: PgPool,
}

impl PgApiKeys {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl rules::ApiKeyRepository for PgApiKeys {
    async fn find_by_hash(
        &self,
        key_hash: &str,
    ) -> Result<Option<rules::StoredKey>, rules::RepositoryError> {
        let row: Option<StoredRow> = sqlx::query_as(
            "SELECT id, org_id, created_by, scopes, expires_at, last_used_at
             FROM org_api_keys WHERE key_hash = $1",
        )
        .bind(key_hash)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(|r| rules::StoredKey {
            id: r.id,
            org_id: r.org_id,
            created_by: r.created_by,
            scopes: r.scopes,
            expires_at: r.expires_at,
            last_used_at: r.last_used_at,
        }))
    }

    async fn touch_last_used(
        &self,
        id: Uuid,
        throttle_secs: i64,
    ) -> Result<(), rules::RepositoryError> {
        // A guarda repete-se no `WHERE` para que dois nós com a mesma leitura
        // antiga não escrevam os dois.
        sqlx::query(
            "UPDATE org_api_keys SET last_used_at = now()
             WHERE id = $1
               AND (last_used_at IS NULL
                    OR last_used_at <= now() - make_interval(secs => $2))",
        )
        .bind(id)
        .bind(throttle_secs as f64)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(())
    }

    async fn list(&self, org_id: Uuid) -> Result<Vec<rules::KeySummary>, rules::RepositoryError> {
        let rows: Vec<SummaryRow> = sqlx::query_as(
            "SELECT id, name, prefix, created_at, last_used_at, scopes, expires_at
             FROM org_api_keys WHERE org_id = $1 ORDER BY created_at DESC",
        )
        .bind(org_id)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        Ok(rows
            .into_iter()
            .map(|r| rules::KeySummary {
                id: r.id,
                name: r.name,
                prefix: r.prefix,
                created_at: r.created_at,
                last_used_at: r.last_used_at,
                scopes: r.scopes,
                expires_at: r.expires_at,
            })
            .collect())
    }

    async fn insert(&self, new: &rules::NewKey) -> Result<Uuid, rules::RepositoryError> {
        let scopes: Vec<&str> = new.scopes.iter().map(|s| s.as_str()).collect();
        sqlx::query_scalar(
            "INSERT INTO org_api_keys (org_id, name, prefix, key_hash, created_by, scopes, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
        )
        .bind(new.org_id)
        .bind(&new.name)
        .bind(&new.prefix)
        .bind(&new.key_hash)
        .bind(new.created_by)
        .bind(scopes)
        .bind(new.expires_at)
        .fetch_one(&self.db)
        .await
        .map_err(boom)
    }

    async fn delete(&self, org_id: Uuid, key_id: Uuid) -> Result<bool, rules::RepositoryError> {
        let deleted = sqlx::query("DELETE FROM org_api_keys WHERE id = $1 AND org_id = $2")
            .bind(key_id)
            .bind(org_id)
            .execute(&self.db)
            .await
            .map_err(boom)?
            .rows_affected();
        Ok(deleted > 0)
    }
}
