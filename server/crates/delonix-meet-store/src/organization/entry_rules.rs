//! Adaptador Postgres das regras de entrada.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_domain::organization::entry_rules::{
    EntryRules, EntryRulesRepository, RepositoryError,
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct EntryRulesRow {
    create_account_on_first_login: bool,
    approved_domains: Vec<String>,
    suspend_on_odoo_exit: bool,
    external_guest_ttl_hours: i32,
    updated_at: Option<DateTime<Utc>>,
}

pub struct PgEntryRules {
    db: PgPool,
}

impl PgEntryRules {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl EntryRulesRepository for PgEntryRules {
    async fn load(&self, org_id: Uuid) -> Result<EntryRules, RepositoryError> {
        let row: Option<EntryRulesRow> = sqlx::query_as(
            "SELECT create_account_on_first_login, approved_domains, suspend_on_odoo_exit,
                    external_guest_ttl_hours, updated_at
               FROM org_entry_rules WHERE org_id = $1",
        )
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(RepositoryError::new)?;
        Ok(row.map_or_else(EntryRules::default, |r| EntryRules {
            create_account_on_first_login: r.create_account_on_first_login,
            approved_domains: r.approved_domains,
            suspend_on_odoo_exit: r.suspend_on_odoo_exit,
            external_guest_ttl_hours: r.external_guest_ttl_hours,
            updated_at: r.updated_at,
        }))
    }

    async fn save(
        &self,
        org_id: Uuid,
        by: Uuid,
        rules: &EntryRules,
    ) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO org_entry_rules (org_id, create_account_on_first_login, approved_domains,
                                          suspend_on_odoo_exit, external_guest_ttl_hours, updated_at, updated_by)
             VALUES ($1, $2, $3, $4, $5, now(), $6)
             ON CONFLICT (org_id) DO UPDATE SET
                create_account_on_first_login = EXCLUDED.create_account_on_first_login,
                approved_domains = EXCLUDED.approved_domains,
                suspend_on_odoo_exit = EXCLUDED.suspend_on_odoo_exit,
                external_guest_ttl_hours = EXCLUDED.external_guest_ttl_hours,
                updated_at = now(), updated_by = EXCLUDED.updated_by",
        )
        .bind(org_id)
        .bind(rules.create_account_on_first_login)
        .bind(&rules.approved_domains)
        .bind(rules.suspend_on_odoo_exit)
        .bind(rules.external_guest_ttl_hours)
        .bind(by)
        .execute(&self.db)
        .await
        .map_err(RepositoryError::new)?;
        Ok(())
    }
}
