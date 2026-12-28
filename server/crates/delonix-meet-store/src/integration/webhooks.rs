//! Adaptador Postgres dos webhooks e do registo das entregas.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    integration::{
        webhook_delivery::{check_redelivery_rate, next_attempt, REDELIVERY_WINDOW_SECS},
        webhooks::{Delivery, DeliveryFilter, Webhook, WebhookRepository},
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
pub async fn active_of(conn: &mut PgConnection, org_id: Uuid) -> Result<Vec<Webhook>, sqlx::Error> {
    let rows: Vec<WebhookRow> = sqlx::query_as(&format!(
        "SELECT {WEBHOOK} FROM org_webhooks WHERE org_id = $1 AND active = TRUE"
    ))
    .bind(org_id)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

/// O webhook, se ainda existir e estiver ligado (para repetir uma entrega).
pub async fn active_by_id(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<Webhook>, sqlx::Error> {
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
