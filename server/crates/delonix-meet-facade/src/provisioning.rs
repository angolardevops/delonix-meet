//! Contrato do estado do aprovisionamento de uma organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;

use crate::{entry_rules::EntryRules, Caller};

#[derive(Serialize, utoipa::ToSchema)]
pub struct OdooProvisioning {
    /// A integração Odoo desta org está ligada.
    pub enabled: bool,
    /// A leitura periódica do directório corre no login, quando a última tem mais de isto.
    pub sync_max_age_seconds: i64,
    pub last_synced_at: Option<DateTime<Utc>>,
    /// Resultado da última corrida (`created`, `updated`, `skipped`, `suspended`, `role_changes`,
    /// `conflicts`, `groups_read`); `null` = nenhuma desde a 0055.
    #[schema(value_type = Object)]
    pub last_result: Option<serde_json::Value>,
    pub pending_role_conflicts: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Provisioning {
    pub odoo: OdooProvisioning,
    pub entry_rules: EntryRules,
}

#[facade(version = "v1")]
pub trait ProvisioningStatus {
    #[requires("admin.manage_accounts")]
    async fn get(&self, caller: &Caller) -> Result<Provisioning, DomainError>;
}
