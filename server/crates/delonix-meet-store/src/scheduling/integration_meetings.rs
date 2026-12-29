//! Adaptador Postgres das reuniões geridas por uma chave de API.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    scheduling::integration_meetings::{Change, IntegrationMeetingRepository, Meeting},
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// `in_org` é a regra de `m` pertencer à organização de uma expressão SQL.
pub struct PgIntegrationMeetings {
    pub db: PgPool,
    pub in_org: fn(&'static str) -> String,
}

const COLUMNS: &str = "m.id, m.owner_id, m.title, m.starts_at, m.duration_min, m.kind, m.room_code";

#[derive(sqlx::FromRow)]
struct MeetingRow {
    id: Uuid,
    owner_id: Uuid,
    title: String,
    starts_at: DateTime<Utc>,
    duration_min: i32,
    kind: String,
    room_code: Option<String>,
}

impl From<MeetingRow> for Meeting {
    fn from(r: MeetingRow) -> Self {
        Self {
            id: r.id,
            owner_id: r.owner_id,
            title: r.title,
            starts_at: r.starts_at,
            duration_min: r.duration_min,
            kind: r.kind,
            room_code: r.room_code,
        }
    }
}

/// Dá a referência à reunião, na transacção que a cria. `false` = já era de outra;
/// se outro pedido a está a gravar, espera por ele para o saber.
pub async fn claim_ref(
    conn: &mut PgConnection,
    org_id: Uuid,
    external_ref: &str,
    meeting_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let claimed = sqlx::query(
        "INSERT INTO meeting_external_refs (org_id, external_ref, meeting_id)
         VALUES ($1, $2, $3) ON CONFLICT (org_id, external_ref) DO NOTHING",
    )
    .bind(org_id)
    .bind(external_ref)
    .bind(meeting_id)
    .execute(conn)
    .await?;
    Ok(claimed.rows_affected() == 1)
}

#[async_trait]
impl IntegrationMeetingRepository for PgIntegrationMeetings {
    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<Meeting>, DomainError> {
        let row: Option<MeetingRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM meetings m WHERE m.id = $1 AND {}",
            (self.in_org)("$2")
        ))
        .bind(id)
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn by_external_ref(
        &self,
        org_id: Uuid,
        external_ref: &str,
    ) -> Result<Option<Uuid>, DomainError> {
        sqlx::query_scalar(
            "SELECT meeting_id FROM meeting_external_refs WHERE org_id = $1 AND external_ref = $2",
        )
        .bind(org_id)
        .bind(external_ref)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn external_ref(&self, id: Uuid) -> Result<Option<String>, DomainError> {
        sqlx::query_scalar("SELECT external_ref FROM meeting_external_refs WHERE meeting_id = $1")
            .bind(id)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn email_of(&self, user_id: Uuid) -> Result<Option<String>, DomainError> {
        sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn invitees(&self, id: Uuid) -> Result<Vec<(String, Uuid)>, DomainError> {
        sqlx::query_as(
            "SELECT u.email, u.id FROM meeting_invitees i
             JOIN users u ON u.id = i.user_id
             WHERE i.meeting_id = $1 ORDER BY u.email",
        )
        .bind(id)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn change(&self, id: Uuid, change: &Change) -> Result<Meeting, DomainError> {
        let row: Option<MeetingRow> = sqlx::query_as(&format!(
            "UPDATE meetings m SET
                title = COALESCE($2, title),
                description = COALESCE($3, description),
                starts_at = COALESCE($4, starts_at),
                duration_min = COALESCE($5, duration_min),
                sms_reminder_done_at = CASE WHEN $4 IS NOT NULL AND $4 <> starts_at
                                            THEN NULL ELSE sms_reminder_done_at END
             WHERE m.id = $1
             RETURNING {COLUMNS}"
        ))
        .bind(id)
        .bind(&change.title)
        .bind(&change.description)
        .bind(change.starts_at)
        .bind(change.duration_min)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        row.map(Into::into).ok_or_else(not_found)
    }

    async fn rename_room(&self, room_code: &str, name: &str) -> Result<(), DomainError> {
        sqlx::query("UPDATE rooms SET name = $1 WHERE code = $2")
            .bind(name)
            .bind(room_code)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn invite(&self, id: Uuid, user_id: Uuid) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO meeting_invitees (meeting_id, user_id) VALUES ($1, $2)
             ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(user_id)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn keep_only(&self, id: Uuid, emails: &[String]) -> Result<(), DomainError> {
        sqlx::query(
            "DELETE FROM meeting_invitees mi
             USING users u
             WHERE mi.meeting_id = $1
               AND u.id = mi.user_id
               AND NOT (lower(u.email) = ANY($2))",
        )
        .bind(id)
        .bind(emails)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn delete(&self, id: Uuid) -> Result<(), DomainError> {
        sqlx::query("DELETE FROM meetings WHERE id = $1")
            .bind(id)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn delete_room_without_recordings(&self, room_code: &str) -> Result<bool, DomainError> {
        let deleted = sqlx::query(
            "DELETE FROM rooms r WHERE r.code = $1
               AND NOT EXISTS (SELECT 1 FROM recordings rec WHERE rec.room_id = r.id)",
        )
        .bind(room_code)
        .execute(&self.db)
        .await;
        match deleted {
            Ok(done) => Ok(done.rows_affected() > 0),
            // Retida por ordem legal: fica, como a que tem gravações.
            Err(e) if crate::legal_hold::refusal(&e).is_some() => Ok(false),
            Err(e) => Err(DomainError::internal(e)),
        }
    }
}
