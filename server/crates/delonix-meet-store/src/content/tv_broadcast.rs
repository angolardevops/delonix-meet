//! Adaptador Postgres das emissões dos canais de TV.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::tv_broadcast::{
    Broadcast, BroadcastRepository, ChannelRef, Cursor, State,
};
use sqlx::PgPool;
use uuid::Uuid;

const COLUMNS: &str = "id, org_id, channel_id, desired_state, state, failure_reason, \
                       requested_by, requested_at, started_at, ended_at";

/// Quanto dura um lease sem ser renovado. O executor renova a meio.
pub const LEASE_SECS: f64 = 30.0;

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    org_id: Uuid,
    channel_id: Uuid,
    desired_state: String,
    state: String,
    failure_reason: Option<String>,
    requested_by: Uuid,
    requested_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    ended_at: Option<DateTime<Utc>>,
}

impl From<Row> for Broadcast {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            channel_id: r.channel_id,
            desired_state: r.desired_state,
            state: r.state,
            failure_reason: r.failure_reason,
            requested_by: r.requested_by,
            requested_at: r.requested_at,
            started_at: r.started_at,
            ended_at: r.ended_at,
        }
    }
}

pub struct PgBroadcasts {
    pub db: PgPool,
}

#[async_trait]
impl BroadcastRepository for PgBroadcasts {
    async fn channel_exists(&self, channel: ChannelRef) -> Result<bool, DomainError> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tv_channels WHERE id = $1 AND org_id = $2)")
            .bind(channel.id)
            .bind(channel.org_id)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn request(
        &self,
        channel: ChannelRef,
        id: Uuid,
        requested_by: Uuid,
    ) -> Result<Option<Broadcast>, DomainError> {
        let inserted: Result<Row, sqlx::Error> = sqlx::query_as(&format!(
            "INSERT INTO tv_broadcast_sessions (id, org_id, channel_id, requested_by)
             VALUES ($1, $2, $3, $4) RETURNING {COLUMNS}"
        ))
        .bind(id)
        .bind(channel.org_id)
        .bind(channel.id)
        .bind(requested_by)
        .fetch_one(&self.db)
        .await;
        match inserted {
            Ok(row) => Ok(Some(row.into())),
            Err(sqlx::Error::Database(e))
                if e.constraint() == Some("tv_broadcast_one_active_idx") =>
            {
                Ok(None)
            }
            Err(e) => Err(DomainError::internal(e)),
        }
    }

    async fn list(
        &self,
        channel: ChannelRef,
        after: Option<&Cursor>,
        limit: i64,
    ) -> Result<Vec<Broadcast>, DomainError> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM tv_broadcast_sessions
              WHERE org_id = $1 AND channel_id = $2
                AND ($3::timestamptz IS NULL OR (requested_at, id) < ($3, $4))
              ORDER BY requested_at DESC, id DESC
              LIMIT $5"
        ))
        .bind(channel.org_id)
        .bind(channel.id)
        .bind(after.map(|c| c.at))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn get(&self, channel: ChannelRef, id: Uuid) -> Result<Option<Broadcast>, DomainError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM tv_broadcast_sessions
              WHERE id = $1 AND org_id = $2 AND channel_id = $3"
        ))
        .bind(id)
        .bind(channel.org_id)
        .bind(channel.id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn stop(&self, channel: ChannelRef, id: Uuid) -> Result<Option<Broadcast>, DomainError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "UPDATE tv_broadcast_sessions SET
                desired_state = 'stopped',
                state = CASE WHEN state = 'requested' THEN 'ended' ELSE state END,
                ended_at = CASE WHEN state = 'requested' THEN now() ELSE ended_at END
              WHERE id = $1 AND org_id = $2 AND channel_id = $3 AND ended_at IS NULL
              RETURNING {COLUMNS}"
        ))
        .bind(id)
        .bind(channel.org_id)
        .bind(channel.id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }
}

// ---------------------------------------------------------------------------
//  Lease com fencing — as primitivas do executor (RNF-10)
// ---------------------------------------------------------------------------

/// Toma (ou renova) o lease da sessão para `executor`. `Some(token)` se o
/// lease é seu; `None` se outro o tem válido ou a sessão já acabou. Quem toma
/// o lease de OUTRO executor sobe o `fencing_token`: o antigo, ao acordar de
/// uma pausa, já não consegue escrever com o seu.
pub async fn claim(db: &PgPool, session: Uuid, executor: &str) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE tv_broadcast_sessions SET
            executor_id = $2,
            lease_expires_at = now() + make_interval(secs => $3),
            fencing_token = CASE WHEN executor_id IS DISTINCT FROM $2
                                 THEN fencing_token + 1 ELSE fencing_token END
          WHERE id = $1 AND ended_at IS NULL
            AND (executor_id IS NULL OR executor_id = $2 OR lease_expires_at < now())
          RETURNING fencing_token",
    )
    .bind(session)
    .bind(executor)
    .bind(LEASE_SECS)
    .fetch_optional(db)
    .await
}

/// Renova o lease. `false` se já não é o dono — outro o tomou (token novo) ou
/// a sessão acabou. O executor que recebe `false` tem de parar de escrever.
pub async fn renew(
    db: &PgPool,
    session: Uuid,
    executor: &str,
    token: i64,
) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE tv_broadcast_sessions
            SET lease_expires_at = now() + make_interval(secs => $4)
          WHERE id = $1 AND executor_id = $2 AND fencing_token = $3 AND ended_at IS NULL",
    )
    .bind(session)
    .bind(executor)
    .bind(token)
    .bind(LEASE_SECS)
    .execute(db)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// O executor regista o estado observado. Atómico: só aplica se o lease e o
/// token ainda são seus E a transição é permitida a partir do estado actual.
/// `false` = recusada (executor obsoleto, ou transição inválida).
pub async fn report(
    db: &PgPool,
    session: Uuid,
    executor: &str,
    token: i64,
    to: State,
    failure_reason: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let from = State::sources_of(to);
    let r = sqlx::query(
        "UPDATE tv_broadcast_sessions SET
            state = $5,
            failure_reason = CASE WHEN $5 = 'failed' THEN $6 ELSE failure_reason END,
            started_at = CASE WHEN $5 = 'live' THEN COALESCE(started_at, now()) ELSE started_at END,
            ended_at = CASE WHEN $5 IN ('ended', 'failed') THEN now() ELSE ended_at END
          WHERE id = $1 AND executor_id = $2 AND fencing_token = $3
            AND ended_at IS NULL AND state = ANY($4)",
    )
    .bind(session)
    .bind(executor)
    .bind(token)
    .bind(&from)
    .bind(to.as_str())
    .bind(failure_reason)
    .execute(db)
    .await?;
    Ok(r.rows_affected() == 1)
}
