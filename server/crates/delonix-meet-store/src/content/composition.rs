//! A fila da composição das gravações, em Postgres. As regras (tentativas, prazo da
//! reserva) estão em `delonix_meet_domain::content::composition`.

use delonix_meet_core::jobs::{Queue, Retry};
use delonix_meet_domain::content::composition::{LEASE, MAX_ATTEMPTS};
use sqlx::PgPool;
use uuid::Uuid;

/// A fila da composição, declarada uma vez.
///
/// `tenant_column: None`: a repartição entre inquilinos desta fila já existe a
/// jusante, nas vagas de composição (`fair_slots`), que é onde o recurso
/// disputado (CPU do ffmpeg) está. Pôr justiça também aqui seria contá-la duas
/// vezes.
const QUEUE: Queue = Queue {
    name: "recording_compose",
    table: "recordings",
    id_column: "id",
    ready_when: "status = 'processing' AND compose_manifest IS NOT NULL \
                 AND compose_attempts < {max_attempts} \
                 AND (compose_lease_expires_at IS NULL \
                      OR compose_lease_expires_at < now())",
    claim_set: "compose_lease_token = md5(random()::text || clock_timestamp()::text), \
                compose_lease_expires_at = now() + make_interval(secs => {lease_secs}), \
                compose_attempts = compose_attempts + 1, \
                progress_at = now()",
    returning: "id, room_id, compose_manifest, compose_attempts",
    order_by: "created_at",
    tenant_column: None,
    batch: 2,
};

/// Sem espera entre tentativas: quem reparte o trabalho são as vagas do ffmpeg.
const RETRY: Retry = Retry {
    max_attempts: MAX_ATTEMPTS,
    delays: &[],
    jitter: 0.0,
};

/// Uma composição reivindicada para retomar. O manifesto vem em bruto: um que não
/// se lê fecha essa gravação e não o lote.
#[derive(sqlx::FromRow)]
pub struct Resumable {
    pub id: Uuid,
    pub room_id: Uuid,
    pub compose_manifest: serde_json::Value,
    pub compose_attempts: i32,
}

pub async fn claim(db: &PgPool) -> Result<Vec<Resumable>, sqlx::Error> {
    crate::jobs::claim(db, &QUEUE, &RETRY, Some(LEASE)).await
}

/// Fecha uma gravação que já não se pode compor. `reason` é texto para pessoas.
pub async fn give_up(db: &PgPool, id: Uuid, reason: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE recordings SET status = 'failed', compose_manifest = NULL,
                compose_lease_token = NULL, compose_lease_expires_at = NULL,
                progress_pct = NULL, progress_at = NULL, failure_reason = $2
          WHERE id = $1 AND status = 'processing'",
    )
    .bind(id)
    .bind(reason)
    .execute(db)
    .await
    .map(|_| ())
}

/// Os directórios de segmentos que uma gravação por compor ainda reclama.
pub async fn claimed_dirs(db: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT compose_manifest->>'dir' FROM recordings
          WHERE status = 'processing' AND compose_manifest->>'dir' IS NOT NULL",
    )
    .fetch_all(db)
    .await
}

/// As presas em `transcribing` sem sinal de vida há 6 h voltam a `ready`: há
/// ficheiro, a transcrição simplesmente não acabou.
pub async fn release_silent_transcriptions(db: &PgPool) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE recordings SET status = 'ready', progress_pct = NULL, progress_at = NULL
          WHERE status = 'transcribing' AND transcribed_at IS NULL
            AND COALESCE(progress_at, created_at) < now() - interval '6 hours'",
    )
    .execute(db)
    .await
    .map(|r| r.rows_affected())
}

/// Fecha as presas em `processing` há mais de `limit_secs`, e só as que a retoma já
/// não vai apanhar: sem manifesto ou com as tentativas esgotadas. Marcar `failed`
/// uma retomável fazia de qualquer rollout uma perda definitiva.
pub async fn fail_stale(db: &PgPool, limit_secs: u64, reason: &str) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE recordings SET status = 'failed', progress_pct = NULL,
                compose_lease_token = NULL, compose_lease_expires_at = NULL,
                failure_reason = $2
          WHERE status = 'processing'
            AND COALESCE(progress_at, created_at) < now() - make_interval(secs => $1)
            AND (compose_manifest IS NULL OR compose_attempts >= $3)",
    )
    .bind(limit_secs as f64)
    .bind(reason)
    .bind(MAX_ATTEMPTS)
    .execute(db)
    .await
    .map(|r| r.rows_affected())
}
