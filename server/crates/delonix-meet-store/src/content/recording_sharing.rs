//! Adaptador Postgres de mostrar uma gravação a outrem.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::recording_sharing::{
    NewLink, Person, PublicLink, SharingRepository,
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct PersonRow {
    id: Uuid,
    email: String,
    username: String,
    created_at: DateTime<Utc>,
    locale: String,
}

impl From<PersonRow> for Person {
    fn from(r: PersonRow) -> Self {
        Self {
            id: r.id,
            email: r.email,
            username: r.username,
            created_at: r.created_at,
            locale: r.locale,
        }
    }
}

#[derive(sqlx::FromRow)]
struct LinkRow {
    id: Uuid,
    recording_id: Uuid,
    token: String,
    expires_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

impl From<LinkRow> for PublicLink {
    fn from(r: LinkRow) -> Self {
        Self {
            id: r.id,
            recording_id: r.recording_id,
            token: r.token,
            expires_at: r.expires_at,
            created_at: r.created_at,
        }
    }
}

const PERSON: &str = "u.id, u.email, u.username, u.created_at, COALESCE(u.locale, 'pt') AS locale";

pub struct PgSharing {
    db: PgPool,
}

impl PgSharing {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl SharingRepository for PgSharing {
    async fn person(&self, user_id: Uuid) -> Result<Option<Person>, DomainError> {
        let row: Option<PersonRow> =
            sqlx::query_as(&format!("SELECT {PERSON} FROM users u WHERE u.id = $1"))
                .bind(user_id)
                .fetch_optional(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn shared_with(&self, recording_id: Uuid) -> Result<Vec<Person>, DomainError> {
        let rows: Vec<PersonRow> = sqlx::query_as(&format!(
            "SELECT {PERSON} FROM recording_shares s JOIN users u ON u.id = s.user_id
              WHERE s.recording_id = $1 ORDER BY u.username"
        ))
        .bind(recording_id)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn share(&self, recording_id: Uuid, with: Uuid, by: Uuid) -> Result<bool, DomainError> {
        let done = sqlx::query(
            "INSERT INTO recording_shares (recording_id, user_id, shared_by) VALUES ($1, $2, $3)
             ON CONFLICT (recording_id, user_id) DO NOTHING",
        )
        .bind(recording_id)
        .bind(with)
        .bind(by)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(done.rows_affected() > 0)
    }

    async fn unshare(&self, recording_id: Uuid, with: Uuid) -> Result<bool, DomainError> {
        let done =
            sqlx::query("DELETE FROM recording_shares WHERE recording_id = $1 AND user_id = $2")
                .bind(recording_id)
                .bind(with)
                .execute(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(done.rows_affected() > 0)
    }

    async fn link(&self, recording_id: Uuid) -> Result<Option<PublicLink>, DomainError> {
        let row: Option<LinkRow> = sqlx::query_as(
            "SELECT id, recording_id, token, expires_at, created_at
               FROM recording_share_links WHERE recording_id = $1",
        )
        .bind(recording_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn replace_link(&self, new: &NewLink) -> Result<PublicLink, DomainError> {
        let row: LinkRow = sqlx::query_as(
            "INSERT INTO recording_share_links (recording_id, token, password_hash, expires_at, created_by)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (recording_id) DO UPDATE
               SET token = EXCLUDED.token,
                   password_hash = EXCLUDED.password_hash,
                   expires_at = EXCLUDED.expires_at,
                   created_by = EXCLUDED.created_by,
                   created_at = now()
             RETURNING id, recording_id, token, expires_at, created_at",
        )
        .bind(new.recording_id)
        .bind(&new.token)
        .bind(&new.password_hash)
        .bind(new.expires_at)
        .bind(new.created_by)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.into())
    }

    async fn revoke_link(&self, recording_id: Uuid) -> Result<bool, DomainError> {
        let done = sqlx::query("DELETE FROM recording_share_links WHERE recording_id = $1")
            .bind(recording_id)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(done.rows_affected() > 0)
    }
}
