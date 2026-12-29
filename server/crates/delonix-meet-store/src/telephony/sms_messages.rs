//! Adaptador Postgres das mensagens de SMS.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    sms_gateways::ONLINE_WINDOW_SECS,
    sms_messages::{NewSms, SmsMessage, SmsMessageRepository},
    sms_sending::SmsSendingRepository,
};
use sqlx::PgPool;
use uuid::Uuid;

const COLUMNS: &str = "id, to_e164, body, encoding, segments, route, operator, device_id,
     status, error, provider_ref, created_at, sent_at, purpose, recipient_user_id, meeting_id,
     created_by";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    #[sqlx(rename = "to_e164")]
    to: String,
    body: String,
    encoding: String,
    segments: i32,
    route: String,
    operator: Option<String>,
    device_id: Option<Uuid>,
    status: String,
    error: Option<String>,
    provider_ref: Option<String>,
    created_at: DateTime<Utc>,
    sent_at: Option<DateTime<Utc>>,
    purpose: String,
    recipient_user_id: Option<Uuid>,
    meeting_id: Option<Uuid>,
    created_by: Option<Uuid>,
}

impl From<Row> for SmsMessage {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            to: r.to,
            body: r.body,
            encoding: r.encoding,
            segments: r.segments,
            route: r.route,
            operator: r.operator,
            device_id: r.device_id,
            status: r.status,
            error: r.error,
            provider_ref: r.provider_ref,
            created_at: r.created_at,
            sent_at: r.sent_at,
            purpose: r.purpose,
            recipient_user_id: r.recipient_user_id,
            meeting_id: r.meeting_id,
            created_by: r.created_by,
        }
    }
}

pub struct PgSmsMessages {
    pub db: PgPool,
}

#[async_trait]
impl SmsMessageRepository for PgSmsMessages {
    async fn recent(
        &self,
        org: Uuid,
        sender: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<SmsMessage>, DomainError> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM sms_message
             WHERE org_id = $1 AND ($3::uuid IS NULL OR created_by = $3)
             ORDER BY created_at DESC LIMIT $2"
        ))
        .bind(org)
        .bind(limit)
        .bind(sender)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn find(
        &self,
        org: Uuid,
        id: Uuid,
        sender: Option<Uuid>,
    ) -> Result<Option<SmsMessage>, DomainError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM sms_message
             WHERE id = $1 AND org_id = $2 AND ($3::uuid IS NULL OR created_by = $3)"
        ))
        .bind(id)
        .bind(org)
        .bind(sender)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn by_idempotency_key(
        &self,
        org: Uuid,
        key: &str,
    ) -> Result<Option<SmsMessage>, DomainError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM sms_message WHERE org_id = $1 AND idempotency_key = $2"
        ))
        .bind(org)
        .bind(key)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn enqueue(&self, new: &NewSms) -> Result<Option<SmsMessage>, DomainError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "INSERT INTO sms_message
                 (org_id, created_by, to_e164, body, encoding, segments, route, operator, device_id,
                  idempotency_key, purpose, recipient_user_id, meeting_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
             ON CONFLICT (org_id, idempotency_key) WHERE idempotency_key IS NOT NULL DO NOTHING
             RETURNING {COLUMNS}"
        ))
        .bind(new.org_id)
        .bind(new.created_by)
        .bind(&new.to)
        .bind(&new.body)
        .bind(new.encoding)
        .bind(new.segments)
        .bind(new.route)
        .bind(new.operator)
        .bind(new.device_id)
        .bind(new.idempotency_key.as_deref())
        .bind(new.purpose)
        .bind(new.recipient_user_id)
        .bind(new.meeting_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }
}

#[async_trait]
impl SmsSendingRepository for PgSmsMessages {
    async fn usb_device(&self, org: Uuid) -> Result<Option<Uuid>, DomainError> {
        sqlx::query_scalar(
            "SELECT d.id FROM sms_org_route r
             JOIN sms_device d ON d.id = r.device_id AND d.capable
             JOIN sms_gateway g ON g.id = d.gateway_id AND g.revoked_at IS NULL
             WHERE r.org_id = $1 AND d.last_seen_at > now() - make_interval(secs => $2)",
        )
        .bind(org)
        .bind(ONLINE_WINDOW_SECS as f64)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn sender_name(&self, user: Uuid) -> Result<String, DomainError> {
        sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
            .bind(user)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)
    }
}
