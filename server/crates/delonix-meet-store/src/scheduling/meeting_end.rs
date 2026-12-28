//! Adaptador Postgres do fim da reunião.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    integration::webhooks::Attempt,
    scheduling::{
        meeting_end::{EndedMeetings, MinutesProgress},
        meeting_event::{Audience, Moment, Subject},
    },
};
use sqlx::PgPool;
use uuid::Uuid;

use super::minutes::enqueue_mom_summary;
use crate::integration::webhooks::enqueue;

#[derive(sqlx::FromRow)]
struct SubjectRow {
    id: Uuid,
    owner_id: Uuid,
    title: String,
    kind: String,
    starts_at: DateTime<Utc>,
    duration_min: i32,
    room_code: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ProgressRow {
    has_transcript: bool,
    has_minutes: bool,
    minutes_ai_at: Option<DateTime<Utc>>,
    mom_queued_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

/// Regista o aviso a cada organização, na transacção de quem chama.
pub async fn announce(
    conn: &mut sqlx::PgConnection,
    moment: Moment,
    meeting: &Subject,
    audience: &Audience,
) -> Result<Vec<Attempt>, sqlx::Error> {
    let event = audience.event(moment, meeting);
    let mut queued = Vec::new();
    for org_id in &audience.orgs {
        queued.extend(enqueue(&mut *conn, *org_id, &event).await?);
    }
    Ok(queued)
}

pub struct PgEndedMeetings {
    db: PgPool,
}

impl PgEndedMeetings {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }

    async fn register(
        &self,
        meeting: &Subject,
        audience: &Audience,
    ) -> Result<Vec<Attempt>, sqlx::Error> {
        let mut tx = self.db.begin().await?;
        let queued = announce(&mut tx, Moment::Ended, meeting, audience).await?;
        tx.commit().await?;
        Ok(queued)
    }

    async fn requeue(&self, meeting_id: Uuid) -> Result<(), sqlx::Error> {
        let mut conn = self.db.acquire().await?;
        enqueue_mom_summary(&mut conn, meeting_id).await
    }
}

#[async_trait]
impl EndedMeetings for PgEndedMeetings {
    async fn last_started_in(&self, room_id: Uuid) -> Result<Option<Subject>, DomainError> {
        let row: Option<SubjectRow> = sqlx::query_as(
            "SELECT m.id, m.owner_id, m.title, m.kind, m.starts_at, m.duration_min, m.room_code
               FROM meetings m JOIN rooms r ON r.code = m.room_code
              WHERE r.id = $1 AND m.started_at IS NOT NULL
              ORDER BY m.started_at DESC LIMIT 1",
        )
        .bind(room_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| Subject {
            id: r.id,
            owner_id: r.owner_id,
            title: r.title,
            kind: r.kind,
            starts_at: r.starts_at,
            duration_min: r.duration_min,
            room_code: r.room_code,
        }))
    }

    async fn mark_ended(&self, meeting_id: Uuid) -> Result<(), DomainError> {
        sqlx::query("UPDATE meetings SET ended_at = now() WHERE id = $1")
            .bind(meeting_id)
            .execute(&self.db)
            .await
            .map(|_| ())
            .map_err(DomainError::internal)
    }

    async fn register_end(
        &self,
        meeting: &Subject,
        audience: &Audience,
    ) -> Result<Vec<Attempt>, DomainError> {
        self.register(meeting, audience)
            .await
            .map_err(DomainError::internal)
    }

    async fn minutes_progress(
        &self,
        meeting_id: Uuid,
    ) -> Result<Option<MinutesProgress>, DomainError> {
        let row: Option<ProgressRow> = sqlx::query_as(
            "SELECT transcript ~ '\\S' AS has_transcript, minutes ~ '\\S' AS has_minutes,
                    minutes_ai_at, mom_queued_at, created_at
               FROM meetings WHERE id = $1",
        )
        .bind(meeting_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| MinutesProgress {
            has_transcript: r.has_transcript,
            has_minutes: r.has_minutes,
            summarized_at: r.minutes_ai_at,
            queued_at: r.mom_queued_at,
            created_at: r.created_at,
        }))
    }

    async fn queue_summary(&self, meeting_id: Uuid) -> Result<(), DomainError> {
        self.requeue(meeting_id)
            .await
            .map_err(DomainError::internal)
    }
}
