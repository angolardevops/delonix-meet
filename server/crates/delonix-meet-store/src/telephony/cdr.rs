//! Adaptador Postgres da entrada de registos de chamada.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    cdr::{CallLedger, NewCallRecord, Stored},
    ports::Direction,
};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgCallLedger {
    pub db: PgPool,
}

/// A coluna é de 32 bits; uma chamada maior do que isso fica no máximo.
fn seconds(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

#[async_trait]
impl CallLedger for PgCallLedger {
    async fn org_exists(&self, org: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM organizations WHERE id = $1)")
            .bind(org)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn org_of_voice_room(&self, room: Uuid) -> Result<Option<Uuid>, DomainError> {
        sqlx::query_scalar("SELECT org_id FROM voice_room WHERE id = $1")
            .bind(room)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn trunk_belongs(&self, org: Uuid, trunk: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM telephony_trunks WHERE id = $1 AND org_id = $2)",
        )
        .bind(trunk)
        .bind(org)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn store(&self, record: &NewCallRecord<'_>) -> Result<Stored, DomainError> {
        let (d, billing) = (record.call, &record.billing);
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO telephony_call_records
            (id, org_id, source, source_call_id, outbound_call_id, direction, from_number, to_number,
             trunk_id, room_code, destination_label, outcome, hangup_cause, started_at, answered_at,
             ended_at, duration_secs, billsec, recorded, emergency, rule_position, jitter_ms,
             loss_pct, mos, cost_e4, cost_currency, price_id, cost_reason)
         VALUES ($1,$2,'freeswitch',$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,
                 $20,$21,$22,$23,$24,$25,$26,$27)
         ON CONFLICT (source, source_call_id) DO NOTHING
         RETURNING id",
        )
        .bind(record.id)
        .bind(record.org_id)
        .bind(&d.source_call_id)
        .bind(d.call_id)
        .bind(match d.direction {
            Direction::Inbound => "inbound",
            Direction::Outbound => "outbound",
        })
        .bind(&d.from_number)
        .bind(&d.to_number)
        .bind(record.trunk_id)
        .bind(&d.room_code)
        .bind(&d.destination_label)
        .bind(d.outcome.as_str())
        .bind(&d.hangup_cause)
        .bind(d.started_at)
        .bind(d.answered_at)
        .bind(d.ended_at)
        .bind(seconds(d.duration_secs))
        .bind(seconds(d.billsec))
        .bind(d.recorded && !d.emergency)
        .bind(d.emergency)
        .bind(d.rule_position)
        .bind(d.jitter_ms)
        .bind(d.loss_pct)
        .bind(d.mos)
        .bind(billing.cost.map(|c| c.amount_e4))
        .bind(billing.cost.map(|c| c.currency.as_str()))
        .bind(billing.price_id)
        .bind(billing.reason)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        if let Some(id) = inserted {
            return Ok(Stored {
                id,
                duplicate: false,
            });
        }
        let id = sqlx::query_scalar(
            "SELECT id FROM telephony_call_records
              WHERE source = 'freeswitch' AND source_call_id = $1",
        )
        .bind(&d.source_call_id)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(Stored {
            id,
            duplicate: true,
        })
    }
}
