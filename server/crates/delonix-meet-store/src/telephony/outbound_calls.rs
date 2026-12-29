//! Adaptador Postgres das chamadas para fora.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    cost::sum_by_currency,
    money::{Currency, Money},
    outbound_calls::{
        CallCursor, CallStep, NewOutboundCall, OutboundCallEntry, OutboundCallRepository,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

const COLUMNS: &str = "id, purpose, room_code, to_number, status, trunk_ids, rule_position,
    record, emergency, answer_latency_ms, hangup_cause, error, created_at, answered_at, billsec,
    finished_at";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    purpose: String,
    room_code: Option<String>,
    to_number: String,
    status: String,
    trunk_ids: Vec<Uuid>,
    rule_position: Option<i32>,
    record: bool,
    emergency: bool,
    answer_latency_ms: Option<i64>,
    hangup_cause: Option<String>,
    error: Option<String>,
    created_at: DateTime<Utc>,
    answered_at: Option<DateTime<Utc>>,
    billsec: Option<i32>,
    finished_at: Option<DateTime<Utc>>,
}

impl From<Row> for OutboundCallEntry {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            purpose: r.purpose,
            room_code: r.room_code,
            to_number: r.to_number,
            status: r.status,
            trunk_ids: r.trunk_ids,
            rule_position: r.rule_position,
            record: r.record,
            emergency: r.emergency,
            answer_latency_ms: r.answer_latency_ms,
            hangup_cause: r.hangup_cause,
            error: r.error,
            created_at: r.created_at,
            answered_at: r.answered_at,
            billsec: r.billsec,
            finished_at: r.finished_at,
        }
    }
}

pub struct PgOutboundCalls {
    pub db: PgPool,
}

#[async_trait]
impl OutboundCallRepository for PgOutboundCalls {
    async fn insert(&self, new: &NewOutboundCall) -> Result<OutboundCallEntry, DomainError> {
        let row: Row = sqlx::query_as(&format!(
            "INSERT INTO telephony_outbound_calls
                (id, org_id, created_by, purpose, room_code, to_number, status, trunk_ids,
                 rule_position, record, emergency)
             VALUES ($1,$2,$3,$4,$5,$6,'dialing',$7,$8,$9,false)
             RETURNING {COLUMNS}"
        ))
        .bind(new.id)
        .bind(new.org_id)
        .bind(new.created_by)
        .bind(new.purpose.as_str())
        .bind(new.purpose.room_code())
        .bind(&new.to_number)
        .bind(&new.trunk_ids)
        .bind(new.rule_position)
        .bind(new.record)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.into())
    }

    async fn apply(&self, id: Uuid, step: &CallStep) -> Result<(), DomainError> {
        let query = match step {
            CallStep::Ringing => sqlx::query(
                "UPDATE telephony_outbound_calls SET status = 'ringing'
                  WHERE id = $1 AND status = 'dialing'",
            )
            .bind(id),
            CallStep::Answered { latency_ms } => sqlx::query(
                "UPDATE telephony_outbound_calls
                    SET status = 'answered', answer_latency_ms = $2, answered_at = now()
                  WHERE id = $1 AND status IN ('dialing','ringing')",
            )
            .bind(id)
            .bind(latency_ms),
            CallStep::Ended {
                status,
                cause,
                billsec,
            } => sqlx::query(
                "UPDATE telephony_outbound_calls
                    SET status = $2, hangup_cause = $3, billsec = $4, finished_at = now()
                  WHERE id = $1 AND finished_at IS NULL",
            )
            .bind(id)
            .bind(status)
            .bind(cause)
            .bind(billsec),
            CallStep::Failed { error } => sqlx::query(
                "UPDATE telephony_outbound_calls
                    SET status = 'failed', error = $2, finished_at = now()
                  WHERE id = $1 AND status IN ('dialing','ringing')",
            )
            .bind(id)
            .bind(error),
        };
        let done = query.execute(&self.db).await;
        done.map(|_| ()).map_err(DomainError::internal)
    }

    async fn finish_stale(&self, org: Option<Uuid>) -> Result<u64, DomainError> {
        let done = sqlx::query(
            "UPDATE telephony_outbound_calls
                SET status = 'failed', error = 'o servidor reiniciou antes do resultado',
                    finished_at = now()
              WHERE ($1::uuid IS NULL OR org_id = $1) AND status IN ('dialing','ringing')
                AND created_at < now() - interval '5 minutes'",
        )
        .bind(org)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(done.rows_affected())
    }

    async fn tests(
        &self,
        org: Uuid,
        after: Option<CallCursor>,
        limit: i64,
    ) -> Result<Vec<OutboundCallEntry>, DomainError> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM telephony_outbound_calls
              WHERE org_id = $1 AND purpose = 'quick_test'
                AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3))
              ORDER BY created_at DESC, id DESC LIMIT $4"
        ))
        .bind(org)
        .bind(after.map(|c| c.at))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn test(&self, org: Uuid, id: Uuid) -> Result<Option<OutboundCallEntry>, DomainError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM telephony_outbound_calls
              WHERE id = $1 AND org_id = $2 AND purpose = 'quick_test'"
        ))
        .bind(id)
        .bind(org)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn room_costs(
        &self,
        org: Uuid,
        room_code: &str,
        since: DateTime<Utc>,
    ) -> Result<Vec<Money>, DomainError> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT SUM(cost_e4)::bigint, cost_currency FROM telephony_call_records
              WHERE org_id = $1 AND room_code = $2 AND started_at >= $3 AND cost_e4 IS NOT NULL
              GROUP BY cost_currency",
        )
        .bind(org)
        .bind(room_code)
        .bind(since)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let costs = rows.into_iter();
        let costs = costs.map(|(e4, currency)| Ok(Money::new(e4, Currency::parse(&currency)?)));
        Ok(sum_by_currency(
            costs.collect::<Result<Vec<_>, DomainError>>()?,
        ))
    }
}
