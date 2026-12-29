//! Adaptador Postgres do atendimento por PIN.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::dial_in_access::{
    AuthenticatedExtension, Conference, DialInAccess, VoiceDoor,
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct DoorRow {
    id: Uuid,
    org_id: Uuid,
    room_code: String,
    media_backend: String,
}

impl From<DoorRow> for VoiceDoor {
    fn from(r: DoorRow) -> Self {
        Self {
            voice_room_id: r.id,
            org_id: r.org_id,
            room_code: r.room_code,
            media_backend: r.media_backend,
        }
    }
}

#[derive(sqlx::FromRow)]
struct ExtensionRow {
    org_id: Uuid,
    slug: String,
    member_id: Option<Uuid>,
    id: Uuid,
    extension: String,
    label: String,
    person: Option<String>,
}

pub struct PgDialInAccess {
    pub db: PgPool,
}

#[async_trait]
impl DialInAccess for PgDialInAccess {
    async fn by_number(&self, number: &str, pin: &str) -> Result<Option<VoiceDoor>, DomainError> {
        let row: Option<DoorRow> = sqlx::query_as(
            "SELECT vr.id, vr.org_id, vr.room_code, vr.media_backend
               FROM voice_room vr JOIN voice_did d ON d.id = vr.did_id
              WHERE d.e164 = $1 AND vr.pin = $2 AND vr.status = 'active'",
        )
        .bind(number)
        .bind(pin)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn in_org(&self, org: Uuid, pin: &str) -> Result<Vec<VoiceDoor>, DomainError> {
        let rows: Vec<DoorRow> = sqlx::query_as(
            "SELECT id, org_id, room_code, media_backend
               FROM voice_room
              WHERE pin = $1 AND org_id = $2 AND status = 'active'
              LIMIT 2",
        )
        .bind(pin)
        .bind(org)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn room_code(&self, org: Uuid, voice_room: Uuid) -> Result<Option<String>, DomainError> {
        sqlx::query_scalar(
            "SELECT room_code FROM voice_room WHERE id = $1 AND org_id = $2 AND status = 'active'",
        )
        .bind(voice_room)
        .bind(org)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn extension(
        &self,
        sip_username: &str,
    ) -> Result<Option<AuthenticatedExtension>, DomainError> {
        let row: Option<ExtensionRow> = sqlx::query_as(
            "SELECT e.org_id, o.slug, e.member_id, e.id, e.extension, e.label,
                    COALESCE(u.display_name, u.username) AS person
               FROM voice_extensions e JOIN organizations o ON o.id = e.org_id
               LEFT JOIN users u ON u.id = e.member_id
              WHERE e.sip_username = $1 AND e.active",
        )
        .bind(sip_username)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| AuthenticatedExtension {
            org_id: r.org_id,
            org_slug: r.slug,
            member_id: r.member_id,
            extension_id: r.id,
            extension: r.extension,
            label: r.label,
            person: r.person,
        }))
    }

    async fn conference(&self, code: &str) -> Result<Option<Conference>, DomainError> {
        // O `e2ee` vem na MESMA consulta que confirma a sala, de propósito: em
        // duas, alguém acrescentava uma e esquecia a outra.
        let row: Option<(Uuid, bool)> =
            sqlx::query_as("SELECT id, e2ee FROM rooms WHERE code = $1")
                .bind(code)
                .fetch_optional(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(row.map(|(id, e2ee)| Conference { id, e2ee }))
    }
}
