//! Adaptador Postgres dos bilhetes de quem liga.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::caller_ticket::{CallerIdentity, CallerTickets, NewTicket};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgCallerTickets {
    pub db: PgPool,
}

#[async_trait]
impl CallerTickets for PgCallerTickets {
    async fn issue(&self, ticket: &NewTicket<'_>) -> Result<(), DomainError> {
        sqlx::query(
            "DELETE FROM voice_caller_tickets WHERE expires_at < now() - interval '1 hour'",
        )
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        sqlx::query(
            "INSERT INTO voice_caller_tickets
                 (token_hash, org_id, room_code, extension_id, member_id, display_name, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, now() + make_interval(secs => $7))",
        )
        .bind(&ticket.token_hash)
        .bind(ticket.org_id)
        .bind(ticket.room_code)
        .bind(ticket.extension_id)
        .bind(ticket.who.member_id)
        .bind(
            ticket
                .who
                .display_name
                .chars()
                .take(120)
                .collect::<String>(),
        )
        .bind(ticket.ttl_secs)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn redeem(
        &self,
        token_hash: &str,
        room_code: &str,
    ) -> Result<Option<CallerIdentity>, DomainError> {
        let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
            "UPDATE voice_caller_tickets SET used_at = now()
              WHERE token_hash = $1 AND room_code = $2 AND used_at IS NULL AND expires_at > now()
              RETURNING display_name, member_id",
        )
        .bind(token_hash)
        .bind(room_code)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(display_name, member_id)| CallerIdentity {
            display_name,
            member_id,
        }))
    }

    async fn discard(&self, token_hash: &str) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE voice_caller_tickets SET used_at = now(), expires_at = now()
              WHERE token_hash = $1 AND used_at IS NULL",
        )
        .bind(token_hash)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }
}
