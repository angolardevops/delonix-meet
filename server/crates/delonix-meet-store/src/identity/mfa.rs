//! Adaptador Postgres do segundo factor (`user_mfa`, `user_mfa_backup_codes`).

use async_trait::async_trait;
use delonix_meet_domain::identity::{
    factors::{FactorSource, Factors},
    mfa as rules,
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

fn boom(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

pub struct PgMfa {
    db: PgPool,
}

impl PgMfa {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

async fn write_codes(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    code_hashes: &[String],
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM user_mfa_backup_codes WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    for hash in code_hashes {
        sqlx::query("INSERT INTO user_mfa_backup_codes (user_id, code_hash) VALUES ($1, $2)")
            .bind(user_id)
            .bind(hash)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

#[async_trait]
impl FactorSource for PgMfa {
    async fn factors(&self, user_id: Uuid) -> Result<Factors, rules::RepositoryError> {
        let (totp_enabled, passkeys): (bool, i64) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM user_mfa WHERE user_id = $1 AND enabled_at IS NOT NULL),
                    (SELECT COUNT(*) FROM user_passkeys WHERE user_id = $1)",
        )
        .bind(user_id)
        .fetch_one(&self.db)
        .await
        .map_err(boom)?;
        Ok(Factors {
            totp_enabled,
            passkeys,
        })
    }
}

#[async_trait]
impl rules::MfaRepository for PgMfa {
    async fn enrollment(
        &self,
        user_id: Uuid,
    ) -> Result<Option<rules::Enrollment>, rules::RepositoryError> {
        let row: Option<(String, bool)> = sqlx::query_as(
            "SELECT secret, enabled_at IS NOT NULL FROM user_mfa WHERE user_id = $1",
        )
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(|(secret, enabled)| rules::Enrollment { secret, enabled }))
    }

    async fn account_email(&self, user_id: Uuid) -> Result<Option<String>, rules::RepositoryError> {
        sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&self.db)
            .await
            .map_err(boom)
    }

    async fn enroll(&self, user_id: Uuid, secret: &str) -> Result<(), rules::RepositoryError> {
        sqlx::query(
            "INSERT INTO user_mfa (user_id, secret, enabled_at, last_step) VALUES ($1, $2, NULL, NULL)
             ON CONFLICT (user_id) DO UPDATE SET secret = EXCLUDED.secret, enabled_at = NULL, last_step = NULL",
        )
        .bind(user_id)
        .bind(secret)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(())
    }

    async fn activate(
        &self,
        user_id: Uuid,
        step: i64,
        code_hashes: &[String],
    ) -> Result<(), rules::RepositoryError> {
        let mut tx = self.db.begin().await.map_err(boom)?;
        sqlx::query("UPDATE user_mfa SET enabled_at = now(), last_step = $2 WHERE user_id = $1")
            .bind(user_id)
            .bind(step)
            .execute(&mut *tx)
            .await
            .map_err(boom)?;
        write_codes(&mut tx, user_id, code_hashes)
            .await
            .map_err(boom)?;
        tx.commit().await.map_err(boom)
    }

    async fn disable(&self, user_id: Uuid) -> Result<(), rules::RepositoryError> {
        for sql in [
            "DELETE FROM user_mfa WHERE user_id = $1",
            "DELETE FROM user_mfa_backup_codes WHERE user_id = $1",
        ] {
            sqlx::query(sql)
                .bind(user_id)
                .execute(&self.db)
                .await
                .map_err(boom)?;
        }
        Ok(())
    }

    async fn replace_backup_codes(
        &self,
        user_id: Uuid,
        code_hashes: &[String],
    ) -> Result<(), rules::RepositoryError> {
        let mut tx = self.db.begin().await.map_err(boom)?;
        write_codes(&mut tx, user_id, code_hashes)
            .await
            .map_err(boom)?;
        tx.commit().await.map_err(boom)
    }

    async fn unused_backup_codes(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<rules::BackupCode>, rules::RepositoryError> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id, code_hash FROM user_mfa_backup_codes
             WHERE user_id = $1 AND used_at IS NULL",
        )
        .bind(user_id)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        Ok(rows
            .into_iter()
            .map(|(id, hash)| rules::BackupCode { id, hash })
            .collect())
    }

    async fn advance_step(&self, user_id: Uuid, step: i64) -> Result<bool, rules::RepositoryError> {
        // O UPDATE condicional é a barreira: duas tentativas em paralelo, só uma
        // actualiza a linha.
        let updated = sqlx::query(
            "UPDATE user_mfa SET last_step = $2
             WHERE user_id = $1 AND (last_step IS NULL OR last_step < $2)",
        )
        .bind(user_id)
        .bind(step)
        .execute(&self.db)
        .await
        .map_err(boom)?
        .rows_affected();
        Ok(updated > 0)
    }

    async fn use_backup_code(&self, code_id: i64) -> Result<bool, rules::RepositoryError> {
        let updated = sqlx::query(
            "UPDATE user_mfa_backup_codes SET used_at = now() WHERE id = $1 AND used_at IS NULL",
        )
        .bind(code_id)
        .execute(&self.db)
        .await
        .map_err(boom)?
        .rows_affected();
        Ok(updated == 1)
    }
}
