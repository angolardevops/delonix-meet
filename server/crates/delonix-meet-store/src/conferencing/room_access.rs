//! Adaptador Postgres de quem entra numa sala.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::{
    room::Room,
    room_access::{RoomAccessRepository, RoomOptions, Standing},
};
use sqlx::PgPool;
use uuid::Uuid;

/// `colleagues` é o predicado «são os dois membros activos da mesma
/// organização», que vive com as outras regras da pertença.
pub struct PgRoomAccess {
    pub db: PgPool,
    pub colleagues: fn(&str, &str) -> String,
}

#[async_trait]
impl RoomAccessRepository for PgRoomAccess {
    async fn standing(&self, user: Uuid, room: &Room) -> Result<Standing, DomainError> {
        let colleagues = (self.colleagues)("$1", "$2");
        let (colleague, invitee, admitter): (bool, bool, bool) = sqlx::query_as(&format!(
            "SELECT {colleagues},
                    EXISTS(SELECT 1 FROM meeting_invitees mi JOIN meetings m ON m.id = mi.meeting_id
                            WHERE m.room_code = $3 AND mi.user_id = $1),
                    EXISTS(SELECT 1 FROM room_admitters WHERE room_id = $4 AND user_id = $1)"
        ))
        .bind(user)
        .bind(room.owner_id)
        .bind(&room.code)
        .bind(room.id)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(Standing {
            colleague,
            invitee,
            admitter,
        })
    }

    async fn set_admitter(
        &self,
        room: Uuid,
        user: Uuid,
        granted_by: Uuid,
        allowed: bool,
    ) -> Result<(), DomainError> {
        let query = match allowed {
            true => sqlx::query(
                "INSERT INTO room_admitters (room_id, user_id, granted_by) VALUES ($1, $2, $3)
                 ON CONFLICT (room_id, user_id) DO NOTHING",
            )
            .bind(room)
            .bind(user)
            .bind(granted_by),
            false => sqlx::query("DELETE FROM room_admitters WHERE room_id = $1 AND user_id = $2")
                .bind(room)
                .bind(user),
        };
        let done = query.execute(&self.db).await;
        done.map(|_| ()).map_err(DomainError::internal)
    }

    async fn record_participant(&self, room: Uuid, user: Uuid) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO room_participants (room_id, user_id) VALUES ($1, $2)
             ON CONFLICT (room_id, user_id) DO NOTHING",
        )
        .bind(room)
        .bind(user)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn is_scheduled(&self, room_code: &str) -> Result<bool, DomainError> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM meetings WHERE room_code = $1)")
            .bind(room_code)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn set_recording(
        &self,
        room: Uuid,
        auto_record: bool,
        quality: Option<&str>,
    ) -> Result<(), DomainError> {
        sqlx::query("UPDATE rooms SET auto_record = $2, record_quality = $3 WHERE id = $1")
            .bind(room)
            .bind(auto_record)
            .bind(quality)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn apply_options(&self, room_code: &str, o: &RoomOptions) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE rooms SET waiting_room = $2, format = $3, auto_record = $4, record_quality = $5
              WHERE code = $1",
        )
        .bind(room_code)
        .bind(o.waiting_room)
        .bind(&o.format)
        .bind(o.auto_record)
        .bind(&o.record_quality)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }
}
