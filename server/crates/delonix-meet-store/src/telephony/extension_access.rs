//! Adaptador Postgres do PIN e dos bilhetes de configuração de um ramal.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::extension_access::{
    ExtensionAccessRepository, ExtensionSeat, NewTicket,
};
use sqlx::PgPool;
use uuid::Uuid;

const SELECT: &str = "SELECT id, extension, label, active, member_id IS NULL AS company_owned,
        CASE WHEN pin_hash IS NULL THEN 'unset'
             WHEN pin_locked_until > now() THEN 'locked'
             ELSE 'set' END AS pin_state
   FROM voice_extensions";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    extension: String,
    label: String,
    active: bool,
    company_owned: bool,
    pin_state: String,
}

impl From<Row> for ExtensionSeat {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            extension: r.extension,
            label: r.label,
            active: r.active,
            company_owned: r.company_owned,
            pin_state: r.pin_state,
        }
    }
}

pub struct PgExtensionAccess {
    pub db: PgPool,
}

#[async_trait]
impl ExtensionAccessRepository for PgExtensionAccess {
    async fn of_member(
        &self,
        org: Uuid,
        member: Uuid,
    ) -> Result<Option<ExtensionSeat>, DomainError> {
        let row: Option<Row> =
            sqlx::query_as(&format!("{SELECT} WHERE org_id = $1 AND member_id = $2"))
                .bind(org)
                .bind(member)
                .fetch_optional(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn find(&self, org: Uuid, id: Uuid) -> Result<Option<ExtensionSeat>, DomainError> {
        let row: Option<Row> = sqlx::query_as(&format!("{SELECT} WHERE org_id = $1 AND id = $2"))
            .bind(org)
            .bind(id)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn store_pin(&self, org: Uuid, id: Uuid, pin_hash: &str) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE voice_extensions
                SET pin_hash = $3, pin_set_at = now(), pin_failed_attempts = 0,
                    pin_locked_until = NULL
              WHERE id = $1 AND org_id = $2",
        )
        .bind(id)
        .bind(org)
        .bind(pin_hash)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    async fn clear_pin(&self, org: Uuid, id: Uuid) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE voice_extensions
                SET pin_hash = NULL, pin_set_at = NULL, pin_failed_attempts = 0,
                    pin_locked_until = NULL
              WHERE id = $1 AND org_id = $2",
        )
        .bind(id)
        .bind(org)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    async fn replace_ticket(&self, ticket: &NewTicket) -> Result<(), DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        sqlx::query(
            "DELETE FROM voice_extension_provisioning_tickets
              WHERE extension_id = $1 AND org_id = $2",
        )
        .bind(ticket.extension_id)
        .bind(ticket.org_id)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        sqlx::query(
            "INSERT INTO voice_extension_provisioning_tickets
                 (org_id, extension_id, token_hash, created_by, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(ticket.org_id)
        .bind(ticket.extension_id)
        .bind(&ticket.token_hash)
        .bind(ticket.created_by)
        .bind(ticket.expires_at)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)
    }
}
