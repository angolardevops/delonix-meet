//! Adaptador Postgres dos refresh tokens.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_domain::identity::session_tokens as rules;
use sqlx::PgPool;
use uuid::Uuid;

fn boom(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

pub struct PgRefreshTokens {
    db: PgPool,
}

impl PgRefreshTokens {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl rules::RefreshTokenRepository for PgRefreshTokens {
    async fn insert(&self, token: &rules::RefreshRecord) -> Result<(), rules::RepositoryError> {
        sqlx::query(
            "INSERT INTO refresh_tokens
                (token_hash, user_id, expires_at, session_id, session_started_at, user_agent, ip_address)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(&token.token_hash)
        .bind(token.user_id)
        .bind(token.expires_at)
        .bind(token.session_id)
        .bind(token.session_started_at)
        .bind(&token.user_agent)
        .bind(&token.ip)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(())
    }

    // Terminar uma sessão já revoga os tokens dela; a junção é a segunda
    // barreira.
    async fn owner(
        &self,
        token_hash: &str,
    ) -> Result<Option<rules::RefreshOwner>, rules::RepositoryError> {
        let row: Option<(Uuid, Uuid, DateTime<Utc>)> = sqlx::query_as(
            "SELECT t.user_id, t.session_id, t.session_started_at FROM refresh_tokens t
               LEFT JOIN user_sessions s ON s.id = t.session_id
             WHERE t.token_hash = $1 AND NOT t.revoked AND t.expires_at > now()
               AND s.revoked_at IS NULL",
        )
        .bind(token_hash)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(
            |(user_id, session_id, session_started_at)| rules::RefreshOwner {
                user_id,
                session_id,
                session_started_at,
            },
        ))
    }

    async fn spend(&self, token_hash: &str) -> Result<bool, rules::RepositoryError> {
        let done = sqlx::query(
            "UPDATE refresh_tokens SET revoked = TRUE WHERE token_hash = $1 AND NOT revoked",
        )
        .bind(token_hash)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(done.rows_affected() > 0)
    }

    async fn revoke(
        &self,
        token_hash: &str,
    ) -> Result<Option<(Uuid, Uuid)>, rules::RepositoryError> {
        sqlx::query_as(
            "UPDATE refresh_tokens SET revoked = TRUE WHERE token_hash = $1
             RETURNING user_id, session_id",
        )
        .bind(token_hash)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)
    }

    async fn touch_account(&self, user_id: Uuid) -> Result<(), rules::RepositoryError> {
        sqlx::query("UPDATE users SET last_access_at = now() WHERE id = $1")
            .bind(user_id)
            .execute(&self.db)
            .await
            .map_err(boom)?;
        Ok(())
    }
}
