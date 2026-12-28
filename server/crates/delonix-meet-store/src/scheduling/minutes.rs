//! Adaptador Postgres da escrita da acta e do pedido do resumo.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{jobs::Queue, DomainError};
use delonix_meet_domain::{
    integration::webhooks::Attempt,
    scheduling::minutes::{
        clip, compare, summary_ready, Incoming, MinutesRepository, SummaryJob, SummaryQueue,
        SummaryState, SUMMARY_RETRY, SUMMARY_STALE_AFTER_SECS,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

use crate::integration::webhooks::enqueue;

/// **Enfileira** o resumo. Chama-se na transacção de quem grava a ata, para que
/// a ata e o pedido de resumo nasçam juntos.
///
/// `WHERE … mom_running_at IS NULL OR stale`: é a outra metade da correcção —
/// sem isto, chamar duas vezes quase ao mesmo tempo (o botão manual "Guardar
/// acta" e o `beforeunload`, por exemplo) reabria a reivindicação ZERANDO
/// `mom_attempts` mesmo que um worker já tivesse a reunião a meio da chamada
/// ao Ollama. Enquanto a reivindicação em curso não estiver "stale" (o mesmo
/// prazo de [`QUEUE`]), esta chamada não mexe em nada: a reivindicação a
/// decorrer já vai escrever o resultado, e nada se perde — `mom_queued_at` já
/// cá estava de uma chamada anterior. Uma reivindicação REALMENTE morta
/// continua a destrancar-se sozinha, aqui como no `ready_when`.
pub async fn enqueue_mom_summary(
    conn: &mut sqlx::PgConnection,
    meeting_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE meetings
            SET mom_queued_at = now(), mom_attempts = 0, mom_next_attempt_at = NULL
          WHERE id = $1
            AND (mom_running_at IS NULL OR mom_running_at < now() - interval '1860 seconds')",
    )
    .bind(meeting_id)
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct SummaryRow {
    mom_queued_at: Option<DateTime<Utc>>,
    mom_attempts: i32,
    mom_next_attempt_at: Option<DateTime<Utc>>,
    minutes_ai_at: Option<DateTime<Utc>>,
}

pub struct PgMinutes {
    db: PgPool,
}

impl PgMinutes {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }

    async fn write(
        &self,
        meeting_id: Uuid,
        minutes: &str,
        transcript: &str,
    ) -> Result<(), sqlx::Error> {
        let mut tx = self.db.begin().await?;
        let before: String =
            sqlx::query_scalar("SELECT transcript FROM meetings WHERE id = $1 FOR UPDATE")
                .bind(meeting_id)
                .fetch_one(&mut *tx)
                .await?;
        match compare(&before, transcript) {
            // O resumo feito com a parte de um deixa de valer: apaga-se a marca,
            // e larga-se a trava, para que uma geração a decorrer com o texto
            // antigo seja descartada (`grava_ata_e_avisa` escreve só com a sua).
            Incoming::Fuller => {
                sqlx::query(
                    "UPDATE meetings SET minutes = $1, transcript = $2, minutes_ai_at = NULL,
                            mom_running_at = NULL
                      WHERE id = $3",
                )
                .bind(minutes)
                .bind(transcript)
                .bind(meeting_id)
                .execute(&mut *tx)
                .await?;
            }
            Incoming::Corrected => {
                sqlx::query("UPDATE meetings SET minutes = $1 WHERE id = $2")
                    .bind(minutes)
                    .bind(meeting_id)
                    .execute(&mut *tx)
                    .await?;
            }
            Incoming::Shorter => return tx.commit().await,
        }
        enqueue_mom_summary(&mut tx, meeting_id).await?;
        tx.commit().await
    }
}

#[async_trait]
impl MinutesRepository for PgMinutes {
    async fn save(
        &self,
        meeting_id: Uuid,
        minutes: &str,
        transcript: &str,
    ) -> Result<(), DomainError> {
        self.write(meeting_id, minutes, transcript)
            .await
            .map_err(DomainError::internal)
    }

    async fn meeting_in_room(
        &self,
        room_code: &str,
        user_id: Uuid,
    ) -> Result<Option<Uuid>, DomainError> {
        sqlx::query_scalar(
            "SELECT m.id FROM meetings m
             LEFT JOIN meeting_invitees i ON i.meeting_id = m.id AND i.user_id = $2
             WHERE m.room_code = $1 AND (m.owner_id = $2 OR i.user_id IS NOT NULL)
             ORDER BY m.started_at DESC NULLS LAST, m.starts_at DESC LIMIT 1",
        )
        .bind(room_code)
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn queue_summary(&self, meeting_id: Uuid) -> Result<SummaryState, DomainError> {
        let mut conn = self.db.acquire().await.map_err(DomainError::internal)?;
        enqueue_mom_summary(&mut conn, meeting_id)
            .await
            .map_err(DomainError::internal)?;
        let row: SummaryRow = sqlx::query_as(
            "SELECT mom_queued_at, mom_attempts, mom_next_attempt_at, minutes_ai_at
               FROM meetings WHERE id = $1",
        )
        .bind(meeting_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(DomainError::internal)?;
        Ok(SummaryState {
            queued_at: row.mom_queued_at,
            attempts: row.mom_attempts,
            next_attempt_at: row.mom_next_attempt_at,
            summarized_at: row.minutes_ai_at,
        })
    }
}

/// A fila do resumo da acta.
///
/// `mom_queued_at IS NOT NULL` é o marcador EXPLÍCITO: sem ele, um predicado
/// derivado («sem resumo e com transcrição») reclamaria todas as reuniões
/// históricas no instante do deploy.
///
/// `tenant_column: Some("owner_id")`: as `meetings` não têm organização
/// (migração 0031), e o dono serve a justiça — quem fecha dez reuniões seguidas
/// não empurra os outros para trás da fila do LLM.
///
/// `mom_running_at` (migração 0105) é a TRAVA: sem ela, uma reivindicação nova
/// reclamava a MESMA reunião com a primeira ainda a meio da chamada ao Ollama.
///
/// O `1860` tem de ser um literal, porque o `ready_when` é montado sem o prazo do
/// `claim`; a asserção a seguir prende-o à constante que o explica.
const QUEUE: Queue = Queue {
    name: "mom_summary",
    table: "meetings",
    id_column: "id",
    ready_when: "mom_queued_at IS NOT NULL AND minutes_ai_at IS NULL \
                 AND mom_attempts < {max_attempts} \
                 AND (mom_next_attempt_at IS NULL OR mom_next_attempt_at <= now()) \
                 AND length(btrim(transcript)) >= 80 \
                 AND (mom_running_at IS NULL \
                      OR mom_running_at < now() - interval '1860 seconds')",
    claim_set: "mom_attempts = mom_attempts + 1, mom_next_attempt_at = NULL, \
                mom_running_at = now()",
    returning: "id, title, transcript",
    order_by: "mom_queued_at",
    tenant_column: Some("owner_id"),
    batch: 2,
};

const _: () = assert!(SUMMARY_STALE_AFTER_SECS == 1860);

#[derive(sqlx::FromRow)]
struct JobRow {
    id: Uuid,
    title: String,
    transcript: String,
}

impl PgMinutes {
    async fn claim_due(&self) -> Result<Vec<SummaryJob>, sqlx::Error> {
        let mut tx = self.db.begin().await?;
        let rows: Vec<JobRow> =
            crate::jobs::claim_in(&mut tx, &QUEUE, &SUMMARY_RETRY, None).await?;
        // `now()` é o instante da transacção: o mesmo que o `claim_set` escreveu.
        // Lido fora dela, uma chamada demorada podia deixar a posse da segunda
        // reunião expirar e ler a marca de outro nó como sua.
        let mark: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        let jobs = rows.into_iter().map(|r| SummaryJob {
            meeting_id: r.id,
            title: r.title,
            transcript: r.transcript,
            mark,
        });
        Ok(jobs.collect())
    }

    async fn write_summary(
        &self,
        job: &SummaryJob,
        summary: &str,
        audience: &[Uuid],
    ) -> Result<Option<Vec<Attempt>>, sqlx::Error> {
        let mut tx = self.db.begin().await?;
        let title: Option<String> = sqlx::query_scalar(
            "UPDATE meetings SET minutes = $1, minutes_ai_at = now(), mom_running_at = NULL
              WHERE id = $2 AND mom_running_at = $3
              RETURNING title",
        )
        .bind(clip(summary))
        .bind(job.meeting_id)
        .bind(job.mark)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(title) = title else { return Ok(None) };
        let event = summary_ready(job.meeting_id, &title);
        let mut queued = Vec::new();
        for org_id in audience {
            queued.extend(enqueue(&mut tx, *org_id, &event).await?);
        }
        tx.commit().await?;
        Ok(Some(queued))
    }

    async fn release(&self, job: &SummaryJob) -> Result<(), sqlx::Error> {
        let attempts: Option<i32> =
            sqlx::query_scalar("SELECT mom_attempts FROM meetings WHERE id = $1")
                .bind(job.meeting_id)
                .fetch_optional(&self.db)
                .await?;
        // Esgotadas, a trava larga-se na mesma: um pedido à mão tem de poder
        // reivindicar de novo sem esperar que ela prescreva.
        let wait = attempts.and_then(|n| SUMMARY_RETRY.delay_after(n));
        let (lo, hi) = SUMMARY_RETRY.jitter_range();
        // Os `::float8` são obrigatórios: sem eles o Postgres não infere o tipo
        // dos parâmetros dentro da aritmética do `random()`.
        sqlx::query(
            "UPDATE meetings
                SET mom_next_attempt_at = CASE WHEN $2::float8 IS NULL THEN mom_next_attempt_at
                        ELSE now() + make_interval(
                            secs => $2::float8 * ($3::float8 + random() * $4::float8)) END,
                    mom_running_at = NULL
              WHERE id = $1 AND mom_running_at = $5",
        )
        .bind(job.meeting_id)
        .bind(wait.map(|w| w.as_secs() as f64))
        .bind(lo)
        .bind(hi - lo)
        .bind(job.mark)
        .execute(&self.db)
        .await
        .map(|_| ())
    }
}

#[async_trait]
impl SummaryQueue for PgMinutes {
    async fn claim(&self) -> Result<Vec<SummaryJob>, DomainError> {
        self.claim_due().await.map_err(DomainError::internal)
    }

    async fn owner(&self, meeting_id: Uuid) -> Result<Option<Uuid>, DomainError> {
        sqlx::query_scalar("SELECT owner_id FROM meetings WHERE id = $1")
            .bind(meeting_id)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn complete(
        &self,
        job: &SummaryJob,
        summary: &str,
        audience: &[Uuid],
    ) -> Result<Option<Vec<Attempt>>, DomainError> {
        self.write_summary(job, summary, audience)
            .await
            .map_err(DomainError::internal)
    }

    async fn give_back(&self, job: &SummaryJob) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE meetings SET mom_attempts = GREATEST(mom_attempts - 1, 0), mom_running_at = NULL
              WHERE id = $1 AND mom_running_at = $2",
        )
        .bind(job.meeting_id)
        .bind(job.mark)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    async fn postpone(&self, job: &SummaryJob) -> Result<(), DomainError> {
        self.release(job).await.map_err(DomainError::internal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O que o compilador não vê: que o literal está mesmo no SQL, e que o
    /// backoff cabe na margem — senão a tentativa seguinte ficava bloqueada pela
    /// sua PRÓPRIA trava.
    #[test]
    fn o_sql_da_fila_e_as_constantes_nao_divergem() {
        let stale = format!("{SUMMARY_STALE_AFTER_SECS} seconds");
        assert!(QUEUE.ready_when.contains(&stale));
        for d in SUMMARY_RETRY.delays {
            assert!((*d as u64) < SUMMARY_STALE_AFTER_SECS);
        }
    }
}
