//! O que se sabe da última sincronização com o Odoo.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

pub use crate::identity::api_key::RepositoryError;

#[derive(Debug, Clone, Default)]
pub struct OdooStatus {
    pub enabled: bool,
    pub last_synced_at: Option<DateTime<Utc>>,
    /// O relatório da última corrida, tal como ela o escreveu.
    pub last_result: Option<serde_json::Value>,
    pub pending_role_conflicts: i64,
}

#[async_trait]
pub trait ProvisioningRepository: Send + Sync {
    async fn odoo_status(&self, org_id: Uuid) -> Result<OdooStatus, RepositoryError>;
}
