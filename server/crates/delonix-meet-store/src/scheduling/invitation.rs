//! Adaptador Postgres dos convites de uma reunião.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::invitation::{Answer, InvitationRepository};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgInvitations {
    db: PgPool,
}

impl PgInvitations {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl InvitationRepository for PgInvitations {
    async fn answer(
        &self,
        meeting_id: Uuid,
        user_id: Uuid,
        answer: &Answer,
    ) -> Result<bool, DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        let updated = sqlx::query(
            "UPDATE meeting_invitees SET status = $1, decline_reason = $2, responded_at = now()
             WHERE meeting_id = $3 AND user_id = $4",
        )
        .bind(&answer.status)
        .bind(&answer.reason)
        .bind(meeting_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        if updated.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM meet_quarantine WHERE meeting_id = $1 AND user_id = $2")
            .bind(meeting_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)?;
        Ok(true)
    }

    async fn external_count(&self, meeting_id: Uuid) -> Result<i64, DomainError> {
        sqlx::query_scalar("SELECT count(*) FROM meeting_external_invitees WHERE meeting_id = $1")
            .bind(meeting_id)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn add_external(
        &self,
        meeting_id: Uuid,
        email: &str,
        invited_by: Uuid,
    ) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO meeting_external_invitees (meeting_id, email, invited_by)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(meeting_id)
        .bind(email)
        .bind(invited_by)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn remove_external(&self, meeting_id: Uuid, email: &str) -> Result<(), DomainError> {
        sqlx::query("DELETE FROM meeting_external_invitees WHERE meeting_id = $1 AND email = $2")
            .bind(meeting_id)
            .bind(email)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }
}
