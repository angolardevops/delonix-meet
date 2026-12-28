//! Adaptador Postgres de arrancar uma reunião agendada.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::meeting_start::{Scheduled, ScheduledMeetings};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct ScheduledRow {
    id: Uuid,
    title: String,
    kind: String,
    starts_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    room_code: Option<String>,
}

pub struct PgScheduledMeetings {
    db: PgPool,
}

impl PgScheduledMeetings {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ScheduledMeetings for PgScheduledMeetings {
    async fn find(&self, meeting_id: Uuid) -> Result<Option<Scheduled>, DomainError> {
        // O código vem da SALA: o de uma sala já apagada não conta.
        let row: Option<ScheduledRow> = sqlx::query_as(
            "SELECT m.id, m.title, m.kind, m.starts_at, m.started_at, r.code AS room_code
               FROM meetings m LEFT JOIN rooms r ON r.code = m.room_code
              WHERE m.id = $1",
        )
        .bind(meeting_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| Scheduled {
            id: r.id,
            title: r.title,
            kind: r.kind,
            starts_at: r.starts_at,
            started_at: r.started_at,
            room_code: r.room_code,
        }))
    }

    async fn attach_room(&self, meeting_id: Uuid, room_code: &str) -> Result<(), DomainError> {
        sqlx::query("UPDATE meetings SET room_code = $1 WHERE id = $2")
            .bind(room_code)
            .bind(meeting_id)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }
}
