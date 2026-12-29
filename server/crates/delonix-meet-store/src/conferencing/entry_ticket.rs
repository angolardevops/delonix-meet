//! Adaptador Postgres dos bilhetes de entrada.

use super::rooms::PgRooms;
use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::{
    entry_ticket::{EntryTicket, EntryTickets, RoomBooking},
    room::Room,
};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgEntryTickets {
    pub db: PgPool,
}

#[async_trait]
impl EntryTickets for PgEntryTickets {
    async fn issue(
        &self,
        token_hash: &str,
        ticket: EntryTicket,
        origin: &str,
        ttl_secs: i64,
    ) -> Result<(), DomainError> {
        sqlx::query("DELETE FROM entry_tickets WHERE expires_at < now() - interval '1 hour'")
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        sqlx::query(
            "INSERT INTO entry_tickets (token_hash, org_id, user_id, room_id, origin, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(token_hash)
        .bind(ticket.org_id)
        .bind(ticket.user_id)
        .bind(ticket.room_id)
        .bind(origin)
        .bind(chrono::Utc::now() + chrono::Duration::seconds(ttl_secs))
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn redeem(
        &self,
        token_hash: &str,
        origin: &str,
    ) -> Result<Option<EntryTicket>, DomainError> {
        let row: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "UPDATE entry_tickets t SET used_at = now()
              WHERE t.token_hash = $1 AND t.origin = $2
                AND t.used_at IS NULL AND t.expires_at > now()
          RETURNING t.org_id, t.user_id, t.room_id",
        )
        .bind(token_hash)
        .bind(origin)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(org_id, user_id, room_id)| EntryTicket {
            org_id,
            user_id,
            room_id,
        }))
    }

    async fn booking(&self, room_code: &str, org: Uuid) -> Result<RoomBooking, DomainError> {
        let (has_meeting, ours): (bool, bool) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM meetings WHERE room_code = $1),
                    EXISTS(SELECT 1 FROM meetings WHERE room_code = $1 AND org_id = $2)",
        )
        .bind(room_code)
        .bind(org)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(RoomBooking { has_meeting, ours })
    }

    async fn room(&self, id: Uuid) -> Result<Option<Room>, DomainError> {
        PgRooms::find(&self.db, id).await
    }

    async fn has_placeholder_name(&self, user: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar(
            "SELECT username = split_part(email, '@', 1) AND odoo_managed AND password_hash = ''
               FROM users WHERE id = $1",
        )
        .bind(user)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn replace_placeholder(&self, user: Uuid, username: &str) -> Result<(), DomainError> {
        // De dois pedidos ao mesmo tempo, o segundo já encontra o nome tomado
        // (pela própria pessoa) e escreveria «Bruno 1».
        sqlx::query(
            "UPDATE users SET username = $2
              WHERE id = $1 AND username = split_part(email, '@', 1)",
        )
        .bind(user)
        .bind(username)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }
}
