//! Adaptador Postgres do estado da geração de capítulos.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{jobs::Queue, DomainError};
use delonix_meet_domain::content::recording_chapters::{
    stale_after_secs, ChapterQueue, Generation, GenerationRepository, RETRY,
};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgGenerations(pub PgPool);

#[derive(sqlx::FromRow)]
struct GenerationRow {
    recording_id: Uuid,
    status: String,
    error_code: Option<String>,
    error: Option<String>,
    chapter_count: Option<i32>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
}

impl From<GenerationRow> for Generation {
    fn from(r: GenerationRow) -> Self {
        Self {
            recording_id: r.recording_id,
            status: r.status,
            error_code: r.error_code,
            error: r.error,
            chapter_count: r.chapter_count,
            started_at: r.started_at,
            finished_at: r.finished_at,
        }
    }
}

#[async_trait]
impl GenerationRepository for PgGenerations {
    async fn state(&self, recording_id: Uuid) -> Result<Option<Generation>, DomainError> {
        let row: Option<GenerationRow> = sqlx::query_as(
            "SELECT recording_id,
                    CASE WHEN status = 'running' AND updated_at < now() - make_interval(secs => $2)
                         THEN 'failed' ELSE status END AS status,
                    CASE WHEN status = 'running' AND updated_at < now() - make_interval(secs => $2)
                         THEN 'ai.interrupted' ELSE error_code END AS error_code,
                    CASE WHEN status = 'running' AND updated_at < now() - make_interval(secs => $2)
                         THEN 'a geração foi interrompida antes de acabar; pode pedir-se outra vez'
                         ELSE error END AS error,
                    chapter_count, started_at, finished_at
               FROM recording_chapter_generations WHERE recording_id = $1",
        )
        .bind(recording_id)
        .bind(stale_after_secs())
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn start(&self, recording_id: Uuid, by: Option<Uuid>) -> Result<bool, DomainError> {
        let accepted: Option<(Uuid,)> = sqlx::query_as(
            "INSERT INTO recording_chapter_generations (recording_id, status, requested_by)
             VALUES ($1, 'running', $2)
             ON CONFLICT (recording_id) DO UPDATE SET
                 status = 'running', error_code = NULL, error = NULL, chapter_count = NULL,
                 requested_by = EXCLUDED.requested_by, started_at = now(), updated_at = now(),
                 finished_at = NULL
              WHERE recording_chapter_generations.status <> 'running'
                 OR recording_chapter_generations.updated_at < now() - make_interval(secs => $3)
             RETURNING recording_id",
        )
        .bind(recording_id)
        .bind(by)
        .bind(stale_after_secs())
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(accepted.is_some())
    }

    async fn finish(
        &self,
        recording_id: Uuid,
        result: Result<usize, (&str, &str)>,
    ) -> Result<(), DomainError> {
        let (count, failure) = match result {
            Ok(n) => (i32::try_from(n).ok(), None),
            Err(failure) => (None, Some(failure)),
        };
        sqlx::query(
            "UPDATE recording_chapter_generations
                SET status = CASE WHEN $3::text IS NULL THEN 'succeeded' ELSE 'failed' END,
                    chapter_count = $2, error_code = $3, error = $4,
                    updated_at = now(), finished_at = now()
              WHERE recording_id = $1 AND status = 'running'",
        )
        .bind(recording_id)
        .bind(count)
        .bind(failure.map(|f| f.0))
        .bind(failure.map(|f| f.1))
        .execute(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn duration_ms(&self, recording_id: Uuid) -> Result<Option<i64>, DomainError> {
        sqlx::query_scalar("SELECT duration_ms FROM recordings WHERE id = $1")
            .bind(recording_id)
            .fetch_one(&self.0)
            .await
            .map_err(DomainError::internal)
    }

    async fn replace_automatic(
        &self,
        recording_id: Uuid,
        chapters: &[(i64, String)],
    ) -> Result<usize, DomainError> {
        let manual: Vec<i64> = sqlx::query_scalar(
            "SELECT t_ms FROM recording_chapters WHERE recording_id = $1 AND source = 'manual'",
        )
        .bind(recording_id)
        .fetch_all(&self.0)
        .await
        .map_err(DomainError::internal)?;
        let mut tx = self.0.begin().await.map_err(DomainError::internal)?;
        sqlx::query("DELETE FROM recording_chapters WHERE recording_id = $1 AND source = 'auto'")
            .bind(recording_id)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        let mut saved = 0;
        for (t_ms, title) in chapters.iter().filter(|c| !manual.contains(&c.0)) {
            sqlx::query(
                "INSERT INTO recording_chapters (recording_id, t_ms, title, source)
                 VALUES ($1, $2, $3, 'auto') ON CONFLICT (recording_id, t_ms) DO NOTHING",
            )
            .bind(recording_id)
            .bind(t_ms)
            .bind(title)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
            saved += 1;
        }
        sqlx::query("UPDATE recordings SET chapters_generated_at = now() WHERE id = $1")
            .bind(recording_id)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)?;
        Ok(saved)
    }
}

/// Varredura: capítulos automáticos para as gravações transcritas que ainda
/// não os têm. Poucas por volta — é o mesmo LLM que resume as actas.
/// A fila dos capítulos automáticos, declarada uma vez.
///
/// O `NOT EXISTS` é a defesa que já existia: uma resposta inutilizável do modelo
/// (`ai.bad_response`) não se repete sozinha a cada volta — a gravação ficava à
/// frente da fila para sempre. Volta-se a pedir à mão.
///
/// O que é NOVO é o tecto e a espera: o braço de erro e o `ai.timeout` não
/// contavam nada, e uma gravação que estourasse o prazo do modelo era repetida
/// a cada 5 min **para sempre**, a ocupar 1 das 2 vagas por volta.
///
/// `tenant_column: None`: a selecção é por `transcribed_at` e o lote é de dois;
/// a justiça entre organizações aqui seria sobre a org da SALA, que exigiria
/// uma junção — fica anotado como o que falta se isto algum dia saturar.
const QUEUE: Queue = Queue {
    name: "auto_chapters",
    table: "recordings",
    id_column: "id",
    ready_when: "transcribed_at IS NOT NULL AND transcript_error IS NULL \
                 AND chapters_generated_at IS NULL AND status = 'ready' \
                 AND jsonb_array_length(transcript_segments) > 0 \
                 AND chapters_attempts < {max_attempts} \
                 AND (chapters_next_attempt_at IS NULL OR chapters_next_attempt_at <= now()) \
                 AND NOT EXISTS (SELECT 1 FROM recording_chapter_generations g \
                                  WHERE g.recording_id = recordings.id \
                                    AND g.status = 'failed' AND g.error_code = 'ai.bad_response')",
    claim_set: "chapters_attempts = chapters_attempts + 1, chapters_next_attempt_at = NULL",
    returning: "id",
    order_by: "transcribed_at",
    tenant_column: None,
    batch: 2,
};

/// A fila dos capítulos automáticos, sobre a própria tabela das gravações.
pub struct PgChapterQueue(pub PgPool);

#[async_trait]
impl ChapterQueue for PgChapterQueue {
    async fn claim(&self) -> Result<Vec<Uuid>, DomainError> {
        let ids: Vec<(Uuid,)> = crate::jobs::claim(&self.0, &QUEUE, &RETRY, None)
            .await
            .map_err(DomainError::internal)?;
        Ok(ids.into_iter().map(|(id,)| id).collect())
    }

    async fn give_back(&self, recording_id: Uuid) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE recordings SET chapters_attempts = GREATEST(chapters_attempts - 1, 0)
              WHERE id = $1",
        )
        .bind(recording_id)
        .execute(&self.0)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    async fn postpone(&self, recording_id: Uuid) -> Result<(), DomainError> {
        let attempts: Option<i32> =
            sqlx::query_scalar("SELECT chapters_attempts FROM recordings WHERE id = $1")
                .bind(recording_id)
                .fetch_optional(&self.0)
                .await
                .map_err(DomainError::internal)?;
        let Some(wait) = attempts.and_then(|n| RETRY.delay_after(n)) else {
            // Tentativas esgotadas: o `ready_when` da fila já não a selecciona.
            return Ok(());
        };
        let (lo, hi) = RETRY.jitter_range();
        // Os `::float8` são obrigatórios: sem eles o Postgres não infere o tipo
        // dos parâmetros dentro da aritmética do `random()`.
        sqlx::query(
            "UPDATE recordings
                SET chapters_next_attempt_at = now() + make_interval(
                        secs => $2::float8 * ($3::float8 + random() * $4::float8))
              WHERE id = $1",
        )
        .bind(recording_id)
        .bind(wait.as_secs() as f64)
        .bind(lo)
        .bind(hi - lo)
        .execute(&self.0)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }
}
