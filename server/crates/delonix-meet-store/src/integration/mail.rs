//! Adaptador Postgres da caixa de saída do correio. O livro de entregas É a fila:
//! não há broker, e um reinício não perde o que está agendado.

use async_trait::async_trait;
use delonix_meet_core::{jobs::Queue, DomainError};
use delonix_meet_domain::integration::mail::{MailQueue, Outgoing, QueuedMail, SendError, RETRY};
use sqlx::PgPool;
use uuid::Uuid;

/// A fila, declarada uma vez.
///
/// `ready_when` apanha os dois casos no mesmo passo: as que nunca foram
/// enviadas (`pending`) e as que falharam e têm repetição vencida.
///
/// O `claim_set` põe `status = 'sending'`, que é a **marca de posse**. Tem de
/// ser um estado DIFERENTE do `pending`: com a marca a deixar a linha em
/// `pending`, ela continuava a bater no `ready_when` e era reclamada outra vez
/// a cada volta do worker — a mensagem sairia tantas vezes quantas as voltas.
/// Por isso existe também o varredor (`sweep`): se o processo morrer entre a
/// reivindicação e o resultado, a linha fica `sending` para sempre sem ele.
const QUEUE: Queue = Queue {
    name: "mail_send",
    table: "mail_messages",
    id_column: "id",
    ready_when: "status = 'pending' \
                 OR (status = 'failed' AND retry_at IS NOT NULL AND retry_at <= now())",
    claim_set: "status = 'sending', claimed_at = now(), retry_at = NULL",
    returning: "id, org_id, to_address, subject, body_text, calendar_ics, calendar_method, attempt",
    order_by: "created_at",
    tenant_column: Some("org_id"),
    batch: 50,
};

#[derive(sqlx::FromRow)]
struct MailRow {
    id: Uuid,
    org_id: Option<Uuid>,
    to_address: String,
    subject: String,
    body_text: String,
    calendar_ics: Option<String>,
    calendar_method: Option<String>,
    attempt: i32,
}

/// Grava a mensagem por enviar. `None` = a `dedupe_key` já a tinha mandado a este
/// endereço.
pub async fn insert(db: &PgPool, msg: &Outgoing<'_>) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO mail_messages (org_id, purpose, to_address, subject, body_text, dedupe_key,
                                    calendar_ics, calendar_method)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (to_address, dedupe_key) WHERE dedupe_key IS NOT NULL DO NOTHING
         RETURNING id",
    )
    .bind(msg.org_id)
    .bind(msg.purpose.as_str())
    .bind(msg.to)
    .bind(msg.subject)
    .bind(msg.body)
    .bind(msg.dedupe_key)
    .bind(msg.calendar.as_ref().map(|c| c.ics))
    .bind(msg.calendar.as_ref().map(|c| c.method.as_str()))
    .fetch_optional(db)
    .await
}

/// O relay de uma organização, com a password ainda selada.
#[derive(sqlx::FromRow)]
pub struct RelayRow {
    pub host: String,
    pub port: i32,
    pub username: String,
    pub password_sealed: String,
    pub starttls: bool,
    pub from_address: String,
}

/// `only_enabled` = `false` serve a rota que prova uma configuração ANTES de a
/// ligar.
pub async fn org_relay(
    db: &PgPool,
    org_id: Uuid,
    only_enabled: bool,
) -> Result<Option<RelayRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT host, port, username, password_sealed, starttls, from_address
           FROM org_mail_settings WHERE org_id = $1 AND (enabled OR NOT $2)",
    )
    .bind(org_id)
    .bind(only_enabled)
    .fetch_optional(db)
    .await
}

pub struct PgMailQueue {
    db: PgPool,
}

impl PgMailQueue {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl MailQueue for PgMailQueue {
    async fn claim(&self) -> Result<Vec<QueuedMail>, DomainError> {
        let rows: Vec<MailRow> = crate::jobs::claim(&self.db, &QUEUE, &RETRY, None)
            .await
            .map_err(DomainError::internal)?;
        let mails = rows.into_iter().map(|r| QueuedMail {
            id: r.id,
            org_id: r.org_id,
            to: r.to_address,
            subject: r.subject,
            body: r.body_text,
            calendar_ics: r.calendar_ics,
            calendar_method: r.calendar_method,
            attempt: r.attempt,
        });
        Ok(mails.collect())
    }

    async fn sent(&self, id: Uuid) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE mail_messages SET status = 'sent', sent_at = now(), error = NULL
              WHERE id = $1",
        )
        .bind(id)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    async fn failed(&self, mail: &QueuedMail, error: &SendError) -> Result<(), DomainError> {
        let wait = RETRY
            .should_retry(error.failure, mail.attempt)
            .then(|| RETRY.delay_after(mail.attempt))
            .flatten()
            .map(|d| d.as_secs() as f64);
        let (lo, hi) = RETRY.jitter_range();
        sqlx::query(
            "UPDATE mail_messages
                SET status = 'failed', error = $2, attempt = attempt + 1, claimed_at = NULL,
                    retry_at = CASE WHEN $3::float8 IS NULL THEN NULL
                                    ELSE now() + make_interval(
                                           secs => $3::float8 * ($4::float8 + random() * $5::float8)) END
              WHERE id = $1 AND status = 'sending'",
        )
        .bind(mail.id)
        .bind(&error.reason)
        .bind(wait)
        .bind(lo)
        .bind(hi - lo)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }
}

/// Retenção: quanto tempo o livro de entregas guarda uma mensagem.
const RETENTION_DAYS: i32 = 30;
/// Uma reivindicada que fica `pending` tempo demais foi abandonada por um
/// processo que morreu a meio do envio.
const STALE_SECS: i64 = 300;

/// Varre as abandonadas e apaga as velhas. Devolve `(reagendadas, apagadas)`.
///
/// Uma abandonada com tentativas por gastar é reagendada para já: o processo
/// que a enviava morreu sem o relay ter dito nada, e é exactamente o caso que
/// a repetição existe para cobrir. Pode, raramente, duplicar uma mensagem que
/// saiu mas cujo resultado não se chegou a escrever.
pub async fn sweep(db: &PgPool) -> Result<(u64, u64), sqlx::Error> {
    let reagendadas = sqlx::query(
        "UPDATE mail_messages
            SET status = 'failed', error = 'abandonada por um processo que terminou',
                attempt = attempt + 1, claimed_at = NULL,
                retry_at = CASE WHEN attempt < $2 THEN now() END
          WHERE status = 'sending' AND claimed_at < now() - make_interval(secs => $1)",
    )
    .bind(STALE_SECS as f64)
    .bind(RETRY.max_attempts)
    .execute(db)
    .await?
    .rows_affected();
    let apagadas = sqlx::query(
        "DELETE FROM mail_messages WHERE created_at < now() - make_interval(days => $1)",
    )
    .bind(RETENTION_DAYS)
    .execute(db)
    .await?
    .rows_affected();
    Ok((reagendadas, apagadas))
}
