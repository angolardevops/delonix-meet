//! Adaptador Postgres das chaves de acesso (`user_passkeys`,
//! `webauthn_ceremonies`).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_domain::identity::passkeys as rules;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct PasskeyRow {
    id: Uuid,
    name: String,
    created_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
}

impl From<PasskeyRow> for rules::Passkey {
    fn from(r: PasskeyRow) -> Self {
        Self {
            id: r.id,
            name: r.name,
            created_at: r.created_at,
            last_used_at: r.last_used_at,
        }
    }
}

fn boom(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

pub struct PgPasskeys {
    db: PgPool,
}

impl PgPasskeys {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl rules::PasskeyRepository for PgPasskeys {
    async fn list(&self, user_id: Uuid) -> Result<Vec<rules::Passkey>, rules::RepositoryError> {
        let rows: Vec<PasskeyRow> = sqlx::query_as(
            "SELECT id, name, created_at, last_used_at FROM user_passkeys
              WHERE user_id = $1 ORDER BY created_at, id LIMIT $2",
        )
        .bind(user_id)
        .bind(rules::MAX_PASSKEYS)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn find(
        &self,
        user_id: Uuid,
        id: Uuid,
    ) -> Result<Option<rules::Passkey>, rules::RepositoryError> {
        let row: Option<PasskeyRow> = sqlx::query_as(
            "SELECT id, name, created_at, last_used_at FROM user_passkeys
              WHERE id = $1 AND user_id = $2",
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(Into::into))
    }

    async fn credentials(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<rules::StoredCredential>, rules::RepositoryError> {
        let rows: Vec<(Uuid, Value)> = sqlx::query_as(
            "SELECT id, credential FROM user_passkeys WHERE user_id = $1 ORDER BY created_at",
        )
        .bind(user_id)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        Ok(rows
            .into_iter()
            .map(|(id, credential)| rules::StoredCredential { id, credential })
            .collect())
    }

    async fn account_label(
        &self,
        user_id: Uuid,
    ) -> Result<Option<rules::AccountLabel>, rules::RepositoryError> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT email, COALESCE(display_name, username) FROM users WHERE id = $1",
        )
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(|(email, name)| rules::AccountLabel { email, name }))
    }

    async fn insert(&self, new: &rules::NewPasskey) -> Result<rules::Passkey, rules::InsertError> {
        let row: Result<PasskeyRow, sqlx::Error> = sqlx::query_as(
            "INSERT INTO user_passkeys (user_id, credential_id, credential, name)
             VALUES ($1, $2, $3, $4)
             RETURNING id, name, created_at, last_used_at",
        )
        .bind(new.user_id)
        .bind(&new.credential_id)
        .bind(&new.credential)
        .bind(&new.name)
        .fetch_one(&self.db)
        .await;
        match row {
            Ok(row) => Ok(row.into()),
            Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
                Err(rules::InsertError::AlreadyRegistered)
            }
            Err(e) => Err(boom(e).into()),
        }
    }

    async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<(), rules::RepositoryError> {
        sqlx::query("DELETE FROM user_passkeys WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user_id)
            .execute(&self.db)
            .await
            .map_err(boom)?;
        Ok(())
    }

    async fn record_use(
        &self,
        user_id: Uuid,
        credential: &rules::StoredCredential,
    ) -> Result<(), rules::RepositoryError> {
        sqlx::query(
            "UPDATE user_passkeys SET credential = $3, last_used_at = now()
              WHERE id = $1 AND user_id = $2",
        )
        .bind(credential.id)
        .bind(user_id)
        .bind(&credential.credential)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(())
    }

    async fn save_ceremony(
        &self,
        user_id: Uuid,
        kind: rules::CeremonyKind,
        state: Value,
    ) -> Result<(Uuid, DateTime<Utc>), rules::RepositoryError> {
        sqlx::query_as(
            "INSERT INTO webauthn_ceremonies (user_id, kind, state, expires_at)
             VALUES ($1, $2, $3, now() + make_interval(secs => $4))
             RETURNING id, expires_at",
        )
        .bind(user_id)
        .bind(kind.as_str())
        .bind(state)
        .bind(rules::CEREMONY_TTL_SECS as f64)
        .fetch_one(&self.db)
        .await
        .map_err(boom)
    }

    async fn take_ceremony(
        &self,
        id: Uuid,
        user_id: Uuid,
        kind: rules::CeremonyKind,
    ) -> Result<Option<Value>, rules::RepositoryError> {
        sqlx::query_scalar(
            "DELETE FROM webauthn_ceremonies
              WHERE id = $1 AND user_id = $2 AND kind = $3 AND expires_at > now()
              RETURNING state",
        )
        .bind(id)
        .bind(user_id)
        .bind(kind.as_str())
        .fetch_optional(&self.db)
        .await
        .map_err(boom)
    }
}
