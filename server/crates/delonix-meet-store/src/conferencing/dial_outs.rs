//! Adaptador Postgres das chamadas que uma sala faz sair.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::{
    channels::DialOutStatus,
    dial_outs::{
        DialOut, DialOutCursor, DialOutRepository, DialTarget, LiveDialOut, NewDialOut, Transition,
        STALE_SECS,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

const SELECT: &str = "SELECT d.id, d.room_code, d.extension_id, e.extension, d.display_name,
        d.status, d.failure_code, d.created_at, d.answered_at, d.ended_at, d.billsec
   FROM room_dial_outs d LEFT JOIN voice_extensions e ON e.id = d.extension_id";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    room_code: String,
    extension_id: Option<Uuid>,
    extension: Option<String>,
    display_name: Option<String>,
    status: String,
    failure_code: Option<String>,
    created_at: DateTime<Utc>,
    answered_at: Option<DateTime<Utc>>,
    ended_at: Option<DateTime<Utc>>,
    billsec: Option<i32>,
}

impl From<Row> for DialOut {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            room_code: r.room_code,
            extension_id: r.extension_id,
            extension: r.extension,
            display_name: r.display_name,
            status: r.status,
            failure_code: r.failure_code,
            created_at: r.created_at,
            answered_at: r.answered_at,
            ended_at: r.ended_at,
            billsec: r.billsec,
        }
    }
}

pub struct PgDialOuts {
    pub db: PgPool,
}

#[async_trait]
impl DialOutRepository for PgDialOuts {
    async fn target(&self, extension: Uuid) -> Result<Option<DialTarget>, DomainError> {
        let row: Option<(Uuid, String, String, bool)> = sqlx::query_as(
            "SELECT org_id, sip_username, extension, active FROM voice_extensions WHERE id = $1",
        )
        .bind(extension)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(
            row.map(|(org_id, sip_username, extension, active)| DialTarget {
                org_id,
                sip_username,
                extension,
                active,
            }),
        )
    }

    async fn finish_stale(&self, room: Option<Uuid>) -> Result<u64, DomainError> {
        let done = sqlx::query(
            "UPDATE room_dial_outs
                SET status = 'failed', failure_code = 'stale', ended_at = now()
              WHERE ($1::uuid IS NULL OR room_id = $1)
                AND status IN ('queued','dialing','ringing')
                AND created_at < now() - make_interval(secs => $2)",
        )
        .bind(room)
        .bind(STALE_SECS as f64)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(done.rows_affected())
    }

    async fn live(&self, room: Uuid) -> Result<i64, DomainError> {
        sqlx::query_scalar(
            "SELECT count(*) FROM room_dial_outs
              WHERE room_id = $1 AND status IN ('queued','dialing','ringing','in_call')",
        )
        .bind(room)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn insert(&self, new: &NewDialOut) -> Result<bool, DomainError> {
        let inserted = sqlx::query(
            "INSERT INTO room_dial_outs
                (id, org_id, room_id, room_code, kind, channel, extension_id, display_name,
                 status, telephony_call_id, requested_by)
             VALUES ($1, $2, $3, $4, 'voice', 'phone', $5,
                     COALESCE(NULLIF((SELECT label FROM voice_extensions WHERE id = $5), ''), $6),
                     'queued', $7, $8)",
        )
        .bind(new.id)
        .bind(new.org_id)
        .bind(new.room_id)
        .bind(&new.room_code)
        .bind(new.extension_id)
        .bind(&new.extension)
        .bind(new.call_id)
        .bind(new.requested_by)
        .execute(&self.db)
        .await;
        match inserted {
            Ok(_) => Ok(true),
            Err(sqlx::Error::Database(e))
                if e.constraint() == Some("room_dial_outs_ramal_vivo_uidx") =>
            {
                Ok(false)
            }
            Err(e) => Err(DomainError::internal(e)),
        }
    }

    async fn apply(&self, id: Uuid, change: &Transition) -> Result<bool, DomainError> {
        let done = sqlx::query(
            "UPDATE room_dial_outs
                SET status = $2,
                    failure_code = COALESCE($3, failure_code),
                    answered_at = CASE WHEN $2 = 'in_call' THEN now() ELSE answered_at END,
                    ended_at = CASE WHEN $4 THEN now() ELSE ended_at END,
                    billsec = COALESCE($5, billsec)
              WHERE id = $1 AND status = ANY($6)",
        )
        .bind(id)
        .bind(change.to.as_str())
        .bind(&change.failure_code)
        .bind(change.to.is_final())
        .bind(change.billsec.map(|b| b as i32))
        .bind(change.from())
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(done.rows_affected() == 1)
    }

    async fn status(&self, id: Uuid) -> Result<Option<DialOutStatus>, DomainError> {
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM room_dial_outs WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(status.as_deref().and_then(DialOutStatus::parse))
    }

    async fn in_room(&self, room: Uuid, id: Uuid) -> Result<Option<LiveDialOut>, DomainError> {
        let row: Option<(String, Option<Uuid>, Uuid)> = sqlx::query_as(
            "SELECT status, telephony_call_id, org_id FROM room_dial_outs
              WHERE id = $1 AND room_id = $2",
        )
        .bind(id)
        .bind(room)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(status, call_id, org_id)| LiveDialOut {
            status: DialOutStatus::parse(&status).unwrap_or(DialOutStatus::Failed),
            call_id,
            org_id,
        }))
    }

    async fn one(&self, room: Uuid, id: Uuid) -> Result<Option<DialOut>, DomainError> {
        let row: Option<Row> =
            sqlx::query_as(&format!("{SELECT} WHERE d.id = $1 AND d.room_id = $2"))
                .bind(id)
                .bind(room)
                .fetch_optional(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn page(
        &self,
        room: Uuid,
        after: Option<DialOutCursor>,
        limit: i64,
    ) -> Result<Vec<DialOut>, DomainError> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "{SELECT} WHERE d.room_id = $1
                AND ($2::timestamptz IS NULL OR (d.created_at, d.id) < ($2, $3))
              ORDER BY d.created_at DESC, d.id DESC LIMIT $4"
        ))
        .bind(room)
        .bind(after.map(|c| c.at))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn callee(
        &self,
        call_id: Uuid,
        room_code: &str,
    ) -> Result<Option<(String, Option<Uuid>)>, DomainError> {
        sqlx::query_as(
            "SELECT COALESCE(NULLIF(e.label, ''), u.display_name, u.username, e.extension),
                    e.member_id
               FROM room_dial_outs d
               JOIN voice_extensions e ON e.id = d.extension_id
               LEFT JOIN users u ON u.id = e.member_id
              WHERE d.telephony_call_id = $1 AND d.room_code = $2 AND e.active",
        )
        .bind(call_id)
        .bind(room_code)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}
