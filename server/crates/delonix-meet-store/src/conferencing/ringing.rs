//! Adaptador Postgres do toque.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::ringing::{
    MissedCallEntry, RingCall, RingRepository, StartingMeeting,
};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgRinging {
    pub db: PgPool,
}

type StartingRow = (Uuid, String, String, String, Uuid, String);
type MissedRow = (Uuid, String, Uuid, String, String, DateTime<Utc>);

#[async_trait]
impl RingRepository for PgRinging {
    async fn room_id(&self, code: &str) -> Result<Option<Uuid>, DomainError> {
        sqlx::query_scalar("SELECT id FROM rooms WHERE code = $1")
            .bind(code)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn invitees(&self, meeting: Uuid) -> Result<Vec<Uuid>, DomainError> {
        sqlx::query_scalar(
            "SELECT user_id FROM meeting_invitees WHERE meeting_id = $1 AND status <> 'declined'",
        )
        .bind(meeting)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn starting(&self) -> Result<Vec<StartingMeeting>, DomainError> {
        let rows: Vec<StartingRow> = sqlx::query_as(
            "SELECT m.id, m.title, m.kind, m.room_code, m.owner_id, u.username
               FROM meetings m JOIN users u ON u.id = m.owner_id
              WHERE m.starts_at >= now() AND m.starts_at < now() + interval '1 minute'
                AND m.room_code IS NOT NULL",
        )
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let meeting = |(id, title, kind, room_code, owner_id, owner_name)| StartingMeeting {
            id,
            title,
            kind,
            room_code,
            owner_id,
            owner_name,
        };
        Ok(rows.into_iter().map(meeting).collect())
    }

    async fn username(&self, user: Uuid) -> Result<Option<String>, DomainError> {
        sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
            .bind(user)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn record_missed(&self, user: Uuid, call: &RingCall) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO missed_calls (user_id, room_code, caller_id, caller_name, kind)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(user)
        .bind(&call.room_code)
        .bind(call.caller)
        .bind(&call.caller_name)
        .bind(&call.kind)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn missed(&self, user: Uuid) -> Result<Vec<MissedCallEntry>, DomainError> {
        let rows: Vec<MissedRow> = sqlx::query_as(
            "SELECT id, room_code, caller_id, caller_name, kind, created_at
               FROM missed_calls WHERE user_id = $1 AND NOT seen
              ORDER BY created_at DESC LIMIT 50",
        )
        .bind(user)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let call = |(id, room_code, caller_id, caller_name, kind, created_at)| MissedCallEntry {
            id,
            room_code,
            caller_id,
            caller_name,
            kind,
            created_at,
        };
        Ok(rows.into_iter().map(call).collect())
    }

    async fn acknowledge(&self, user: Uuid) -> Result<u64, DomainError> {
        let done =
            sqlx::query("UPDATE missed_calls SET seen = TRUE WHERE user_id = $1 AND NOT seen")
                .bind(user)
                .execute(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(done.rows_affected())
    }
}
