//! Adaptador Postgres da fila da transcrição.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{
    jobs::{Queue, Retry},
    DomainError,
};
use delonix_meet_domain::content::transcription::{
    Job, Transcript, TranscriptionQueue, MAX_ATTEMPTS,
};
use sqlx::PgPool;
use uuid::Uuid;

/// A fila da transcrição, declarada uma vez.
///
/// O token da reserva nasce no SQL: gerá-lo em Rust obrigava a ligar um valor
/// dentro do `claim_set`, que é um fragmento da fila. O prazo vem por
/// `{lease_secs}` porque é **pedido pelo worker**, não uma constante da fila;
/// passa por `lease_duration` (1 min..2 h) antes de chegar aqui.
///
/// `tenant_column: None`: a ordem é por `created_at` e o lote é de um, como
/// antes. A justiça entre organizações exigiria a org da SALA por junção —
/// fica anotado para quando a GPU for o recurso disputado.
const QUEUE: Queue = Queue {
    name: "transcription",
    table: "recordings",
    id_column: "id",
    ready_when: "transcribed_at IS NULL AND transcription_failed_at IS NULL \
                 AND status = 'ready' \
                 AND transcription_attempts < {max_attempts} \
                 AND (transcription_lease_expires_at IS NULL \
                      OR transcription_lease_expires_at < now())",
    claim_set: "transcription_lease_token = md5(random()::text || clock_timestamp()::text), \
                transcription_lease_expires_at = now() + make_interval(secs => {lease_secs}), \
                transcription_attempts = transcription_attempts + 1",
    // O `returning` é lido ANTES da marca da posse (a escolha e a marca são
    // duas instruções na mesma transacção), por isso o token e o prazo não
    // podem vir daqui — leem-se depois da marca.
    returning: "id",
    order_by: "created_at",
    tenant_column: None,
    batch: 1,
};

/// Sem espera entre tentativas: quem reserva é o worker, quando tem vaga.
const RETRY: Retry = Retry {
    max_attempts: MAX_ATTEMPTS,
    delays: &[],
    jitter: 0.0,
};

#[derive(sqlx::FromRow)]
struct ClaimedRow {
    id: Uuid,
}

#[derive(sqlx::FromRow)]
struct LeaseRow {
    transcription_lease_token: String,
    transcription_lease_expires_at: DateTime<Utc>,
    transcription_attempts: i32,
    room_code: String,
}

pub struct PgTranscriptionQueue {
    db: PgPool,
}

impl PgTranscriptionQueue {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }

    async fn take(&self, lease: Duration) -> Result<Option<Job>, sqlx::Error> {
        let mut tx = self.db.begin().await?;
        let taken: Vec<ClaimedRow> =
            crate::jobs::claim_in(&mut tx, &QUEUE, &RETRY, Some(lease)).await?;
        let Some(ClaimedRow { id }) = taken.into_iter().next() else {
            return Ok(None);
        };
        let row: LeaseRow = sqlx::query_as(
            "SELECT r.transcription_lease_token, r.transcription_lease_expires_at,
                    r.transcription_attempts,
                    COALESCE((SELECT code FROM rooms WHERE id = r.room_id), '') AS room_code
               FROM recordings r WHERE r.id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(Job {
            recording_id: id,
            lease_token: row.transcription_lease_token,
            lease_expires_at: row.transcription_lease_expires_at,
            attempt: row.transcription_attempts,
            room_code: row.room_code,
        }))
    }

    async fn save(
        &self,
        recording_id: Uuid,
        lease_token: &str,
        t: &Transcript,
    ) -> Result<bool, sqlx::Error> {
        let mut tx = self.db.begin().await?;
        let room_code: Option<String> = sqlx::query_scalar(
            "UPDATE recordings r
                SET transcript = $3, minutes = $4, transcribed_at = now(),
                    transcript_segments = $5, transcript_language = $6,
                    transcript_confidence = $7,
                    transcription_lease_token = NULL, transcription_lease_expires_at = NULL,
                    transcription_error = NULL
              WHERE r.id = $1 AND r.transcription_lease_token = $2
                AND r.transcription_lease_expires_at >= now()
             RETURNING COALESCE((SELECT code FROM rooms WHERE id = r.room_id), '')",
        )
        .bind(recording_id)
        .bind(lease_token)
        .bind(&t.text)
        .bind(&t.minutes)
        .bind(sqlx::types::Json(&t.segments))
        .bind(&t.language)
        .bind(t.confidence)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(room_code) = room_code else {
            return Ok(false);
        };
        if !room_code.is_empty() {
            sqlx::query(
                "UPDATE meetings SET transcript = $1, minutes = $2
                  WHERE room_code = $3 AND transcript = ''",
            )
            .bind(&t.text)
            .bind(&t.minutes)
            .bind(&room_code)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }
}

#[async_trait]
impl TranscriptionQueue for PgTranscriptionQueue {
    async fn claim(&self, lease: Duration) -> Result<Option<Job>, DomainError> {
        self.take(lease).await.map_err(DomainError::internal)
    }

    async fn complete(
        &self,
        recording_id: Uuid,
        lease_token: &str,
        transcript: &Transcript,
    ) -> Result<bool, DomainError> {
        self.save(recording_id, lease_token, transcript)
            .await
            .map_err(DomainError::internal)
    }

    async fn attempts(
        &self,
        recording_id: Uuid,
        lease_token: &str,
    ) -> Result<Option<i32>, DomainError> {
        sqlx::query_scalar(
            "SELECT transcription_attempts FROM recordings
              WHERE id = $1 AND transcription_lease_token = $2",
        )
        .bind(recording_id)
        .bind(lease_token)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn release(
        &self,
        recording_id: Uuid,
        lease_token: &str,
        reason: &str,
        retry: bool,
    ) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE recordings
                SET transcription_lease_token = NULL, transcription_lease_expires_at = NULL,
                    transcription_error = $2,
                    transcription_failed_at = CASE WHEN $3 THEN NULL ELSE now() END
              WHERE id = $1 AND transcription_lease_token = $4",
        )
        .bind(recording_id)
        .bind(reason)
        .bind(retry)
        .bind(lease_token)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }
}
