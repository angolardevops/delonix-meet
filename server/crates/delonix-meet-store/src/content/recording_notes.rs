//! Adaptadores Postgres dos capítulos e dos comentários de uma gravação.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::recording_chapters::{taken_instant, ChapterEditing};
use delonix_meet_domain::content::{
    recording::MAX_CHAPTERS,
    recording_notes::{
        Chapter, ChapterRepository, Comment, CommentPosition, CommentRepository, NO_TIMESTAMP_KEY,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct ChapterRow {
    id: Uuid,
    recording_id: Uuid,
    t_ms: i64,
    title: String,
    source: String,
    created_by: Option<Uuid>,
    created_at: DateTime<Utc>,
}

impl From<ChapterRow> for Chapter {
    fn from(r: ChapterRow) -> Self {
        Self {
            id: r.id,
            recording_id: r.recording_id,
            t_ms: r.t_ms,
            title: r.title,
            source: r.source,
            created_by: r.created_by,
            created_at: r.created_at,
        }
    }
}

const CHAPTER_COLUMNS: &str = "id, recording_id, t_ms, title, source, created_by, created_at";

pub struct PgChapters {
    db: PgPool,
}

impl PgChapters {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

/// Dois capítulos no mesmo instante é engano de quem pede, não avaria.
fn taken_or_internal(e: sqlx::Error) -> DomainError {
    match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => taken_instant(),
        _ => DomainError::internal(e),
    }
}

#[async_trait]
impl ChapterEditing for PgChapters {
    async fn all(&self, recording_id: Uuid) -> Result<Vec<Chapter>, DomainError> {
        let rows: Vec<ChapterRow> = sqlx::query_as(&format!(
            "SELECT {CHAPTER_COLUMNS} FROM recording_chapters WHERE recording_id = $1 ORDER BY t_ms"
        ))
        .bind(recording_id)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn correct(
        &self,
        recording_id: Uuid,
        id: Uuid,
        t_ms: Option<i64>,
        title: Option<&str>,
    ) -> Result<Option<Chapter>, DomainError> {
        // `manual` só quando algo mudou de facto: um PATCH sem campos (resave da
        // UI, retry) não pode converter em silêncio um capítulo automático,
        // tirando-o para sempre da geração futura (R232).
        let row: Option<ChapterRow> = sqlx::query_as(&format!(
            "UPDATE recording_chapters SET t_ms = COALESCE($3, t_ms), title = COALESCE($4, title),
                    source = CASE WHEN $3 IS NOT NULL OR $4 IS NOT NULL
                                  THEN 'manual' ELSE source END
              WHERE recording_id = $1 AND id = $2 RETURNING {CHAPTER_COLUMNS}"
        ))
        .bind(recording_id)
        .bind(id)
        .bind(t_ms)
        .bind(title)
        .fetch_optional(&self.db)
        .await
        .map_err(taken_or_internal)?;
        Ok(row.map(Into::into))
    }

    async fn exists(&self, recording_id: Uuid, id: Uuid) -> Result<bool, DomainError> {
        Ok(ChapterRepository::find(self, recording_id, id)
            .await?
            .is_some())
    }
}

#[async_trait]
impl ChapterRepository for PgChapters {
    async fn list(
        &self,
        recording_id: Uuid,
        after: Option<(i64, Uuid)>,
        limit: i64,
    ) -> Result<Vec<Chapter>, DomainError> {
        let rows: Vec<ChapterRow> = sqlx::query_as(&format!(
            "SELECT {CHAPTER_COLUMNS} FROM recording_chapters
              WHERE recording_id = $1
                AND ($2::bigint IS NULL OR (t_ms, id) > ($2, $3))
              ORDER BY t_ms, id
              LIMIT $4"
        ))
        .bind(recording_id)
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn find(&self, recording_id: Uuid, id: Uuid) -> Result<Option<Chapter>, DomainError> {
        let row: Option<ChapterRow> = sqlx::query_as(&format!(
            "SELECT {CHAPTER_COLUMNS} FROM recording_chapters WHERE id = $1 AND recording_id = $2"
        ))
        .bind(id)
        .bind(recording_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn add(
        &self,
        recording_id: Uuid,
        t_ms: i64,
        title: &str,
        author: Uuid,
    ) -> Result<Option<Chapter>, DomainError> {
        // O tecto e a inserção numa só instrução.
        let row: Option<ChapterRow> = sqlx::query_as(&format!(
            "INSERT INTO recording_chapters (recording_id, t_ms, title, source, created_by)
             SELECT $1, $2, $3, 'manual', $4
              WHERE (SELECT COUNT(*) FROM recording_chapters WHERE recording_id = $1) < $5
             RETURNING {CHAPTER_COLUMNS}"
        ))
        .bind(recording_id)
        .bind(t_ms)
        .bind(title)
        .bind(author)
        .bind(MAX_CHAPTERS)
        .fetch_optional(&self.db)
        .await
        .map_err(taken_or_internal)?;
        Ok(row.map(Into::into))
    }

    async fn remove(&self, recording_id: Uuid, id: Uuid) -> Result<bool, DomainError> {
        let done =
            sqlx::query("DELETE FROM recording_chapters WHERE id = $1 AND recording_id = $2")
                .bind(id)
                .bind(recording_id)
                .execute(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(done.rows_affected() > 0)
    }
}

#[derive(sqlx::FromRow)]
struct CommentRow {
    id: Uuid,
    recording_id: Uuid,
    t_ms: Option<i64>,
    body: String,
    user_id: Uuid,
    username: String,
    created_at: DateTime<Utc>,
    edited_at: Option<DateTime<Utc>>,
}

impl From<CommentRow> for Comment {
    fn from(r: CommentRow) -> Self {
        Self {
            id: r.id,
            recording_id: r.recording_id,
            t_ms: r.t_ms,
            body: r.body,
            user_id: r.user_id,
            username: r.username,
            created_at: r.created_at,
            edited_at: r.edited_at,
        }
    }
}

/// Comentários vivos (os apagados nunca saem), com o nome do autor.
const COMMENT_SELECT: &str = "SELECT c.id, c.recording_id, c.t_ms, c.body, c.user_id,
        u.username, c.created_at, c.edited_at
   FROM recording_comments c JOIN users u ON u.id = c.user_id
  WHERE c.deleted_at IS NULL";

pub struct PgComments {
    db: PgPool,
}

impl PgComments {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl CommentRepository for PgComments {
    async fn list(
        &self,
        recording_id: Uuid,
        after: Option<CommentPosition>,
        limit: i64,
    ) -> Result<Vec<Comment>, DomainError> {
        let rows: Vec<CommentRow> = sqlx::query_as(&format!(
            "{COMMENT_SELECT}
                AND c.recording_id = $1
                AND ($2::bigint IS NULL
                     OR (COALESCE(c.t_ms, {NO_TIMESTAMP_KEY}), c.created_at, c.id) > ($2, $3, $4))
              ORDER BY COALESCE(c.t_ms, {NO_TIMESTAMP_KEY}), c.created_at, c.id
              LIMIT $5"
        ))
        .bind(recording_id)
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1))
        .bind(after.map(|a| a.2).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn find(&self, recording_id: Uuid, id: Uuid) -> Result<Option<Comment>, DomainError> {
        let row: Option<CommentRow> = sqlx::query_as(&format!(
            "{COMMENT_SELECT} AND c.id = $1 AND c.recording_id = $2"
        ))
        .bind(id)
        .bind(recording_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn add(
        &self,
        recording_id: Uuid,
        t_ms: Option<i64>,
        body: &str,
        author: Uuid,
    ) -> Result<Uuid, DomainError> {
        sqlx::query_scalar(
            "INSERT INTO recording_comments (recording_id, t_ms, body, user_id)
             VALUES ($1, $2, $3, $4) RETURNING id",
        )
        .bind(recording_id)
        .bind(t_ms)
        .bind(body)
        .bind(author)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn edit(
        &self,
        recording_id: Uuid,
        id: Uuid,
        body: Option<&str>,
        t_ms: Option<i64>,
    ) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE recording_comments
                SET body = COALESCE($3, body), t_ms = COALESCE($4, t_ms), edited_at = now()
              WHERE id = $1 AND recording_id = $2 AND deleted_at IS NULL",
        )
        .bind(id)
        .bind(recording_id)
        .bind(body)
        .bind(t_ms)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn remove(&self, recording_id: Uuid, id: Uuid) -> Result<bool, DomainError> {
        let done = sqlx::query(
            "UPDATE recording_comments SET deleted_at = now()
              WHERE id = $1 AND recording_id = $2 AND deleted_at IS NULL",
        )
        .bind(id)
        .bind(recording_id)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(done.rows_affected() > 0)
    }
}
