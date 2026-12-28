//! Adaptador Postgres das legendas.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::recording_captions::{
    Caption, CaptionRepository, Generated, STALE_GENERATING_MINUTES,
};
use sqlx::{postgres::PgRow, FromRow, PgPool, Row};
use uuid::Uuid;

pub struct PgCaptions(pub PgPool);

const COLUMNS: &str =
    "recording_id, lang, source, status, progress_pct, error, created_at, updated_at, published_at";

struct CaptionRow(Caption);

impl FromRow<'_, PgRow> for CaptionRow {
    fn from_row(r: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self(Caption {
            recording_id: r.try_get("recording_id")?,
            lang: r.try_get("lang")?,
            source: r.try_get("source")?,
            status: r.try_get("status")?,
            progress_pct: r.try_get("progress_pct")?,
            error: r.try_get("error")?,
            created_at: r.try_get("created_at")?,
            updated_at: r.try_get("updated_at")?,
            published_at: r.try_get("published_at")?,
        }))
    }
}

fn status_of(publish: bool) -> &'static str {
    if publish {
        "published"
    } else {
        "draft"
    }
}

#[async_trait]
impl CaptionRepository for PgCaptions {
    async fn list(
        &self,
        recording_id: Uuid,
        only_published: bool,
    ) -> Result<Vec<Caption>, DomainError> {
        let rows: Vec<CaptionRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM recording_captions
              WHERE recording_id = $1 AND (NOT $2 OR status = 'published') ORDER BY lang"
        ))
        .bind(recording_id)
        .bind(only_published)
        .fetch_all(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    async fn find(&self, recording_id: Uuid, lang: &str) -> Result<Option<Caption>, DomainError> {
        let row: Option<CaptionRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM recording_captions WHERE recording_id = $1 AND lang = $2"
        ))
        .bind(recording_id)
        .bind(lang)
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| r.0))
    }

    async fn content(&self, recording_id: Uuid, lang: &str) -> Result<Option<String>, DomainError> {
        sqlx::query_scalar(
            "SELECT vtt FROM recording_captions WHERE recording_id = $1 AND lang = $2",
        )
        .bind(recording_id)
        .bind(lang)
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)
    }

    async fn put(
        &self,
        recording_id: Uuid,
        lang: &str,
        vtt: &str,
        publish: bool,
        by: Uuid,
    ) -> Result<Caption, DomainError> {
        let row: CaptionRow = sqlx::query_as(&format!(
            "INSERT INTO recording_captions (recording_id, lang, vtt, source, status, updated_by, published_at)
             VALUES ($1, $2, $3, 'upload', $4, $5, CASE WHEN $4 = 'published' THEN now() END)
             ON CONFLICT (recording_id, lang) DO UPDATE SET
                 vtt = EXCLUDED.vtt, source = 'upload', status = EXCLUDED.status,
                 progress_pct = NULL, error = NULL, updated_by = EXCLUDED.updated_by,
                 updated_at = now(), published_at = EXCLUDED.published_at
             RETURNING {COLUMNS}"
        ))
        .bind(recording_id)
        .bind(lang)
        .bind(vtt)
        .bind(status_of(publish))
        .bind(by)
        .fetch_one(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.0)
    }

    async fn set_published(
        &self,
        recording_id: Uuid,
        lang: &str,
        publish: bool,
        by: Uuid,
    ) -> Result<Option<Caption>, DomainError> {
        let row: Option<CaptionRow> = sqlx::query_as(&format!(
            "UPDATE recording_captions SET status = $3, updated_by = $4, updated_at = now(),
                    published_at = CASE WHEN $3 = 'published' THEN COALESCE(published_at, now()) END
              WHERE recording_id = $1 AND lang = $2 RETURNING {COLUMNS}"
        ))
        .bind(recording_id)
        .bind(lang)
        .bind(status_of(publish))
        .bind(by)
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| r.0))
    }

    async fn remove(&self, recording_id: Uuid, lang: &str) -> Result<bool, DomainError> {
        let removed =
            sqlx::query("DELETE FROM recording_captions WHERE recording_id = $1 AND lang = $2")
                .bind(recording_id)
                .bind(lang)
                .execute(&self.0)
                .await
                .map_err(DomainError::internal)?;
        Ok(removed.rows_affected() > 0)
    }

    async fn is_generating(&self, recording_id: Uuid, lang: &str) -> Result<bool, DomainError> {
        let alive: Option<bool> = sqlx::query_scalar(
            "SELECT updated_at > now() - make_interval(mins => $3) FROM recording_captions
              WHERE recording_id = $1 AND lang = $2 AND status = 'generating'",
        )
        .bind(recording_id)
        .bind(lang)
        .bind(STALE_GENERATING_MINUTES)
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(alive == Some(true))
    }

    async fn start(
        &self,
        recording_id: Uuid,
        lang: &str,
        how: Generated<'_>,
        by: Uuid,
    ) -> Result<Caption, DomainError> {
        let (vtt, source, status) = match how {
            Generated::Transcript(vtt) => (vtt, "transcript", "draft"),
            Generated::Translation => ("", "translation", "generating"),
        };
        let row: CaptionRow = sqlx::query_as(&format!(
            "INSERT INTO recording_captions (recording_id, lang, vtt, source, status, progress_pct, updated_by)
             VALUES ($1, $2, $3, $4, $5, CASE WHEN $5 = 'generating' THEN 0 END, $6)
             ON CONFLICT (recording_id, lang) DO UPDATE SET
                 vtt = EXCLUDED.vtt, source = EXCLUDED.source, status = EXCLUDED.status,
                 progress_pct = EXCLUDED.progress_pct, error = NULL,
                 updated_by = EXCLUDED.updated_by, updated_at = now(), published_at = NULL
             RETURNING {COLUMNS}"
        ))
        .bind(recording_id)
        .bind(lang)
        .bind(vtt)
        .bind(source)
        .bind(status)
        .bind(by)
        .fetch_one(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.0)
    }

    async fn progress(&self, recording_id: Uuid, lang: &str, pct: i16) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE recording_captions SET progress_pct = $3, updated_at = now()
              WHERE recording_id = $1 AND lang = $2 AND status = 'generating'",
        )
        .bind(recording_id)
        .bind(lang)
        .bind(pct)
        .execute(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn fail(&self, recording_id: Uuid, lang: &str, error: &str) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE recording_captions SET status = 'failed', progress_pct = NULL,
                    error = $3, updated_at = now()
              WHERE recording_id = $1 AND lang = $2",
        )
        .bind(recording_id)
        .bind(lang)
        .bind(error)
        .execute(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn finish(&self, recording_id: Uuid, lang: &str, vtt: &str) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE recording_captions SET vtt = $3, status = 'draft', progress_pct = NULL,
                    updated_at = now()
              WHERE recording_id = $1 AND lang = $2 AND status = 'generating'",
        )
        .bind(recording_id)
        .bind(lang)
        .bind(vtt)
        .execute(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }
}
