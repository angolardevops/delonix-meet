//! Adaptador Postgres da configuração do SSO de uma organização.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::organization::sso_settings::{
    SsoChange, SsoSettings, SsoSettingsRepository,
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct SsoRow {
    org_id: Uuid,
    issuer_url: String,
    client_id: String,
    enforce_sso: bool,
    has_client_secret: bool,
}

pub struct PgSsoSettings {
    db: PgPool,
}

impl PgSsoSettings {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl SsoSettingsRepository for PgSsoSettings {
    async fn find(&self, org_id: Uuid) -> Result<Option<SsoSettings>, DomainError> {
        let row: Option<SsoRow> = sqlx::query_as(
            "SELECT org_id, issuer_url, client_id, enforce_sso,
                    client_secret <> '' AS has_client_secret
             FROM org_sso_configs WHERE org_id = $1",
        )
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| SsoSettings {
            org_id: r.org_id,
            issuer_url: r.issuer_url,
            client_id: r.client_id,
            enforce_sso: r.enforce_sso,
            has_client_secret: r.has_client_secret,
        }))
    }

    async fn save(&self, org_id: Uuid, change: &SsoChange) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO org_sso_configs (org_id, issuer_url, client_id, client_secret, enforce_sso)
             VALUES ($1, $2, $3, COALESCE($4, ''), $5)
             ON CONFLICT (org_id) DO UPDATE
             SET issuer_url    = EXCLUDED.issuer_url,
                 client_id     = EXCLUDED.client_id,
                 client_secret = COALESCE($4, org_sso_configs.client_secret),
                 enforce_sso   = EXCLUDED.enforce_sso,
                 updated_at    = now()",
        )
        .bind(org_id)
        .bind(&change.issuer_url)
        .bind(&change.client_id)
        .bind(change.sealed_secret.as_deref())
        .bind(change.enforce_sso)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn delete(&self, org_id: Uuid) -> Result<bool, DomainError> {
        let done = sqlx::query("DELETE FROM org_sso_configs WHERE org_id = $1")
            .bind(org_id)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(done.rows_affected() > 0)
    }
}
