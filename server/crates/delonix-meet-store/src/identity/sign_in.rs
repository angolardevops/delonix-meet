//! Adaptador Postgres das contas, para a entrada.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_domain::identity::sign_in as rules;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct AccountRow {
    id: Uuid,
    email: String,
    username: String,
    created_at: DateTime<Utc>,
    locale: String,
    password_hash: String,
}

fn boom(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

impl From<AccountRow> for rules::AccountCredentials {
    fn from(row: AccountRow) -> Self {
        Self {
            account: rules::Account {
                id: row.id,
                email: row.email,
                username: row.username,
                created_at: row.created_at,
                locale: row.locale,
            },
            password_hash: row.password_hash,
        }
    }
}

pub struct PgAccounts {
    db: PgPool,
}

impl PgAccounts {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl rules::AccountSource for PgAccounts {
    async fn by_email(
        &self,
        email: &str,
    ) -> Result<Option<rules::AccountCredentials>, rules::RepositoryError> {
        // O `locale` do login com palavra-passe é sempre `pt`, como até aqui.
        let row: Option<AccountRow> = sqlx::query_as(
            "SELECT id, email, username, created_at, 'pt' AS locale, password_hash
               FROM users WHERE email = $1",
        )
        .bind(email)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(Into::into))
    }

    async fn by_id(&self, user_id: Uuid) -> Result<Option<rules::Account>, rules::RepositoryError> {
        let row: Option<AccountRow> = sqlx::query_as(
            "SELECT id, email, username, created_at, COALESCE(locale, 'pt') AS locale, '' AS password_hash
               FROM users WHERE id = $1",
        )
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(|r| rules::AccountCredentials::from(r).account))
    }
}
