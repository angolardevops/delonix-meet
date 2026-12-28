//! Adaptador Postgres do estado do aprovisionamento.

use async_trait::async_trait;
use delonix_meet_domain::organization::provisioning::{
    OdooStatus, ProvisioningRepository, RepositoryError,
};
use sqlx::{PgPool, Row};
use uuid::Uuid;

pub struct PgProvisioning {
    db: PgPool,
}

impl PgProvisioning {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }

    async fn read(&self, org_id: Uuid) -> sqlx::Result<OdooStatus> {
        let row = sqlx::query(
            "SELECT odoo_enabled, odoo_synced_at, odoo_last_sync,
                    (SELECT COUNT(*) FROM role_conflicts
                      WHERE org_id = $1 AND status = 'pending') AS pending
               FROM organizations WHERE id = $1",
        )
        .bind(org_id)
        .fetch_one(&self.db)
        .await?;
        Ok(OdooStatus {
            enabled: row.try_get("odoo_enabled")?,
            last_synced_at: row.try_get("odoo_synced_at")?,
            last_result: row.try_get("odoo_last_sync")?,
            pending_role_conflicts: row.try_get("pending")?,
        })
    }
}

#[async_trait]
impl ProvisioningRepository for PgProvisioning {
    async fn odoo_status(&self, org_id: Uuid) -> Result<OdooStatus, RepositoryError> {
        self.read(org_id).await.map_err(RepositoryError::new)
    }
}
