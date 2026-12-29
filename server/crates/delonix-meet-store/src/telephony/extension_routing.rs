//! Adaptador Postgres do encaminhamento de ramais.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::extension_routing::{
    DirectExtension, ExtensionRouting, PublicNumber,
};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgExtensionRouting {
    pub db: PgPool,
}

#[async_trait]
impl ExtensionRouting for PgExtensionRouting {
    async fn extension_exists(&self, org: Uuid, id: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM voice_extensions WHERE id = $1 AND org_id = $2)",
        )
        .bind(id)
        .bind(org)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn number(&self, id: Uuid) -> Result<Option<PublicNumber>, DomainError> {
        type Row = (Option<Uuid>, bool, Option<Uuid>, String);
        let row: Option<Row> = sqlx::query_as(
            "SELECT org_id, active, extension_id, e164 FROM voice_did WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(
            row.map(|(org_id, active, extension_id, e164)| PublicNumber {
                org_id,
                active,
                extension_id,
                e164,
            }),
        )
    }

    async fn number_in_a_room(&self, id: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM voice_room WHERE did_id = $1 AND status = 'active')",
        )
        .bind(id)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn assign(&self, extension: Uuid, number: Uuid) -> Result<bool, DomainError> {
        let assigned = sqlx::query("UPDATE voice_did SET extension_id = $1 WHERE id = $2")
            .bind(extension)
            .bind(number)
            .execute(&self.db)
            .await;
        match assigned {
            Ok(_) => Ok(true),
            Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(false),
            Err(e) => Err(DomainError::internal(e)),
        }
    }

    async fn release(&self, extension: Uuid) -> Result<(), DomainError> {
        sqlx::query("UPDATE voice_did SET extension_id = NULL WHERE extension_id = $1")
            .bind(extension)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn sip_username(
        &self,
        org: Uuid,
        extension: &str,
    ) -> Result<Option<String>, DomainError> {
        sqlx::query_scalar(
            "SELECT sip_username FROM voice_extensions
              WHERE org_id = $1 AND extension = $2 AND active",
        )
        .bind(org)
        .bind(extension)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn behind(&self, e164: &str) -> Result<Option<DirectExtension>, DomainError> {
        let row: Option<(String, Uuid)> = sqlx::query_as(
            "SELECT ve.sip_username, ve.org_id
               FROM voice_did d JOIN voice_extensions ve ON ve.id = d.extension_id
              WHERE d.e164 = $1 AND d.active AND ve.active",
        )
        .bind(e164)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(sip_username, org_id)| DirectExtension {
            sip_username,
            org_id,
        }))
    }

    async fn sealed_credential(
        &self,
        org: Uuid,
        sip_username: &str,
    ) -> Result<Option<(Uuid, String)>, DomainError> {
        sqlx::query_as(
            "SELECT id, sip_ha1 FROM voice_extensions
              WHERE org_id = $1 AND sip_username = $2 AND active",
        )
        .bind(org)
        .bind(sip_username)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn holders_of(&self, extension: &str) -> Result<i64, DomainError> {
        sqlx::query_scalar("SELECT COUNT(*) FROM voice_extensions WHERE extension = $1")
            .bind(extension)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn org_slug(&self, org: Uuid) -> Result<Option<String>, DomainError> {
        sqlx::query_scalar("SELECT slug FROM organizations WHERE id = $1")
            .bind(org)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn org_by_slug(&self, slug: &str) -> Result<Option<Uuid>, DomainError> {
        sqlx::query_scalar("SELECT id FROM organizations WHERE slug = $1")
            .bind(slug)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }
}
