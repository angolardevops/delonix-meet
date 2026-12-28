//! Adaptador Postgres do leitor de gravações.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::recording_reader::{
    parse_segments, transcript_status, Participant, ParticipantPosition, ReaderRepository,
    Transcript,
};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgReader(pub PgPool);

type TranscriptRow = (
    String,
    Option<i16>,
    Option<String>,
    Option<f32>,
    Option<DateTime<Utc>>,
    Option<String>,
    String,
    serde_json::Value,
);

#[async_trait]
impl ReaderRepository for PgReader {
    async fn set_published(&self, recording_id: Uuid, published: bool) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE recordings
                SET visibility = CASE WHEN $2 THEN 'org' ELSE 'private' END,
                    published_at = CASE WHEN $2 THEN COALESCE(published_at, now()) END
              WHERE id = $1",
        )
        .bind(recording_id)
        .bind(published)
        .execute(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn count_view(&self, recording_id: Uuid, viewer: Uuid) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO recording_views (recording_id, user_id) VALUES ($1, $2)
             ON CONFLICT (recording_id, user_id, viewed_on) DO UPDATE SET last_at = now()",
        )
        .bind(recording_id)
        .bind(viewer)
        .execute(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn participants(
        &self,
        room_id: Uuid,
        after: Option<ParticipantPosition>,
        limit: i64,
    ) -> Result<Vec<Participant>, DomainError> {
        let rows: Vec<(Uuid, String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT p.user_id, u.username, p.joined_at
             FROM room_participants p JOIN users u ON u.id = p.user_id
             WHERE p.room_id = $1
               AND ($2::timestamptz IS NULL OR (p.joined_at, p.user_id) > ($2, $3))
             ORDER BY p.joined_at, p.user_id
             LIMIT $4",
        )
        .bind(room_id)
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1))
        .bind(limit)
        .fetch_all(&self.0)
        .await
        .map_err(DomainError::internal)?;
        let people = rows
            .into_iter()
            .map(|(user_id, username, joined_at)| Participant {
                user_id,
                username,
                joined_at,
            });
        Ok(people.collect())
    }

    async fn transcript(&self, recording_id: Uuid) -> Result<Option<Transcript>, DomainError> {
        let row: Option<TranscriptRow> = sqlx::query_as(
            "SELECT status, progress_pct, transcript_language, transcript_confidence,
                    transcribed_at, transcript_error, transcript, transcript_segments
             FROM recordings WHERE id = $1",
        )
        .bind(recording_id)
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(
            |(recording, progress, language, confidence, at, error, text, segments)| {
                let status = transcript_status(&recording, at.is_some(), error.is_some());
                Transcript {
                    status,
                    progress_pct: progress.filter(|_| status == "transcribing"),
                    language,
                    confidence,
                    transcribed_at: at,
                    error,
                    text,
                    segments: parse_segments(segments),
                }
            },
        ))
    }
}
