//! Adaptador Postgres da escrita da acta e do pedido do resumo.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::minutes::{
    compare, Incoming, MinutesRepository, SummaryState,
};
use sqlx::PgPool;
use uuid::Uuid;

/// **Enfileira** o resumo. Chama-se na transacção de quem grava a ata, para que
/// a ata e o pedido de resumo nasçam juntos.
///
/// `WHERE … mom_running_at IS NULL OR stale`: é a outra metade da correcção —
/// sem isto, chamar duas vezes quase ao mesmo tempo (o botão manual "Guardar
/// acta" e o `beforeunload`, por exemplo) reabria a reivindicação ZERANDO
/// `mom_attempts` mesmo que um worker já tivesse a reunião a meio da chamada
/// ao Ollama. Enquanto a reivindicação em curso não estiver "stale" (mesmo
/// tecto de `ai::FILA_MOM`), esta chamada não mexe em nada: a reivindicação a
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
            AND (mom_running_at IS NULL OR mom_running_at < now() - interval '660 seconds')",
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
