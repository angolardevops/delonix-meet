//! Adaptador Postgres de «Os meus dados»: os pedidos e a sua fila.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{
    jobs::{Failure, Queue},
    DomainError,
};
use delonix_meet_domain::identity::data_export::{
    Export, ExportQueue, ExportRepository, Job, OwnAction, OwnRecording, Recent, FILE_TTL_HOURS,
    LEASE_SECS, MAX_ACTIVITY_ROWS, RETRY,
};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

const COLUMNS: &str =
    "id, status, error, size_bytes, summary, created_at, completed_at, expires_at";

const GAVE_UP: &str = "não foi possível gerar a exportação; peça outra";

/// `tenant_column: None` de propósito: uma exportação é de uma PESSOA e há um
/// índice único que garante um só pedido activo por pessoa
/// (`data_exports_one_active_uidx`, migração 0080) — ninguém enche a fila.
const QUEUE: Queue = Queue {
    name: "data_export",
    table: "data_exports",
    id_column: "id",
    ready_when: "status = 'queued' AND (next_attempt_at IS NULL OR next_attempt_at <= now()) \
                 AND attempts < {max_attempts}",
    claim_set: "status = 'running', started_at = now(), attempts = attempts + 1",
    returning: "id, user_id",
    order_by: "created_at",
    tenant_column: None,
    batch: 1,
};

#[derive(sqlx::FromRow)]
struct ExportRow {
    id: Uuid,
    status: String,
    error: Option<String>,
    size_bytes: Option<i64>,
    summary: Value,
    created_at: DateTime<Utc>,
    completed_at: Option<DateTime<Utc>>,
    expires_at: Option<DateTime<Utc>>,
}

impl From<ExportRow> for Export {
    fn from(r: ExportRow) -> Self {
        Self {
            id: r.id,
            status: r.status,
            error: r.error,
            size_bytes: r.size_bytes,
            summary: r.summary,
            created_at: r.created_at,
            completed_at: r.completed_at,
            expires_at: r.expires_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct JobRow {
    id: Uuid,
    user_id: Uuid,
}

#[derive(sqlx::FromRow)]
struct RecordingRow {
    id: Uuid,
    filename: String,
    size_bytes: i64,
    status: String,
    created_at: DateTime<Utc>,
    transcript: String,
}

pub struct PgDataExports {
    db: PgPool,
}

impl PgDataExports {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }

    async fn close_attempt(&self, id: Uuid) -> Result<(), sqlx::Error> {
        let attempts: Option<i32> =
            sqlx::query_scalar("SELECT attempts FROM data_exports WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.db)
                .await?;
        let Some(attempts) = attempts else {
            return Ok(());
        };
        // Sempre transitória: o que falha é a base ou o disco, nunca o pedido.
        // O tecto de tentativas é que impede a insistência eterna.
        if !RETRY.should_retry(Failure::Transient, attempts) {
            sqlx::query(
                "UPDATE data_exports SET status = 'failed', completed_at = now(), error = $2
                  WHERE id = $1",
            )
            .bind(id)
            .bind(GAVE_UP)
            .execute(&self.db)
            .await?;
            return Ok(());
        }
        let wait = RETRY.delay_after(attempts).unwrap_or_default().as_secs() as f64;
        let (lo, hi) = RETRY.jitter_range();
        // Os `::float8` são obrigatórios: sem eles o Postgres não infere o tipo
        // dos parâmetros dentro da aritmética do `random()`.
        sqlx::query(
            "UPDATE data_exports
                SET status = 'queued', started_at = NULL,
                    next_attempt_at = now() + make_interval(
                        secs => $2::float8 * ($3::float8 + random() * $4::float8))
              WHERE id = $1 AND status = 'running'",
        )
        .bind(id)
        .bind(wait)
        .bind(lo)
        .bind(hi - lo)
        .execute(&self.db)
        .await
        .map(|_| ())
    }
}

#[async_trait]
impl ExportRepository for PgDataExports {
    async fn recent(&self, user_id: Uuid) -> Result<Recent, DomainError> {
        let (active, last_24h, oldest) = sqlx::query_as(
            "SELECT COUNT(*) FILTER (WHERE status IN ('queued', 'running')),
                    COUNT(*) FILTER (WHERE created_at > now() - interval '24 hours'),
                    MIN(created_at) FILTER (WHERE created_at > now() - interval '24 hours')
               FROM data_exports WHERE user_id = $1",
        )
        .bind(user_id)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(Recent {
            active,
            last_24h,
            oldest,
        })
    }

    async fn request(&self, user_id: Uuid) -> Result<Export, DomainError> {
        sqlx::query_as::<_, ExportRow>(&format!(
            "INSERT INTO data_exports (user_id) VALUES ($1) RETURNING {COLUMNS}"
        ))
        .bind(user_id)
        .fetch_one(&self.db)
        .await
        .map(Into::into)
        .map_err(|e| match &e {
            sqlx::Error::Database(db) if db.is_unique_violation() => DomainError::conflict(
                "data_export.already_running",
                "já há uma exportação em curso: espere que termine",
            ),
            _ => DomainError::internal(e),
        })
    }

    async fn list(
        &self,
        user_id: Uuid,
        before: Option<(DateTime<Utc>, Uuid)>,
        limit: i64,
    ) -> Result<Vec<Export>, DomainError> {
        let rows: Vec<ExportRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM data_exports
              WHERE user_id = $1 AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3))
              ORDER BY created_at DESC, id DESC LIMIT $4"
        ))
        .bind(user_id)
        .bind(before.map(|(at, _)| at))
        .bind(before.map(|(_, id)| id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn one(&self, user_id: Uuid, id: Uuid) -> Result<Option<Export>, DomainError> {
        let row: Option<ExportRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM data_exports WHERE id = $1 AND user_id = $2"
        ))
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn is_ready(&self, id: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM data_exports
                             WHERE id = $1 AND status = 'ready' AND expires_at > now())",
        )
        .bind(id)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}

#[async_trait]
impl ExportQueue for PgDataExports {
    async fn recover(&self) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE data_exports
                SET status = CASE WHEN attempts >= $2 THEN 'failed' ELSE 'queued' END,
                    completed_at = CASE WHEN attempts >= $2 THEN now() END,
                    error = CASE WHEN attempts >= $2 THEN $3 END,
                    started_at = NULL
              WHERE (status = 'running' AND started_at < now() - make_interval(secs => $1))
                 OR (status = 'queued' AND attempts >= $2)",
        )
        .bind(LEASE_SECS as f64)
        .bind(RETRY.max_attempts)
        .bind(GAVE_UP)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    async fn claim(&self) -> Result<Option<Job>, DomainError> {
        let rows: Vec<JobRow> = crate::jobs::claim(&self.db, &QUEUE, &RETRY, None)
            .await
            .map_err(DomainError::internal)?;
        Ok(rows.into_iter().next().map(|r| Job {
            id: r.id,
            user_id: r.user_id,
        }))
    }

    async fn recordings(&self, user_id: Uuid) -> Result<Vec<OwnRecording>, DomainError> {
        let rows: Vec<RecordingRow> = sqlx::query_as(
            "SELECT id, filename, size_bytes, status, created_at, transcript
               FROM recordings WHERE uploader_id = $1 ORDER BY created_at, id",
        )
        .bind(user_id)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let own = rows.into_iter().map(|r| OwnRecording {
            id: r.id,
            filename: r.filename,
            size_bytes: r.size_bytes,
            status: r.status,
            created_at: r.created_at,
            transcript: r.transcript,
        });
        Ok(own.collect())
    }

    async fn activity(&self, user_id: Uuid) -> Result<Vec<OwnAction>, DomainError> {
        let rows: Vec<(String, String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT action, target, created_at FROM audit_logs
              WHERE actor_id = $1 ORDER BY created_at DESC, id DESC LIMIT $2",
        )
        .bind(user_id)
        .bind(MAX_ACTIVITY_ROWS)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let own = rows
            .into_iter()
            .map(|(action, target, created_at)| OwnAction {
                action,
                target,
                created_at,
            });
        Ok(own.collect())
    }

    async fn complete(&self, id: Uuid, size: i64, summary: &Value) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE data_exports SET status = 'ready', size_bytes = $2, summary = $3,
                    completed_at = now(), expires_at = now() + make_interval(hours => $4)
              WHERE id = $1 AND status = 'running'",
        )
        .bind(id)
        .bind(size)
        .bind(summary)
        .bind(FILE_TTL_HOURS as i32)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    async fn fail(&self, id: Uuid) -> Result<(), DomainError> {
        self.close_attempt(id).await.map_err(DomainError::internal)
    }

    async fn expire(&self) -> Result<Vec<Uuid>, DomainError> {
        sqlx::query_scalar(
            "UPDATE data_exports SET status = 'expired'
              WHERE status = 'ready' AND expires_at <= now() RETURNING id",
        )
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}
