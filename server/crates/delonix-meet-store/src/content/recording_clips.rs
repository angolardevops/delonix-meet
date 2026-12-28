//! Adaptador Postgres dos recortes e da fila que os compõe.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{jobs::Queue, DomainError};
use delonix_meet_domain::content::{
    clip::{Focus, Kind, Request, LEASE, RETRY},
    recording_clips::{Clip, ClipPosition, ClipRepository, Finish, RenderJob, RenderQueue},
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

/// Declarada uma vez, com cada nome de coluna como literal (é o contrato do
/// `core::jobs`).
///
/// A posse tem duas colunas, e a razão é um defeito medido: `running_at` é a
/// MARCA (escrita uma vez pela reivindicação, exigida de volta na escrita
/// final) e `lease_expires_at` é o PRAZO (renovado pelo sinal de vida). Com
/// uma coluna só, o escritor de progresso mudava a marca a cada dois segundos
/// e o `UPDATE … WHERE running_at = $2` final não casava — o render acabava
/// bem e a linha ficava `processing` para sempre.
///
/// `{lease_secs}` vem do prazo que o `claim_in` recebe ([`LEASE`]).
const QUEUE: Queue = Queue {
    name: "recording_clip",
    table: "recording_clips",
    id_column: "id",
    ready_when: "status IN ('queued', 'processing') \
                 AND attempts < {max_attempts} \
                 AND (next_attempt_at IS NULL OR next_attempt_at <= now()) \
                 AND (running_at IS NULL \
                      OR lease_expires_at IS NULL \
                      OR lease_expires_at <= now())",
    claim_set: "status = 'processing', attempts = attempts + 1, \
                next_attempt_at = NULL, running_at = now(), \
                lease_expires_at = now() + make_interval(secs => {lease_secs})",
    returning: "id, recording_id, created_by, kind, start_ms, end_ms, focus, captions_lang",
    order_by: "created_at",
    // A justiça é por quem pediu: um agente de uma organização a encher a fila
    // não empurra os recortes das outras para trás. A coluna é a da pessoa
    // porque é a que existe nesta tabela — a organização de uma gravação
    // resolve-se pela sala, e isso é uma consulta por linha.
    tenant_column: Some("created_by"),
    batch: 2,
};

#[derive(sqlx::FromRow)]
struct JobRow {
    id: Uuid,
    recording_id: Uuid,
    created_by: Uuid,
    kind: String,
    start_ms: i64,
    end_ms: i64,
    focus: String,
    captions_lang: Option<String>,
}

impl PgClips {
    /// Sinal de vida: renova o PRAZO e não a marca, senão a linha parecia de
    /// outra posse. `progress` ausente = ainda à espera de vaga.
    pub async fn keep_alive(&self, id: Uuid, progress: Option<f64>) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE recording_clips
                SET progress = COALESCE($2, progress),
                    lease_expires_at = now() + make_interval(secs => $3)
              WHERE id = $1 AND status = 'processing'",
        )
        .bind(id)
        .bind(progress)
        .bind(LEASE.as_secs() as f64)
        .execute(&self.0)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    /// Largura e altura da gravação de origem, se forem conhecidas.
    pub async fn source_size(&self, recording_id: Uuid) -> Result<Option<(u32, u32)>, DomainError> {
        let row: Option<(Option<i32>, Option<i32>)> =
            sqlx::query_as("SELECT width, height FROM recordings WHERE id = $1")
                .bind(recording_id)
                .fetch_optional(&self.0)
                .await
                .map_err(DomainError::internal)?;
        Ok(match row {
            Some((Some(w), Some(h))) if w > 0 && h > 0 => Some((w as u32, h as u32)),
            _ => None,
        })
    }

    /// O WebVTT pronto da gravação nesta língua.
    pub async fn source_captions(
        &self,
        recording_id: Uuid,
        lang: &str,
    ) -> Result<Option<String>, DomainError> {
        sqlx::query_scalar(
            "SELECT vtt FROM recording_captions
              WHERE recording_id = $1 AND lang = $2 AND status IN ('draft', 'published')",
        )
        .bind(recording_id)
        .bind(lang)
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)
    }
}

async fn claim(db: &PgPool) -> Result<Vec<RenderJob>, sqlx::Error> {
    let mut tx = db.begin().await?;
    let rows: Vec<JobRow> = crate::jobs::claim_in(&mut tx, &QUEUE, &RETRY, Some(LEASE)).await?;
    // A marca lê-se na MESMA transacção: fora dela, um render demorado podia
    // deixar expirar a posse do seguinte e ler a marca de outro nó como sua.
    let mark: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    let jobs = rows.into_iter().map(|r| RenderJob {
        id: r.id,
        recording_id: r.recording_id,
        created_by: r.created_by,
        kind: Kind::parse(&r.kind).unwrap_or(Kind::Clip),
        focus: Focus::parse(&r.focus).unwrap_or_default(),
        start_ms: r.start_ms,
        end_ms: r.end_ms,
        captions_lang: r.captions_lang,
        mark,
    });
    Ok(jobs.collect())
}

#[async_trait]
impl RenderQueue for PgClips {
    async fn claim(&self) -> Result<Vec<RenderJob>, DomainError> {
        claim(&self.0).await.map_err(DomainError::internal)
    }

    async fn finish(&self, job: &RenderJob, size_bytes: i64) -> Result<Finish, DomainError> {
        let closed = sqlx::query(
            "UPDATE recording_clips
                SET status = 'ready', progress = 1, size_bytes = $3, duration_ms = $4,
                    filename = $5, ready_at = now(), error_code = NULL,
                    lease_expires_at = NULL
              WHERE id = $1 AND running_at = $2",
        )
        .bind(job.id)
        .bind(job.mark)
        .bind(size_bytes)
        .bind(job.duration_ms())
        .bind(format!("clip-{}.webm", job.id))
        .execute(&self.0)
        .await
        .map_err(DomainError::internal)?;
        if closed.rows_affected() > 0 {
            return Ok(Finish::Done);
        }
        // Zero linhas tem DUAS causas: a posse é de outra volta, ou a gravação
        // foi apagada enquanto se compunha e levou o recorte.
        let left: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM recording_clips WHERE id = $1)")
                .bind(job.id)
                .fetch_one(&self.0)
                .await
                .map_err(DomainError::internal)?;
        Ok(if left {
            Finish::TakenOver
        } else {
            Finish::Gone
        })
    }

    async fn fail(&self, job: &RenderJob, code: &'static str) -> Result<(), DomainError> {
        // `attempts` já foi contado pela reivindicação.
        sqlx::query(
            "UPDATE recording_clips
                SET status = CASE WHEN attempts >= $3 THEN 'failed' ELSE 'queued' END,
                    error_code = $4,
                    next_attempt_at = CASE WHEN attempts >= $3 THEN NULL
                                           ELSE now() + make_interval(secs => $5) END,
                    running_at = NULL, lease_expires_at = NULL
              WHERE id = $1 AND running_at = $2",
        )
        .bind(job.id)
        .bind(job.mark)
        .bind(RETRY.max_attempts)
        .bind(code)
        .bind(RETRY.delays.first().copied().unwrap_or(300) as f64)
        .execute(&self.0)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }
}
