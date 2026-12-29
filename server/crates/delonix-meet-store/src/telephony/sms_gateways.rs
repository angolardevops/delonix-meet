//! Adaptador Postgres dos gateways de SMS e das contagens do dia.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    money::{Currency, Money},
    sms_gateways::{
        Candidate, DeviceActivity, Gateway, NewGateway, OperatorActivity, SmsActivityRepository,
        SmsDevice, SmsGatewayRepository, Totals, ONLINE_WINDOW_SECS,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct GatewayRow {
    id: Uuid,
    name: String,
    prefix: String,
    created_at: DateTime<Utc>,
    last_seen_at: Option<DateTime<Utc>>,
    online: bool,
}

#[derive(sqlx::FromRow)]
struct DeviceRow {
    id: Uuid,
    gateway_id: Uuid,
    gateway_name: String,
    device_key: String,
    vendor_id: String,
    product_id: String,
    manufacturer: Option<String>,
    product: Option<String>,
    serial: Option<String>,
    kind: String,
    transport: String,
    port: Option<String>,
    capable: bool,
    reason: Option<String>,
    operator_name: Option<String>,
    signal_percent: Option<i32>,
    last_seen_at: DateTime<Utc>,
    online: bool,
    selected: bool,
}

#[derive(sqlx::FromRow)]
struct ActivityRow {
    id: Uuid,
    gateway_name: String,
    manufacturer: Option<String>,
    product: Option<String>,
    kind: String,
    capable: bool,
    reason: Option<String>,
    operator_name: Option<String>,
    online: bool,
    selected: bool,
    battery_percent: Option<i32>,
    balance_e4: Option<i64>,
    balance_currency: Option<String>,
    balance_at: Option<DateTime<Utc>>,
    sent_today: i64,
    failed_today: i64,
}

impl From<ActivityRow> for DeviceActivity {
    fn from(r: ActivityRow) -> Self {
        let currency = r.balance_currency.as_deref();
        let currency = currency.and_then(|c| Currency::parse(c).ok());
        Self {
            id: r.id,
            gateway_name: r.gateway_name,
            manufacturer: r.manufacturer,
            product: r.product,
            kind: r.kind,
            capable: r.capable,
            reason: r.reason,
            operator_name: r.operator_name,
            online: r.online,
            selected: r.selected,
            battery_percent: r.battery_percent,
            balance_at: r.balance_at,
            sent_today: r.sent_today,
            failed_today: r.failed_today,
            balance: r.balance_e4.zip(currency).map(|(e4, c)| Money::new(e4, c)),
        }
    }
}

pub struct PgSmsGateways {
    pub db: PgPool,
}

#[async_trait]
impl SmsGatewayRepository for PgSmsGateways {
    async fn gateways(&self, org: Uuid) -> Result<Vec<Gateway>, DomainError> {
        let rows: Vec<GatewayRow> = sqlx::query_as(
            "SELECT id, name, token_prefix AS prefix, created_at, last_seen_at,
                    COALESCE(last_seen_at > now() - make_interval(secs => $2), false) AS online
             FROM sms_gateway WHERE org_id = $1 AND revoked_at IS NULL
             ORDER BY created_at",
        )
        .bind(org)
        .bind(ONLINE_WINDOW_SECS as f64)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let gateway = |r: GatewayRow| Gateway {
            id: r.id,
            name: r.name,
            prefix: r.prefix,
            created_at: r.created_at,
            last_seen_at: r.last_seen_at,
            online: r.online,
        };
        Ok(rows.into_iter().map(gateway).collect())
    }

    async fn create(&self, new: &NewGateway) -> Result<Uuid, DomainError> {
        sqlx::query_scalar(
            "INSERT INTO sms_gateway (org_id, name, token_prefix, token_hash, created_by)
             VALUES ($1, $2, $3, $4, $5) RETURNING id",
        )
        .bind(new.org_id)
        .bind(&new.name)
        .bind(&new.prefix)
        .bind(&new.token_hash)
        .bind(new.created_by)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn revoke(&self, org: Uuid, gateway: Uuid) -> Result<bool, DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        let done = sqlx::query(
            "UPDATE sms_gateway SET revoked_at = now()
             WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL",
        )
        .bind(gateway)
        .bind(org)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        if done.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM sms_device WHERE gateway_id = $1")
            .bind(gateway)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)?;
        Ok(true)
    }

    async fn devices(&self, org: Uuid) -> Result<Vec<SmsDevice>, DomainError> {
        let rows: Vec<DeviceRow> = sqlx::query_as(
            "SELECT d.id, d.gateway_id, g.name AS gateway_name, d.device_key, d.vendor_id,
                    d.product_id, d.manufacturer, d.product, d.serial, d.kind, d.transport,
                    d.port, d.capable, d.reason, d.operator_name, d.signal_percent,
                    d.last_seen_at,
                    d.last_seen_at > now() - make_interval(secs => $2) AS online,
                    COALESCE(r.device_id = d.id, false) AS selected
             FROM sms_device d
             JOIN sms_gateway g ON g.id = d.gateway_id AND g.revoked_at IS NULL
             LEFT JOIN sms_org_route r ON r.org_id = d.org_id
             WHERE d.org_id = $1
             ORDER BY d.last_seen_at DESC",
        )
        .bind(org)
        .bind(ONLINE_WINDOW_SECS as f64)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let device = |r: DeviceRow| SmsDevice {
            id: r.id,
            gateway_id: r.gateway_id,
            gateway_name: r.gateway_name,
            device_key: r.device_key,
            vendor_id: r.vendor_id,
            product_id: r.product_id,
            manufacturer: r.manufacturer,
            product: r.product,
            serial: r.serial,
            kind: r.kind,
            transport: r.transport,
            port: r.port,
            capable: r.capable,
            reason: r.reason,
            operator_name: r.operator_name,
            signal_percent: r.signal_percent,
            last_seen_at: r.last_seen_at,
            online: r.online,
            selected: r.selected,
        };
        Ok(rows.into_iter().map(device).collect())
    }

    async fn route(&self, org: Uuid) -> Result<Option<Uuid>, DomainError> {
        let device: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT device_id FROM sms_org_route WHERE org_id = $1")
                .bind(org)
                .fetch_optional(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(device.flatten())
    }

    async fn candidate(&self, org: Uuid, device: Uuid) -> Result<Option<Candidate>, DomainError> {
        let row: Option<(bool, Option<String>)> = sqlx::query_as(
            "SELECT d.capable, d.reason FROM sms_device d
             JOIN sms_gateway g ON g.id = d.gateway_id AND g.revoked_at IS NULL
             WHERE d.id = $1 AND d.org_id = $2",
        )
        .bind(device)
        .bind(org)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(capable, reason)| Candidate { capable, reason }))
    }

    async fn set_route(
        &self,
        org: Uuid,
        device: Option<Uuid>,
        by: Uuid,
    ) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO sms_org_route (org_id, device_id, updated_by, updated_at)
             VALUES ($1, $2, $3, now())
             ON CONFLICT (org_id) DO UPDATE
             SET device_id = EXCLUDED.device_id, updated_by = EXCLUDED.updated_by,
                 updated_at = now()",
        )
        .bind(org)
        .bind(device)
        .bind(by)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }
}

#[async_trait]
impl SmsActivityRepository for PgSmsGateways {
    async fn day_start(&self) -> Result<DateTime<Utc>, DomainError> {
        sqlx::query_scalar(
            "SELECT date_trunc('day', now() AT TIME ZONE 'Africa/Luanda')
                    AT TIME ZONE 'Africa/Luanda'",
        )
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn by_device(
        &self,
        org: Uuid,
        since: DateTime<Utc>,
    ) -> Result<Vec<DeviceActivity>, DomainError> {
        let rows: Vec<ActivityRow> = sqlx::query_as(
            "SELECT d.id, g.name AS gateway_name, d.manufacturer, d.product, d.kind, d.capable,
                    d.reason, d.operator_name,
                    d.last_seen_at > now() - make_interval(secs => $2) AS online,
                    COALESCE(r.device_id = d.id, false) AS selected,
                    d.battery_percent, d.balance_e4, d.balance_currency, d.balance_at,
                    (SELECT COUNT(*) FROM sms_message m
                      WHERE m.device_id = d.id AND m.status = 'sent'
                        AND m.created_at >= $3) AS sent_today,
                    (SELECT COUNT(*) FROM sms_message m
                      WHERE m.device_id = d.id AND m.status = 'failed'
                        AND m.created_at >= $3) AS failed_today
               FROM sms_device d
               JOIN sms_gateway g ON g.id = d.gateway_id AND g.revoked_at IS NULL
               LEFT JOIN sms_org_route r ON r.org_id = d.org_id
              WHERE d.org_id = $1
              ORDER BY selected DESC, d.last_seen_at DESC
              LIMIT 50",
        )
        .bind(org)
        .bind(ONLINE_WINDOW_SECS as f64)
        .bind(since)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn by_operator(
        &self,
        org: Uuid,
        since: DateTime<Utc>,
    ) -> Result<Vec<OperatorActivity>, DomainError> {
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT operator,
                    COUNT(*) FILTER (WHERE status = 'sent'),
                    COUNT(*) FILTER (WHERE status = 'failed')
               FROM sms_message
              WHERE org_id = $1 AND route = 'operator' AND created_at >= $2
                AND operator IS NOT NULL
              GROUP BY operator",
        )
        .bind(org)
        .bind(since)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let activity = |(operator, sent, failed)| OperatorActivity {
            operator,
            sent,
            failed,
        };
        Ok(rows.into_iter().map(activity).collect())
    }

    async fn totals(&self, org: Uuid, since: DateTime<Utc>) -> Result<Totals, DomainError> {
        let (sent_today, failed_today, queued) = sqlx::query_as(
            "SELECT COUNT(*) FILTER (WHERE status = 'sent' AND created_at >= $2),
                    COUNT(*) FILTER (WHERE status = 'failed' AND created_at >= $2),
                    COUNT(*) FILTER (WHERE status IN ('queued','claimed'))
               FROM sms_message WHERE org_id = $1",
        )
        .bind(org)
        .bind(since)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(Totals {
            sent_today,
            failed_today,
            queued,
        })
    }
}
