//! Adaptador Postgres de abrir uma gravação por um link público.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::recording_public_link::{LinkedRecording, LinkedRecordings};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct LinkedRow {
    recording_id: Uuid,
    password_hash: Option<String>,
    expires_at: Option<DateTime<Utc>>,
    filename: String,
    size_bytes: i64,
    created_at: DateTime<Utc>,
    status: String,
}

pub struct PgLinkedRecordings {
    db: PgPool,
}

impl PgLinkedRecordings {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl LinkedRecordings for PgLinkedRecordings {
    async fn find(&self, token: &str) -> Result<Option<LinkedRecording>, DomainError> {
        let row: Option<LinkedRow> = sqlx::query_as(
            "SELECT l.recording_id, l.password_hash, l.expires_at,
                    r.filename, r.size_bytes, r.created_at, r.status
               FROM recording_share_links l JOIN recordings r ON r.id = l.recording_id
              WHERE l.token = $1",
        )
        .bind(token)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| LinkedRecording {
            recording_id: r.recording_id,
            password_hash: r.password_hash,
            expires_at: r.expires_at,
            filename: r.filename,
            size_bytes: r.size_bytes,
            created_at: r.created_at,
            status: r.status,
        }))
    }
}
