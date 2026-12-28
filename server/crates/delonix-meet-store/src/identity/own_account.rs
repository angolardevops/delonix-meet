//! Adaptador Postgres dos dados da própria conta.

use async_trait::async_trait;
use delonix_meet_domain::identity::own_account::{
    OwnAccountRepository, PublicAccount, RepositoryError,
};
use sqlx::{postgres::PgRow, PgPool, Row};
use uuid::Uuid;

/// As colunas que o [`public_account`] lê; `u` é `users`.
pub const COLUMNS: &str =
    "u.id, u.email, u.username, u.created_at, COALESCE(u.locale, 'pt') AS locale";

pub fn public_account(row: &PgRow) -> sqlx::Result<PublicAccount> {
    Ok(PublicAccount {
        id: row.try_get("id")?,
        email: row.try_get("email")?,
        username: row.try_get("username")?,
        created_at: row.try_get("created_at")?,
        locale: row.try_get("locale")?,
    })
}

pub struct PgOwnAccount {
    db: PgPool,
}

impl PgOwnAccount {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }

    async fn write(
        &self,
        sql: &'static str,
        value: &str,
        user_id: Uuid,
    ) -> Result<(), RepositoryError> {
        let done = sqlx::query(sql).bind(value).bind(user_id);
        done.execute(&self.db).await.map_err(boom)?;
        Ok(())
    }
}

fn boom(e: sqlx::Error) -> RepositoryError {
    RepositoryError::new(e)
}

#[async_trait]
impl OwnAccountRepository for PgOwnAccount {
    async fn find(&self, user_id: Uuid) -> Result<Option<PublicAccount>, RepositoryError> {
        let row = sqlx::query(&format!("SELECT {COLUMNS} FROM users u WHERE u.id = $1"))
            .bind(user_id)
            .fetch_optional(&self.db)
            .await
            .map_err(boom)?;
        row.as_ref().map(public_account).transpose().map_err(boom)
    }

    async fn set_username(&self, user_id: Uuid, username: &str) -> Result<(), RepositoryError> {
        let sql = "UPDATE users SET username = $1 WHERE id = $2";
        self.write(sql, username, user_id).await
    }

    async fn set_password_hash(&self, user_id: Uuid, hash: &str) -> Result<(), RepositoryError> {
        let sql = "UPDATE users SET password_hash = $1, password_changed_at = now() WHERE id = $2";
        self.write(sql, hash, user_id).await
    }

    async fn set_locale(&self, user_id: Uuid, locale: &str) -> Result<(), RepositoryError> {
        let sql = "UPDATE users SET locale = $1 WHERE id = $2";
        self.write(sql, locale, user_id).await
    }
}
