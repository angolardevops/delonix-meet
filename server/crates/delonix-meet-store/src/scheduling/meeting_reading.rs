//! Adaptador Postgres da leitura da acta e dos convidados de uma reunião.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::meeting_reading::{Invitee, MeetingReader, Minutes, Standing};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct MinutesRow {
    title: String,
    minutes: String,
    transcript: String,
    minutes_ai_at: Option<DateTime<Utc>>,
}

fn minutes(r: MinutesRow) -> Minutes {
    Minutes {
        title: r.title,
        minutes: r.minutes,
        transcript: r.transcript,
        minutes_ai_at: r.minutes_ai_at,
    }
}

#[derive(sqlx::FromRow)]
struct InviteeRow {
    user_id: Uuid,
    username: String,
    status: String,
    decline_reason: String,
    responded_at: Option<DateTime<Utc>>,
}

pub struct PgMeetingReader {
    db: PgPool,
}

impl PgMeetingReader {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl MeetingReader for PgMeetingReader {
    async fn standing(
        &self,
        meeting_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<Standing>, DomainError> {
        let row: Option<(bool, bool)> = sqlx::query_as(
            "SELECT m.owner_id = $2,
                    EXISTS (SELECT 1 FROM meeting_invitees i
                             WHERE i.meeting_id = m.id AND i.user_id = $2)
               FROM meetings m WHERE m.id = $1",
        )
        .bind(meeting_id)
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(match row {
            Some((true, _)) => Some(Standing::Host),
            Some((false, true)) => Some(Standing::Invitee),
            _ => None,
        })
    }

    async fn minutes(&self, meeting_id: Uuid) -> Result<Option<Minutes>, DomainError> {
        let row: Option<MinutesRow> = sqlx::query_as(
            "SELECT title, minutes, transcript, minutes_ai_at FROM meetings WHERE id = $1",
        )
        .bind(meeting_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(minutes))
    }

    async fn was_in_room(&self, room_code: &str, user_id: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM room_participants rp JOIN rooms r ON r.id = rp.room_id
                             WHERE r.code = $1 AND rp.user_id = $2)",
        )
        .bind(room_code)
        .bind(user_id)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn room_minutes(&self, room_code: &str) -> Result<Option<Minutes>, DomainError> {
        let row: Option<MinutesRow> = sqlx::query_as(
            "SELECT title, minutes, transcript, minutes_ai_at FROM meetings WHERE room_code = $1
             ORDER BY started_at DESC NULLS LAST, starts_at DESC LIMIT 1",
        )
        .bind(room_code)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(minutes))
    }

    async fn invitees(
        &self,
        meeting_id: Uuid,
        only: Option<Uuid>,
    ) -> Result<Vec<Invitee>, DomainError> {
        let rows: Vec<InviteeRow> = sqlx::query_as(
            "SELECT i.user_id, u.username, i.status, i.decline_reason, i.responded_at
             FROM meeting_invitees i JOIN users u ON u.id = i.user_id
             WHERE i.meeting_id = $1 AND ($2::uuid IS NULL OR i.user_id = $2)
             ORDER BY u.username",
        )
        .bind(meeting_id)
        .bind(only)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let invitee = |r: InviteeRow| Invitee {
            user_id: r.user_id,
            username: r.username,
            status: r.status,
            decline_reason: r.decline_reason,
            responded_at: r.responded_at,
        };
        Ok(rows.into_iter().map(invitee).collect())
    }

    async fn external_invitees(
        &self,
        meeting_id: Uuid,
    ) -> Result<Vec<(String, DateTime<Utc>)>, DomainError> {
        sqlx::query_as(
            "SELECT email, created_at FROM meeting_external_invitees
              WHERE meeting_id = $1 ORDER BY email",
        )
        .bind(meeting_id)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}
