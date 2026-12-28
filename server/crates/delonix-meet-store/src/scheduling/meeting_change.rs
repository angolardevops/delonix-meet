//! Adaptador Postgres de remarcar e de cancelar uma reunião.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::meeting_change::{MeetingChangeRepository, Schedule};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgMeetingChanges {
    db: PgPool,
}

impl PgMeetingChanges {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl MeetingChangeRepository for PgMeetingChanges {
    async fn schedule(&self, meeting_id: Uuid) -> Result<Option<Schedule>, DomainError> {
        let row: Option<(DateTime<Utc>, bool, bool)> = sqlx::query_as(
            "SELECT starts_at, started_at IS NOT NULL,
                    recurrence_freq IS NOT NULL OR recurrence_parent_id IS NOT NULL
               FROM meetings WHERE id = $1",
        )
        .bind(meeting_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(starts_at, started, recurring)| Schedule {
            starts_at,
            started,
            recurring,
        }))
    }

    async fn move_to(
        &self,
        meeting_id: Uuid,
        starts_at: DateTime<Utc>,
        duration_min: Option<i32>,
    ) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE meetings
                SET starts_at = $2,
                    duration_min = COALESCE($3, duration_min),
                    sequence = sequence + 1,
                    sms_reminder_done_at = NULL
              WHERE id = $1",
        )
        .bind(meeting_id)
        .bind(starts_at)
        .bind(duration_min)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn delete(&self, meeting_id: Uuid, host_id: Uuid) -> Result<bool, DomainError> {
        let deleted = sqlx::query("DELETE FROM meetings WHERE id = $1 AND owner_id = $2")
            .bind(meeting_id)
            .bind(host_id)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(deleted.rows_affected() > 0)
    }
}
