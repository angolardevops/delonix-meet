//! Adaptador Postgres da reposição por email (`password_resets`, canal `email`).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_domain::identity::password_recovery as rules;
use sqlx::PgPool;
use uuid::Uuid;

fn boom(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

pub struct PgPasswordRecovery {
    db: PgPool,
}

impl PgPasswordRecovery {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl rules::PasswordRecoveryRepository for PgPasswordRecovery {
    async fn find_by_email(
        &self,
        email: &str,
    ) -> Result<Option<rules::Candidate>, rules::RepositoryError> {
        let row: Option<(Uuid, String, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT id, COALESCE(locale, 'pt'), email_verified_at FROM users WHERE email = $1",
        )
        .bind(email)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(|(user_id, locale, verified_at)| rules::Candidate {
            user_id,
            locale,
            email_verified: verified_at.is_some(),
        }))
    }

    async fn issue(
        &self,
        reset: &rules::NewReset,
        interval_secs: i64,
    ) -> Result<rules::IssueOutcome, rules::RepositoryError> {
        let mut tx = self.db.begin().await.map_err(boom)?;
        // A linha da pessoa fica bloqueada: dois pedidos simultâneos para o
        // mesmo endereço não passam os dois.
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
            .bind(reset.user_id)
            .execute(&mut *tx)
            .await
            .map_err(boom)?;
        let last: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT max(created_at) FROM password_resets WHERE user_id = $1 AND channel = 'email'",
        )
        .bind(reset.user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(boom)?;
        if let Some(last) = last {
            let elapsed_secs = (Utc::now() - last).num_seconds();
            if elapsed_secs < interval_secs {
                return Ok(rules::IssueOutcome::TooSoon { elapsed_secs });
            }
        }
        // Uma pendente por pessoa, em QUALQUER canal (índice da 0106).
        sqlx::query(
            "UPDATE password_resets SET status = 'revoked' WHERE user_id = $1 AND status = 'pending'",
        )
        .bind(reset.user_id)
        .execute(&mut *tx)
        .await
        .map_err(boom)?;
        sqlx::query(
            "INSERT INTO password_resets (user_id, org_id, token_hash, token_prefix, expires_at, channel)
             VALUES ($1, NULL, $2, $3, $4, 'email')",
        )
        .bind(reset.user_id)
        .bind(&reset.token_hash)
        .bind(&reset.token_prefix)
        .bind(reset.expires_at)
        .execute(&mut *tx)
        .await
        .map_err(boom)?;
        tx.commit().await.map_err(boom)?;
        Ok(rules::IssueOutcome::Issued)
    }
}
