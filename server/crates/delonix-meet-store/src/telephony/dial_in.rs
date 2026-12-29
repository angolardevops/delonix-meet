//! Adaptador Postgres do acesso por telefone.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::dial_in::{
    CallRecord, CallRecords, CallTotals, DialInNumber, DialInNumbers, DialInParticipant,
    DialInRoom, DialInRooms, DialInSettings, NewCallRecord, NewDialInRoom, NewNumber, NumberChoice,
};
use sqlx::PgPool;
use uuid::Uuid;

const ROOM_COLUMNS: &str =
    "id, org_id, room_code, pin, did_id, media_backend, status, created_at, created_by";
const NUMBER_COLUMNS: &str =
    "id, org_id, e164, market, model, provider, active, created_at, extension_id";

#[derive(sqlx::FromRow)]
struct RoomRow {
    id: Uuid,
    org_id: Uuid,
    room_code: String,
    pin: String,
    did_id: Option<Uuid>,
    media_backend: String,
    status: String,
    created_at: DateTime<Utc>,
    created_by: Uuid,
}

impl From<RoomRow> for DialInRoom {
    fn from(r: RoomRow) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            room_code: r.room_code,
            pin: r.pin,
            did_id: r.did_id,
            media_backend: r.media_backend,
            status: r.status,
            created_at: r.created_at,
            created_by: r.created_by,
        }
    }
}

#[derive(sqlx::FromRow)]
struct ParticipantRow {
    id: Uuid,
    channel: String,
    caller_number: String,
    joined_at: DateTime<Utc>,
    left_at: Option<DateTime<Utc>>,
}

impl From<ParticipantRow> for DialInParticipant {
    fn from(r: ParticipantRow) -> Self {
        Self {
            id: r.id,
            channel: r.channel,
            caller_number: r.caller_number,
            joined_at: r.joined_at,
            left_at: r.left_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct NumberRow {
    id: Uuid,
    org_id: Option<Uuid>,
    e164: String,
    market: String,
    model: String,
    provider: String,
    active: bool,
    created_at: DateTime<Utc>,
    extension_id: Option<Uuid>,
}

impl From<NumberRow> for DialInNumber {
    fn from(r: NumberRow) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            e164: r.e164,
            market: r.market,
            model: r.model,
            provider: r.provider,
            active: r.active,
            created_at: r.created_at,
            extension_id: r.extension_id,
        }
    }
}

#[derive(sqlx::FromRow)]
struct RecordRow {
    id: Uuid,
    direction: String,
    caller_number: String,
    did_e164: String,
    duration_secs: i32,
    cost_estimate: f64,
    started_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
}

impl From<RecordRow> for CallRecord {
    fn from(r: RecordRow) -> Self {
        Self {
            id: r.id,
            direction: r.direction,
            caller_number: r.caller_number,
            did_e164: r.did_e164,
            duration_secs: r.duration_secs,
            cost_estimate: r.cost_estimate,
            started_at: r.started_at,
            ended_at: r.ended_at,
        }
    }
}

pub struct PgDialIn {
    pub db: PgPool,
}

/// Um valor único que já existe não é um erro: é «escolhe outro».
fn unless_taken<T>(result: Result<T, sqlx::Error>) -> Result<Option<T>, DomainError> {
    match result {
        Ok(row) => Ok(Some(row)),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(None),
        Err(e) => Err(DomainError::internal(e)),
    }
}

#[async_trait]
impl DialInRooms for PgDialIn {
    async fn conference_owner(&self, code: &str) -> Result<Option<Uuid>, DomainError> {
        sqlx::query_scalar("SELECT owner_id FROM rooms WHERE code = $1")
            .bind(code)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn settings(&self, org: Uuid) -> Result<DialInSettings, DomainError> {
        let (media_backend, number_model) = sqlx::query_as(
            "SELECT voice_media_backend, voice_did_model FROM organizations WHERE id = $1",
        )
        .bind(org)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(DialInSettings {
            media_backend,
            number_model,
        })
    }

    async fn free_number(
        &self,
        org: Uuid,
        choice: NumberChoice,
    ) -> Result<Option<DialInNumber>, DomainError> {
        let (chosen, dedicated) = match choice {
            NumberChoice::Chosen(id) => (Some(id), false),
            NumberChoice::Dedicated => (None, true),
            NumberChoice::Shared => (None, false),
        };
        // O da própria organização primeiro. Ordena-se por `IS NULL` e não por
        // `org_id = $1`: num número do pool essa comparação dá nulo, e um nulo
        // fica à frente em `DESC`.
        let row: Option<NumberRow> = sqlx::query_as(&format!(
            "SELECT {NUMBER_COLUMNS} FROM voice_did
              WHERE active AND extension_id IS NULL
                AND (org_id = $1 OR (org_id IS NULL AND NOT $3))
                AND ($2::uuid IS NULL OR id = $2)
              ORDER BY org_id IS NULL, created_at LIMIT 1"
        ))
        .bind(org)
        .bind(chosen)
        .bind(dedicated)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn open(&self, new: &NewDialInRoom) -> Result<Option<DialInRoom>, DomainError> {
        let row: Result<RoomRow, sqlx::Error> = sqlx::query_as(&format!(
            "INSERT INTO voice_room (org_id, room_code, pin, did_id, media_backend, created_by)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING {ROOM_COLUMNS}"
        ))
        .bind(new.org_id)
        .bind(&new.room_code)
        .bind(&new.pin)
        .bind(new.number_id)
        .bind(new.media_backend)
        .bind(new.created_by)
        .fetch_one(&self.db)
        .await;
        Ok(unless_taken(row)?.map(Into::into))
    }

    async fn room(&self, org: Uuid, id: Uuid) -> Result<Option<DialInRoom>, DomainError> {
        let row: Option<RoomRow> = sqlx::query_as(&format!(
            "SELECT {ROOM_COLUMNS} FROM voice_room WHERE id = $1 AND org_id = $2"
        ))
        .bind(id)
        .bind(org)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn participants(&self, id: Uuid) -> Result<Vec<DialInParticipant>, DomainError> {
        let rows: Vec<ParticipantRow> = sqlx::query_as(
            "SELECT id, channel, caller_number, joined_at, left_at
               FROM voice_participant WHERE voice_room_id = $1 ORDER BY joined_at",
        )
        .bind(id)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn close(&self, id: Uuid) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE voice_room SET status = 'closed', closed_at = now()
              WHERE id = $1 AND status = 'active'",
        )
        .bind(id)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        sqlx::query(
            "UPDATE voice_participant SET left_at = now()
              WHERE voice_room_id = $1 AND left_at IS NULL",
        )
        .bind(id)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }
}

#[async_trait]
impl DialInNumbers for PgDialIn {
    async fn add(&self, new: &NewNumber) -> Result<Option<DialInNumber>, DomainError> {
        let row: Result<NumberRow, sqlx::Error> = sqlx::query_as(&format!(
            "INSERT INTO voice_did (org_id, e164, market, model, provider)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING {NUMBER_COLUMNS}"
        ))
        .bind(new.org_id)
        .bind(&new.e164)
        .bind(&new.market)
        .bind(new.model)
        .bind(&new.provider)
        .fetch_one(&self.db)
        .await;
        Ok(unless_taken(row)?.map(Into::into))
    }

    async fn visible_to(&self, org: Uuid) -> Result<Vec<DialInNumber>, DomainError> {
        let rows: Vec<NumberRow> = sqlx::query_as(&format!(
            "SELECT {NUMBER_COLUMNS} FROM voice_did
              WHERE org_id = $1 OR org_id IS NULL ORDER BY created_at DESC"
        ))
        .bind(org)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }
}

#[async_trait]
impl CallRecords for PgDialIn {
    async fn latest(&self, org: Uuid) -> Result<Vec<CallRecord>, DomainError> {
        let rows: Vec<RecordRow> = sqlx::query_as(
            "SELECT id, direction, caller_number, did_e164, duration_secs, cost_estimate,
                    started_at, ended_at
               FROM voice_cdr WHERE org_id = $1 ORDER BY started_at DESC LIMIT 500",
        )
        .bind(org)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn totals(&self, org: Uuid, days: i32) -> Result<CallTotals, DomainError> {
        // Cada chamada arredonda ao minuto, como no custo dela.
        let (calls, minutes, cost): (i64, Option<i64>, Option<f64>) = sqlx::query_as(
            "SELECT COUNT(*), SUM((duration_secs + 59) / 60)::bigint, SUM(cost_estimate)
               FROM voice_cdr
              WHERE org_id = $1 AND started_at >= now() - make_interval(days => $2::int)",
        )
        .bind(org)
        .bind(days)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(CallTotals {
            calls,
            minutes: minutes.unwrap_or(0),
            cost: cost.unwrap_or(0.0),
        })
    }

    async fn org_of_room(&self, voice_room: Uuid) -> Result<Option<Uuid>, DomainError> {
        sqlx::query_scalar("SELECT org_id FROM voice_room WHERE id = $1")
            .bind(voice_room)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn add(&self, new: &NewCallRecord) -> Result<Uuid, DomainError> {
        sqlx::query_scalar(
            "INSERT INTO voice_cdr
                 (org_id, voice_room_id, direction, caller_number, did_e164, duration_secs,
                  cost_estimate, ended_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, now()) RETURNING id",
        )
        .bind(new.org_id)
        .bind(new.voice_room_id)
        .bind(&new.direction)
        .bind(&new.caller_number)
        .bind(&new.did_e164)
        .bind(new.duration_secs)
        .bind(new.cost_estimate)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}
