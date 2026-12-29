//! Adaptador Postgres da política de envio e do consentimento de SMS.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::sms_contacts::{SendPolicy, SmsConsent, SmsSettingsRepository};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgSmsSettings {
    pub db: PgPool,
}

#[async_trait]
impl SmsSettingsRepository for PgSmsSettings {
    async fn send_policy(&self, org: Uuid) -> Result<SendPolicy, DomainError> {
        let policy: String =
            sqlx::query_scalar("SELECT sms_send_policy FROM organizations WHERE id = $1")
                .bind(org)
                .fetch_one(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(SendPolicy::parse(&policy))
    }

    async fn set_send_policy(&self, org: Uuid, policy: SendPolicy) -> Result<(), DomainError> {
        sqlx::query("UPDATE organizations SET sms_send_policy = $1 WHERE id = $2")
            .bind(policy.as_str())
            .bind(org)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn consent(&self, user: Uuid) -> Result<SmsConsent, DomainError> {
        let (contact_opt_out, meeting_opt_out) = sqlx::query_as(
            "SELECT sms_contact_opt_out, sms_meeting_opt_out FROM users WHERE id = $1",
        )
        .bind(user)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(SmsConsent {
            contact_opt_out,
            meeting_opt_out,
        })
    }

    async fn change_consent(
        &self,
        user: Uuid,
        contact_opt_out: Option<bool>,
        meeting_opt_out: Option<bool>,
    ) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE users SET sms_contact_opt_out = COALESCE($2, sms_contact_opt_out),
                              sms_meeting_opt_out = COALESCE($3, sms_meeting_opt_out)
             WHERE id = $1",
        )
        .bind(user)
        .bind(contact_opt_out)
        .bind(meeting_opt_out)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }
}
