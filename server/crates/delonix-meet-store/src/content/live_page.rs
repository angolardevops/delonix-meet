//! Adaptador Postgres das páginas de emissão. Só SQL e tradução.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_domain::content::live_page as rules;
use sqlx::PgPool;
use uuid::Uuid;

const COLUMNS: &str = "id, org_id, slug, title, visibility, created_by, created_at, \
                       run_id, started_at, last_seen_at, ended_at";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    org_id: Uuid,
    slug: String,
    title: String,
    visibility: String,
    created_by: Uuid,
    created_at: DateTime<Utc>,
    run_id: Option<Uuid>,
    started_at: Option<DateTime<Utc>>,
    last_seen_at: Option<DateTime<Utc>>,
    ended_at: Option<DateTime<Utc>>,
}

impl From<Row> for rules::LivePage {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            slug: r.slug,
            title: r.title,
            // Um valor que o domínio não conheça fecha, nunca abre.
            visibility: rules::Visibility::parse(&r.visibility)
                .unwrap_or(rules::Visibility::Organization),
            created_by: r.created_by,
            created_at: r.created_at,
            run_id: r.run_id,
            started_at: r.started_at,
            last_seen_at: r.last_seen_at,
            ended_at: r.ended_at,
        }
    }
}

fn boom(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

/// A condição «está no ar», igual à `LivePage::state` do domínio.
fn on_air() -> String {
    format!(
        "(run_id IS NOT NULL AND ended_at IS NULL \
          AND last_seen_at >= now() - interval '{} seconds')",
        rules::STALE_AFTER_SECS
    )
}

pub struct PgLivePages {
    db: PgPool,
}

impl PgLivePages {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl rules::LivePageRepository for PgLivePages {
    async fn list(
        &self,
        org_id: Uuid,
        created_by: Option<Uuid>,
        after: Option<rules::PageCursor>,
        limit: i64,
    ) -> Result<Vec<rules::LivePage>, rules::RepositoryError> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM live_pages
              WHERE org_id = $1
                AND ($2::uuid IS NULL OR created_by = $2)
                AND ($3::timestamptz IS NULL OR (created_at, id) > ($3, $4))
              ORDER BY created_at, id LIMIT $5"
        ))
        .bind(org_id)
        .bind(created_by)
        .bind(after.map(|c| c.at))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn create(
        &self,
        new: &rules::NewLivePage,
    ) -> Result<rules::LivePage, rules::RepositoryError> {
        sqlx::query_as::<_, Row>(&format!(
            "INSERT INTO live_pages (id, org_id, slug, title, visibility, created_by)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING {COLUMNS}"
        ))
        .bind(new.id)
        .bind(new.org_id)
        .bind(&new.slug)
        .bind(&new.title)
        .bind(new.visibility.as_str())
        .bind(new.created_by)
        .fetch_one(&self.db)
        .await
        .map(Into::into)
        .map_err(boom)
    }

    async fn get(
        &self,
        org_id: Uuid,
        id: Uuid,
    ) -> Result<Option<rules::LivePage>, rules::RepositoryError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM live_pages WHERE id = $1 AND org_id = $2"
        ))
        .bind(id)
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(Into::into))
    }

    async fn update(
        &self,
        org_id: Uuid,
        id: Uuid,
        title: Option<&str>,
        visibility: Option<rules::Visibility>,
    ) -> Result<Option<rules::LivePage>, rules::RepositoryError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "UPDATE live_pages SET title = COALESCE($3, title),
                                   visibility = COALESCE($4, visibility)
              WHERE id = $1 AND org_id = $2 RETURNING {COLUMNS}"
        ))
        .bind(id)
        .bind(org_id)
        .bind(title)
        .bind(visibility.map(rules::Visibility::as_str))
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(Into::into))
    }

    async fn delete_if_idle(&self, org_id: Uuid, id: Uuid) -> Result<bool, rules::RepositoryError> {
        let done = sqlx::query(&format!(
            "DELETE FROM live_pages WHERE id = $1 AND org_id = $2 AND NOT {}",
            on_air()
        ))
        .bind(id)
        .bind(org_id)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(done.rows_affected() > 0)
    }

    async fn by_slug(&self, slug: &str) -> Result<Option<rules::LivePage>, rules::RepositoryError> {
        let row: Option<Row> =
            sqlx::query_as(&format!("SELECT {COLUMNS} FROM live_pages WHERE slug = $1"))
                .bind(slug)
                .fetch_optional(&self.db)
                .await
                .map_err(boom)?;
        Ok(row.map(Into::into))
    }

    async fn by_id(&self, id: Uuid) -> Result<Option<rules::LivePage>, rules::RepositoryError> {
        let row: Option<Row> =
            sqlx::query_as(&format!("SELECT {COLUMNS} FROM live_pages WHERE id = $1"))
                .bind(id)
                .fetch_optional(&self.db)
                .await
                .map_err(boom)?;
        Ok(row.map(Into::into))
    }

    async fn begin_run(
        &self,
        org_id: Uuid,
        id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<rules::LivePage>, rules::RepositoryError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "UPDATE live_pages SET run_id = $3, started_at = now(), last_seen_at = now(),
                                   ended_at = NULL
              WHERE id = $1 AND org_id = $2 AND NOT {} RETURNING {COLUMNS}",
            on_air()
        ))
        .bind(id)
        .bind(org_id)
        .bind(run_id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(Into::into))
    }

    async fn touch_run(&self, id: Uuid, run_id: Uuid) -> Result<(), rules::RepositoryError> {
        sqlx::query(
            "UPDATE live_pages SET last_seen_at = now()
              WHERE id = $1 AND run_id = $2 AND ended_at IS NULL",
        )
        .bind(id)
        .bind(run_id)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(boom)
    }

    async fn end_run(&self, id: Uuid, run_id: Uuid) -> Result<(), rules::RepositoryError> {
        sqlx::query(
            "UPDATE live_pages SET ended_at = now()
              WHERE id = $1 AND run_id = $2 AND ended_at IS NULL",
        )
        .bind(id)
        .bind(run_id)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(boom)
    }

    async fn live_runs(&self, runs: &[Uuid]) -> Result<Vec<Uuid>, rules::RepositoryError> {
        sqlx::query_scalar(&format!(
            "SELECT run_id FROM live_pages WHERE run_id = ANY($1) AND {}",
            on_air()
        ))
        .bind(runs)
        .fetch_all(&self.db)
        .await
        .map_err(boom)
    }
}
