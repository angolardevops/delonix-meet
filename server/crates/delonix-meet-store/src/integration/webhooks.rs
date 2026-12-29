//! Adaptador Postgres dos webhooks e do registo das entregas.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{
    jobs::{Queue, Retry},
    DomainError,
};
use delonix_meet_domain::{
    identity::own_account::not_found,
    integration::{
        webhook_delivery::{
            self as rules, check_redelivery_rate, next_attempt, REDELIVERY_WINDOW_SECS,
        },
        webhooks::{
            Attempt, Closing, Delivery, DeliveryFilter, DeliveryLog, Event, Webhook,
            WebhookRepository,
        },
    },
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub struct PgWebhooks {
    pub db: PgPool,
}

const WEBHOOK: &str = "id, org_id, kind, url, secret, events, active";

const DELIVERY: &str = "id, org_id, webhook_id, event, event_id, attempt, status, \
                        response_status, response_ms, error, created_at, delivered_at, \
                        redelivery_of, retry_at AS next_retry_at";

#[derive(sqlx::FromRow)]
struct WebhookRow {
    id: Uuid,
    org_id: Uuid,
    kind: String,
    url: String,
    secret: String,
    events: String,
    active: bool,
}

impl From<WebhookRow> for Webhook {
    fn from(r: WebhookRow) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            kind: r.kind,
            url: r.url,
            stored_secret: r.secret,
            events: r.events,
            active: r.active,
        }
    }
}

#[derive(sqlx::FromRow)]
struct DeliveryRow {
    id: Uuid,
    org_id: Uuid,
    webhook_id: Uuid,
    event: String,
    event_id: Uuid,
    attempt: i32,
    status: String,
    response_status: Option<i32>,
    response_ms: Option<i32>,
    error: Option<String>,
    created_at: DateTime<Utc>,
    delivered_at: Option<DateTime<Utc>>,
    redelivery_of: Option<Uuid>,
    next_retry_at: Option<DateTime<Utc>>,
}

impl From<DeliveryRow> for Delivery {
    fn from(r: DeliveryRow) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            webhook_id: r.webhook_id,
            event: r.event,
            event_id: r.event_id,
            attempt: r.attempt,
            status: r.status,
            response_status: r.response_status,
            response_ms: r.response_ms,
            error: r.error,
            created_at: r.created_at,
            delivered_at: r.delivered_at,
            redelivery_of: r.redelivery_of,
            next_retry_at: r.next_retry_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct DetailRow {
    #[sqlx(flatten)]
    delivery: DeliveryRow,
    payload_text: String,
}

/// Os webhooks LIGADOS da organização, na transacção de quem regista o evento.
async fn active_of(conn: &mut PgConnection, org_id: Uuid) -> Result<Vec<Webhook>, sqlx::Error> {
    let rows: Vec<WebhookRow> = sqlx::query_as(&format!(
        "SELECT {WEBHOOK} FROM org_webhooks WHERE org_id = $1 AND active = TRUE"
    ))
    .bind(org_id)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

/// O webhook, se ainda existir e estiver ligado (para repetir uma entrega).
async fn active_by_id(conn: &mut PgConnection, id: Uuid) -> Result<Option<Webhook>, sqlx::Error> {
    let row: Option<WebhookRow> = sqlx::query_as(&format!(
        "SELECT {WEBHOOK} FROM org_webhooks WHERE id = $1 AND active = TRUE"
    ))
    .bind(id)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(Into::into))
}

#[async_trait]
impl WebhookRepository for PgWebhooks {
    async fn list(&self, org_id: Uuid) -> Result<Vec<Webhook>, DomainError> {
        let rows: Vec<WebhookRow> = sqlx::query_as(&format!(
            "SELECT {WEBHOOK} FROM org_webhooks WHERE org_id = $1 ORDER BY created_at"
        ))
        .bind(org_id)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<Webhook>, DomainError> {
        let row: Option<WebhookRow> = sqlx::query_as(&format!(
            "SELECT {WEBHOOK} FROM org_webhooks WHERE id = $1 AND org_id = $2"
        ))
        .bind(id)
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn add(&self, w: Webhook, author: Uuid) -> Result<Webhook, DomainError> {
        let row: WebhookRow = sqlx::query_as(&format!(
            "INSERT INTO org_webhooks (id, org_id, kind, url, secret, events, created_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             RETURNING {WEBHOOK}"
        ))
        .bind(w.id)
        .bind(w.org_id)
        .bind(&w.kind)
        .bind(&w.url)
        .bind(&w.stored_secret)
        .bind(&w.events)
        .bind(author)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.into())
    }

    async fn delete(&self, org_id: Uuid, id: Uuid) -> Result<bool, DomainError> {
        sqlx::query("DELETE FROM org_webhooks WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(org_id)
            .execute(&self.db)
            .await
            .map(|r| r.rows_affected() > 0)
            .map_err(DomainError::internal)
    }

    async fn deliveries(
        &self,
        org_id: Uuid,
        webhook_id: Uuid,
        filter: &DeliveryFilter,
    ) -> Result<Vec<Delivery>, DomainError> {
        let rows: Vec<DeliveryRow> = sqlx::query_as(&format!(
            "SELECT {DELIVERY} FROM webhook_deliveries
              WHERE webhook_id = $1 AND org_id = $2
                AND ($3::text IS NULL OR status = $3)
                AND ($4::timestamptz IS NULL OR (created_at, id) < ($4, $5))
              ORDER BY created_at DESC, id DESC
              LIMIT $6"
        ))
        .bind(webhook_id)
        .bind(org_id)
        .bind(filter.status.map(|s| s.as_str()))
        .bind(filter.after.map(|(at, _)| at))
        .bind(filter.after.map(|(_, id)| id).unwrap_or_default())
        .bind(filter.limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn delivery(
        &self,
        org_id: Uuid,
        webhook_id: Uuid,
        id: Uuid,
    ) -> Result<Option<(Delivery, serde_json::Value)>, DomainError> {
        let row: Option<DetailRow> = sqlx::query_as(&format!(
            "SELECT {DELIVERY}, payload::text AS payload_text FROM webhook_deliveries
              WHERE id = $1 AND webhook_id = $2 AND org_id = $3"
        ))
        .bind(id)
        .bind(webhook_id)
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let Some(row) = row else { return Ok(None) };
        let payload = serde_json::from_str(&row.payload_text).map_err(DomainError::internal)?;
        Ok(Some((row.delivery.into(), payload)))
    }

    async fn requeue(&self, original: &Delivery) -> Result<Delivery, DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        // O ritmo conta-se sob o lock da linha do webhook.
        sqlx::query("SELECT 1 FROM org_webhooks WHERE id = $1 AND org_id = $2 FOR UPDATE")
            .bind(original.webhook_id)
            .bind(original.org_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(DomainError::internal)?
            .ok_or_else(not_found)?;
        let recent: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM webhook_deliveries
              WHERE webhook_id = $1 AND redelivery_of IS NOT NULL
                AND created_at > now() - make_interval(secs => $2)",
        )
        .bind(original.webhook_id)
        .bind(REDELIVERY_WINDOW_SECS as f64)
        .fetch_one(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        check_redelivery_rate(recent)?;
        let row: Option<DeliveryRow> = sqlx::query_as(&format!(
            "INSERT INTO webhook_deliveries (org_id, webhook_id, event, payload, attempt, redelivery_of, event_id)
             SELECT org_id, webhook_id, event, payload, $2, id, event_id
               FROM webhook_deliveries WHERE id = $1
             RETURNING {DELIVERY}"
        ))
        .bind(original.id)
        .bind(next_attempt(original.attempt))
        .fetch_optional(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        // Apagada entretanto (retenção): não há o que reenviar.
        let row = row.ok_or_else(not_found)?;
        // Quem reenvia à mão toma o lugar da repetição agendada: sem isto o
        // destino recebia o evento duas vezes, uma da pessoa e outra do worker.
        sqlx::query("UPDATE webhook_deliveries SET retry_at = NULL WHERE id = $1")
            .bind(original.id)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)?;
        Ok(row.into())
    }
}

/// **Grava as entregas deste evento, na transacção de quem chama.**
///
/// A linha `pending` e a mudança de estado do negócio nascem JUNTAS ou nenhuma:
/// antes, entre o `COMMIT` do evento e o `INSERT` desta linha havia uma janela
/// em que um `SIGTERM` apagava o evento sem deixar rasto
/// (`docs/levantamento-2026-10-07-trabalho-assincrono.md`, trabalho nº3). Por
/// isso o erro PROPAGA-SE: uma entrega não registada não é uma entrega.
///
/// Não envia nada. O envio é DEPOIS do commit — segurar uma transacção aberta
/// durante um HTTP para fora seria trocar um defeito por outro pior.
pub async fn enqueue(
    conn: &mut PgConnection,
    org_id: Uuid,
    event: &Event,
) -> Result<Vec<Attempt>, sqlx::Error> {
    let mut queued = Vec::new();
    for webhook in active_of(&mut *conn, org_id).await? {
        if !webhook.listens_to(event.name) {
            continue;
        }
        let body = webhook.body_for(event);
        // O payload relê-se da base: o primeiro envio e qualquer reenvio mandam
        // os mesmos bytes (a ordem das chaves é a do JSONB).
        let (delivery_id, event_id, stored): (Uuid, Uuid, String) = sqlx::query_as(
            "INSERT INTO webhook_deliveries (org_id, webhook_id, event, payload, attempt)
             VALUES ($1, $2, $3, $4::jsonb, 1)
             RETURNING id, event_id, payload::text",
        )
        .bind(webhook.org_id)
        .bind(webhook.id)
        .bind(event.name)
        .bind(body.to_string())
        .fetch_one(&mut *conn)
        .await?;
        queued.push(Attempt {
            webhook,
            event: event.name.into(),
            payload: serde_json::from_str(&stored).unwrap_or(body),
            delivery_id,
            event_id,
            number: 1,
        });
    }
    Ok(queued)
}

/// O mesmo aviso a várias organizações, na transacção de quem chama.
pub async fn enqueue_all(
    conn: &mut PgConnection,
    orgs: &[Uuid],
    event: &Event,
) -> Result<Vec<Attempt>, sqlx::Error> {
    let mut queued = Vec::new();
    for org_id in orgs {
        queued.extend(enqueue(&mut *conn, *org_id, event).await?);
    }
    Ok(queued)
}

/// Varredor do registo de entregas: dá por falhadas as `pending` abandonadas
/// (o processo morreu a meio) e apaga as mais velhas do que a retenção.
/// Devolve `(abandonadas, apagadas)`.
///
/// Uma abandonada com tentativas por gastar fica agendada para repetir já: o
/// processo que a enviava morreu (reinício, rollout) sem o destino ter dito
/// nada, e é exactamente o caso que o retry existe para cobrir. Pode, raramente,
/// duplicar uma entrega que chegou mas cujo resultado não se chegou a escrever
/// — a entrega é «pelo menos uma vez».
pub async fn sweep_deliveries(db: &PgPool) -> Result<(u64, u64), sqlx::Error> {
    let abandoned = sqlx::query(
        "UPDATE webhook_deliveries
            SET status = 'failed', error = $1, delivered_at = now(),
                retry_at = CASE WHEN attempt < $3 THEN now() END
          WHERE status = 'pending' AND created_at < now() - make_interval(secs => $2)",
    )
    .bind(rules::ABANDONED_ERROR)
    .bind(rules::STALE_PENDING_SECS as f64)
    .bind(rules::MAX_AUTO_ATTEMPTS)
    .execute(db)
    .await?
    .rows_affected();
    let deleted = sqlx::query(
        "DELETE FROM webhook_deliveries WHERE created_at < now() - make_interval(days => $1)",
    )
    .bind(rules::RETENTION_DAYS as i32)
    .execute(db)
    .await?
    .rows_affected();
    Ok((abandoned, deleted))
}

/// Quantas repetições um passo do worker reclama de uma vez. Um destino que
/// volta depois de uma hora de queda recebe-as em lotes, não numa rajada só.
const RETRY_BATCH: i64 = 50;

/// As entregas cujo `retry_at` já passou.
///
/// Reclamar e inserir a tentativa seguinte é UMA transacção: `FOR UPDATE SKIP
/// LOCKED` deixa dois nós varrerem ao mesmo tempo sem pegarem na mesma linha, e
/// o `retry_at` só se limpa com a linha nova já inserida — se o processo morrer
/// a meio, a transacção desfaz-se e a repetição continua agendada. O envio
/// vem DEPOIS do commit, para não segurar locks durante HTTP. Se o processo
/// morrer entre o commit e o resultado, a linha nova fica `pending` e o
/// varredor (`sweep_deliveries`) agenda-a outra vez.
///
/// A repetição é uma linha nova com `redelivery_of`, como o reenvio manual: o
/// registo conta a história. Um webhook apagado ou desligado entretanto acaba
/// aqui a repetição, sem erro.
///
/// A entrega é «pelo menos uma vez» e sem ordem: uma repetição pode chegar
/// depois de eventos mais recentes. O corpo é o mesmo bit a bit; o
/// `X-Delonix-Delivery` é novo por tentativa e o `X-Delonix-Event-Id` é o mesmo.
/// A fila das repetições, declarada uma vez.
///
/// **Esta era a implementação de referência** — a única do repositório com
/// backoff, espalhamento, classificação da falha e justiça entre organizações.
/// A peça comum (`delonix_meet_core::jobs`) foi desenhada a partir dela, e esta
/// migração é a última, de propósito: só se mexe no que funciona depois de a
/// peça provar que faz tudo o que ele fazia.
///
/// O que a declaração substitui é o SQL, não o comportamento. A repartição por
/// organização (`tenant_column`) é a mesma `row_number() OVER (PARTITION BY
/// org_id …)` que estava aqui à mão, e é a razão por que a peça a tem: era a
/// única boa ideia da casa nesta matéria e passou a estar ao alcance das sete.
///
/// O `claim_set` é só `retry_at = NULL` — a linha da tentativa SEGUINTE é
/// inserida por quem chama, **dentro da mesma transacção** (ver
/// `store::jobs::claim_in`): limpar o `retry_at` e criar a linha nova têm de ser
/// atómicos, senão uma morte entre as duas perde a repetição.
const FILA: Queue = Queue {
    name: "webhook_retry",
    table: "webhook_deliveries",
    id_column: "id",
    ready_when: "status = 'failed' AND retry_at IS NOT NULL AND retry_at <= now()",
    claim_set: "retry_at = NULL",
    returning: "id, webhook_id, event, payload::text AS payload, attempt, event_id",
    order_by: "retry_at",
    tenant_column: Some("org_id"),
    batch: RETRY_BATCH,
};

/// Uma entrega reivindicada para repetir.
#[derive(sqlx::FromRow)]
struct DueRow {
    id: Uuid,
    webhook_id: Uuid,
    event: String,
    payload: String,
    attempt: i32,
    event_id: Uuid,
}

async fn claim_due(db: &PgPool) -> Result<Vec<Attempt>, sqlx::Error> {
    let mut tx = db.begin().await?;
    // A transacção é NOSSA e fica aberta: a reivindicação limpa o `retry_at` e
    // a linha da tentativa seguinte insere-se aqui dentro. Separá-las perdia a
    // repetição se o processo morresse no meio.
    let retry = Retry {
        max_attempts: rules::MAX_AUTO_ATTEMPTS,
        delays: &[],
        jitter: 0.0,
    };
    let due: Vec<DueRow> = crate::jobs::claim_in(&mut tx, &FILA, &retry, None).await?;
    let mut next = Vec::with_capacity(due.len());
    for row in due {
        let Some(webhook) = active_by_id(&mut tx, row.webhook_id).await? else {
            continue;
        };
        let Ok(payload) = serde_json::from_str(&row.payload) else {
            continue;
        };
        let number = next_attempt(row.attempt);
        let delivery_id = sqlx::query_scalar(
            "INSERT INTO webhook_deliveries (org_id, webhook_id, event, payload, attempt, redelivery_of, event_id)
             SELECT org_id, webhook_id, event, payload, $2, id, event_id
               FROM webhook_deliveries WHERE id = $1
             RETURNING id",
        )
        .bind(row.id)
        .bind(number)
        .fetch_one(&mut *tx)
        .await?;
        next.push(Attempt {
            webhook,
            event: row.event,
            payload,
            delivery_id,
            event_id: row.event_id,
            number,
        });
    }
    tx.commit().await?;
    Ok(next)
}

#[async_trait]
impl DeliveryLog for PgWebhooks {
    async fn close(&self, delivery_id: Uuid, c: &Closing) -> Result<(), DomainError> {
        // `status = 'pending'`: se o varredor já a deu por abandonada, o
        // resultado tardio não a reescreve. O espalhamento (±20%) impede um
        // destino que volta de levar, no mesmo segundo, tudo o que falhou junto.
        sqlx::query(
            "UPDATE webhook_deliveries
                SET status = $2, response_status = $3, response_ms = $4, error = $5, delivered_at = now(),
                    retry_at = CASE WHEN $6::float8 IS NULL THEN NULL
                                    ELSE now() + make_interval(secs => $6::float8 * (0.8 + random() * 0.4)) END
              WHERE id = $1 AND status = 'pending'",
        )
        .bind(delivery_id)
        .bind(c.status.as_str())
        .bind(c.response_status)
        .bind(c.response_ms)
        .bind(&c.error)
        .bind(c.retry_in_secs.map(|s| s as f64))
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    async fn claim_due(&self) -> Result<Vec<Attempt>, DomainError> {
        claim_due(&self.db).await.map_err(DomainError::internal)
    }
}
