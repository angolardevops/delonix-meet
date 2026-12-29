//! Adaptador Postgres do registo das chamadas.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    call_log::{
        Billable, CallLog, CallRecord, DollarRate, Month, RecordCursor, RecordFilter, USAGE_TZ,
    },
    money::{Currency, Money},
};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgCallLog {
    pub db: PgPool,
}

#[derive(sqlx::FromRow)]
struct RecordRow {
    id: Uuid,
    direction: String,
    from_number: String,
    to_number: String,
    trunk_id: Option<Uuid>,
    trunk_name: Option<String>,
    room_code: Option<String>,
    destination_label: Option<String>,
    outcome: String,
    hangup_cause: Option<String>,
    started_at: DateTime<Utc>,
    answered_at: Option<DateTime<Utc>>,
    ended_at: DateTime<Utc>,
    duration_secs: i32,
    billsec: i32,
    recorded: bool,
    emergency: bool,
    cost_reason: Option<String>,
    cost_e4: Option<i64>,
    cost_currency: Option<String>,
}

#[derive(sqlx::FromRow)]
struct BillableRow {
    trunk_id: Option<Uuid>,
    started_at: DateTime<Utc>,
    billsec: i32,
    cost_e4: Option<i64>,
    cost_currency: Option<String>,
}

fn money(amount_e4: Option<i64>, currency: Option<&str>) -> Option<Money> {
    let currency = Currency::parse(currency?).ok()?;
    Some(Money::new(amount_e4?, currency))
}

#[async_trait]
impl CallLog for PgCallLog {
    async fn records(
        &self,
        org: Uuid,
        filter: &RecordFilter,
        after: Option<&RecordCursor>,
        limit: i64,
    ) -> Result<Vec<CallRecord>, DomainError> {
        let rows: Vec<RecordRow> = sqlx::query_as(
            "SELECT c.id, c.direction, c.from_number, c.to_number, c.trunk_id, t.name AS trunk_name,
                    c.room_code, c.destination_label, c.outcome, c.hangup_cause, c.started_at,
                    c.answered_at, c.ended_at, c.duration_secs, c.billsec, c.recorded, c.emergency,
                    c.cost_reason, c.cost_e4, c.cost_currency
               FROM telephony_call_records c
               LEFT JOIN telephony_trunks t ON t.id = c.trunk_id AND t.org_id = c.org_id
              WHERE c.org_id = $1
                AND ($2::text IS NULL OR c.direction = $2)
                AND ($3::uuid IS NULL OR c.trunk_id = $3)
                AND ($4::text IS NULL OR c.outcome = $4)
                AND ($5::timestamptz IS NULL OR c.started_at >= $5)
                AND ($6::timestamptz IS NULL OR c.started_at < $6)
                AND ($7::text IS NULL OR c.room_code = $7)
                AND ($8::timestamptz IS NULL OR (c.started_at, c.id) < ($8, $9))
              ORDER BY c.started_at DESC, c.id DESC
              LIMIT $10",
        )
        .bind(org)
        .bind(&filter.direction)
        .bind(filter.trunk_id)
        .bind(&filter.outcome)
        .bind(filter.since)
        .bind(filter.until)
        .bind(&filter.room_code)
        .bind(after.map(|c| c.at))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let records = rows.into_iter().map(|r| CallRecord {
            cost: money(r.cost_e4, r.cost_currency.as_deref()),
            cost_reason: r.cost_reason,
            id: r.id,
            direction: r.direction,
            from_number: r.from_number,
            to_number: r.to_number,
            trunk_id: r.trunk_id,
            trunk_name: r.trunk_name,
            room_code: r.room_code,
            destination_label: r.destination_label,
            outcome: r.outcome,
            hangup_cause: r.hangup_cause,
            started_at: r.started_at,
            answered_at: r.answered_at,
            ended_at: r.ended_at,
            duration_secs: r.duration_secs,
            billsec: r.billsec,
            recorded: r.recorded,
            emergency: r.emergency,
        });
        Ok(records.collect())
    }

    async fn current_month(&self) -> Result<Month, DomainError> {
        let month: String = sqlx::query_scalar("SELECT to_char(now() AT TIME ZONE $1, 'YYYY-MM')")
            .bind(USAGE_TZ)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Month::parse(&month)
    }

    async fn billable(&self, org: Uuid, month: &Month) -> Result<Vec<Billable>, DomainError> {
        let rows: Vec<BillableRow> = sqlx::query_as(
            "SELECT trunk_id, started_at, billsec, cost_e4, cost_currency
               FROM telephony_call_records
              WHERE org_id = $1 AND direction = 'outbound' AND outcome = 'answered'
                AND started_at >= (($2 || '-01')::date::timestamp AT TIME ZONE $3)
                AND started_at <  ((($2 || '-01')::date + interval '1 month')::timestamp
                                   AT TIME ZONE $3)",
        )
        .bind(org)
        .bind(month.as_str())
        .bind(USAGE_TZ)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let lines = rows.into_iter().map(|r| Billable {
            trunk_id: r.trunk_id,
            started_at: r.started_at,
            billsec: r.billsec,
            cost: money(r.cost_e4, r.cost_currency.as_deref()),
        });
        Ok(lines.collect())
    }

    async fn dollar_rates(&self, org: Uuid) -> Result<Vec<DollarRate>, DomainError> {
        let rows: Vec<(DateTime<Utc>, i64)> = sqlx::query_as(
            "SELECT valid_from, aoa_per_unit_e6 FROM telephony_exchange_rates
              WHERE org_id = $1 AND currency = 'USD' ORDER BY valid_from",
        )
        .bind(org)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let rates = rows.into_iter().map(|(valid_from, aoa)| DollarRate {
            valid_from,
            aoa_per_unit_e6: aoa,
        });
        Ok(rates.collect())
    }

    async fn trunk_names(&self, org: Uuid) -> Result<Vec<(Uuid, String)>, DomainError> {
        sqlx::query_as("SELECT id, name FROM telephony_trunks WHERE org_id = $1")
            .bind(org)
            .fetch_all(&self.db)
            .await
            .map_err(DomainError::internal)
    }
}
