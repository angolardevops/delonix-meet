//! Adaptador Postgres dos recortes. A fila de composição não passa por aqui.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::{
    clip::Request,
    recording_clips::{Clip, ClipPosition, ClipRepository},
};
use sqlx::{postgres::PgRow, FromRow, PgPool, Row};
use uuid::Uuid;

pub struct PgClips(pub PgPool);

const COLUMNS: &str = "id, recording_id, created_by, kind, label, start_ms, end_ms, focus, captions_lang, status, progress, attempts, size_bytes, duration_ms, error_code, created_at, ready_at";

struct ClipRow(Clip);

impl FromRow<'_, PgRow> for ClipRow {
    fn from_row(r: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self(Clip {
            id: r.try_get("id")?,
            recording_id: r.try_get("recording_id")?,
            created_by: r.try_get("created_by")?,
            kind: r.try_get("kind")?,
            label: r.try_get("label")?,
            start_ms: r.try_get("start_ms")?,
            end_ms: r.try_get("end_ms")?,
            focus: r.try_get("focus")?,
            captions_lang: r.try_get("captions_lang")?,
            status: r.try_get("status")?,
            progress: r.try_get("progress")?,
            attempts: r.try_get("attempts")?,
            size_bytes: r.try_get("size_bytes")?,
            duration_ms: r.try_get("duration_ms")?,
            error_code: r.try_get("error_code")?,
            created_at: r.try_get("created_at")?,
            ready_at: r.try_get("ready_at")?,
        }))
    }
}

#[async_trait]
impl ClipRepository for PgClips {
    async fn request(
        &self,
        recording_id: Uuid,
        by: Uuid,
        wanted: &Request,
    ) -> Result<Clip, DomainError> {
        let row: ClipRow = sqlx::query_as(&format!(
            "INSERT INTO recording_clips
                 (recording_id, created_by, kind, label, start_ms, end_ms, focus, captions_lang)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             RETURNING {COLUMNS}"
        ))
        .bind(recording_id)
        .bind(by)
        .bind(wanted.kind.as_str())
        .bind(&wanted.label)
        .bind(wanted.start_ms)
        .bind(wanted.end_ms)
        .bind(wanted.focus.as_str())
        .bind(wanted.captions_lang.as_deref())
        .fetch_one(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.0)
    }

    async fn list(
        &self,
        recording_id: Uuid,
        after: Option<ClipPosition>,
        limit: i64,
    ) -> Result<Vec<Clip>, DomainError> {
        let rows: Vec<ClipRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM recording_clips
              WHERE recording_id = $1
                AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3))
              ORDER BY created_at DESC, id DESC
              LIMIT $4"
        ))
        .bind(recording_id)
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1))
        .bind(limit)
        .fetch_all(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    async fn find(&self, recording_id: Uuid, id: Uuid) -> Result<Option<Clip>, DomainError> {
        let row: Option<ClipRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM recording_clips WHERE id = $1 AND recording_id = $2"
        ))
        .bind(id)
        .bind(recording_id)
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| r.0))
    }

    async fn remove(&self, recording_id: Uuid, id: Uuid) -> Result<bool, DomainError> {
        let removed =
            sqlx::query("DELETE FROM recording_clips WHERE id = $1 AND recording_id = $2")
                .bind(id)
                .bind(recording_id)
                .execute(&self.0)
                .await
                .map_err(DomainError::internal)?;
        Ok(removed.rows_affected() > 0)
    }
}
