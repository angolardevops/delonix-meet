//! Adaptador Postgres da prova de posse do domínio de email.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::organization::domain_proof::{Claim, ClaimRepository};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgClaims {
    db: PgPool,
}

impl PgClaims {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ClaimRepository for PgClaims {
    async fn find(&self, org_id: Uuid) -> Result<Option<Claim>, DomainError> {
        let row: Option<(String, Option<String>, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT email_domain, email_domain_verify_token, email_domain_verified_at
             FROM organizations WHERE id = $1",
        )
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(domain, token, verified_at)| Claim {
            domain,
            token,
            verified_at,
        }))
    }

    async fn save_token(&self, org_id: Uuid, token: &str) -> Result<(), DomainError> {
        sqlx::query("UPDATE organizations SET email_domain_verify_token = $1 WHERE id = $2")
            .bind(token)
            .bind(org_id)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn mark_verified(&self, org_id: Uuid) -> Result<(), DomainError> {
        sqlx::query("UPDATE organizations SET email_domain_verified_at = now() WHERE id = $1")
            .bind(org_id)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }
}
