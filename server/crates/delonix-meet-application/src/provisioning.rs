//! O estado do aprovisionamento, com as regras de entrada ao lado.

use delonix_meet_core::DomainError;
use delonix_meet_domain::organization::provisioning::ProvisioningRepository;
use delonix_meet_facade::entry_rules::EntryRulesAdmin;
use delonix_meet_facade::provisioning::{OdooProvisioning, Provisioning, ProvisioningStatus};
use delonix_meet_facade::Caller;

pub struct ProvisioningService<R, E> {
    pub repository: R,
    pub entry_rules: E,
    pub sync_max_age_seconds: i64,
}

impl<R: ProvisioningRepository, E: EntryRulesAdmin> ProvisioningStatus
    for ProvisioningService<R, E>
{
    async fn get(&self, caller: &Caller) -> Result<Provisioning, DomainError> {
        let odoo = self.repository.odoo_status(caller.org_id()).await;
        let odoo = odoo.map_err(DomainError::internal)?;
        Ok(Provisioning {
            odoo: OdooProvisioning {
                enabled: odoo.enabled,
                sync_max_age_seconds: self.sync_max_age_seconds,
                last_synced_at: odoo.last_synced_at,
                last_result: odoo.last_result,
                pending_role_conflicts: odoo.pending_role_conflicts,
            },
            entry_rules: self.entry_rules.get(caller).await?,
        })
    }
}
