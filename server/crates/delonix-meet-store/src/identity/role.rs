//! Adaptador Postgres dos papéis.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::authorization::{
    self as authz, Capability, CapabilityValue, RoleDef, RoleLimits, RoleScope, RoleSet, SystemRole,
};
use delonix_meet_domain::identity::role::{OrgRoles, RoleRepository, StoredRole};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct RoleRow {
    id: Uuid,
    system_key: Option<String>,
    name: String,
    description: String,
    inherits_from: Option<Uuid>,
    scope: String,
    scope_department_id: Option<Uuid>,
    department_name: Option<String>,
    max_simultaneous_destinations: Option<i32>,
    max_external_guests_per_month: Option<i32>,
    eff_max_simultaneous_destinations: Option<i32>,
    eff_max_external_guests_per_month: Option<i32>,
    odoo_group: Option<String>,
    updated_at: DateTime<Utc>,
    updated_by_name: Option<String>,
}

const ROLE_COLUMNS: &str = "r.id, r.system_key, r.name, r.description, r.inherits_from, r.scope, \
     r.scope_department_id, d.name AS department_name, r.max_simultaneous_destinations, \
     r.max_external_guests_per_month, r.eff_max_simultaneous_destinations, \
     r.eff_max_external_guests_per_month, r.odoo_group, r.updated_at, uu.username AS updated_by_name";
const ROLE_FROM: &str = "org_roles r LEFT JOIN departments d ON d.id = r.scope_department_id \
     LEFT JOIN users uu ON uu.id = r.updated_by";

impl RoleRow {
    fn stored(self, values: HashMap<Capability, CapabilityValue>) -> StoredRole {
        let scope = if self.scope == "department" {
            RoleScope::Department {
                department_id: self.scope_department_id,
            }
        } else {
            RoleScope::Organization
        };
        StoredRole {
            def: RoleDef {
                id: self.id,
                name: self.name,
                system: self.system_key.as_deref().and_then(SystemRole::parse),
                inherits_from: self.inherits_from,
                scope,
                values,
                limits: RoleLimits {
                    max_simultaneous_destinations: self.max_simultaneous_destinations,
                    max_external_guests_per_month: self.max_external_guests_per_month,
                },
            },
            description: self.description,
            department_name: self.department_name,
            effective_limits: RoleLimits {
                max_simultaneous_destinations: self.eff_max_simultaneous_destinations,
                max_external_guests_per_month: self.eff_max_external_guests_per_month,
            },
            odoo_group: self.odoo_group,
            updated_at: self.updated_at,
            updated_by_name: self.updated_by_name,
        }
    }
}

async fn read(db: &mut PgConnection, org_id: Uuid) -> sqlx::Result<Vec<StoredRole>> {
    let rows: Vec<RoleRow> = sqlx::query_as(&format!(
        "SELECT {ROLE_COLUMNS} FROM {ROLE_FROM} WHERE r.org_id = $1
          ORDER BY CASE r.system_key WHEN 'owner' THEN 0 WHEN 'admin' THEN 1
                                     WHEN 'member' THEN 3 WHEN 'external_guest' THEN 4 ELSE 2 END,
                   lower(r.name), r.id"
    ))
    .bind(org_id)
    .fetch_all(&mut *db)
    .await?;
    let values: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT c.role_id, c.capability, c.value FROM org_role_capabilities c
           JOIN org_roles r ON r.id = c.role_id WHERE r.org_id = $1",
    )
    .bind(org_id)
    .fetch_all(&mut *db)
    .await?;
    let mut by_role: HashMap<Uuid, HashMap<Capability, CapabilityValue>> = HashMap::new();
    for (role, capability, value) in values {
        // Um código que saiu do catálogo é ignorado (a migração que o tira limpa-o).
        if let (Ok(c), Ok(v)) = (
            Capability::parse(&capability),
            CapabilityValue::parse(&value),
        ) {
            by_role.entry(role).or_default().insert(c, v);
        }
    }
    let mut stored = |r: RoleRow| {
        let values = by_role.remove(&r.id).unwrap_or_default();
        r.stored(values)
    };
    Ok(rows.into_iter().map(&mut stored).collect())
}

/// Os papéis da organização, na ligação (ou transacção) de quem chama.
pub async fn load(db: &mut PgConnection, org_id: Uuid) -> Result<OrgRoles, DomainError> {
    let stored = read(db, org_id).await.map_err(DomainError::internal)?;
    let set = RoleSet::new(stored.iter().map(|r| r.def.clone()).collect())?;
    Ok(OrgRoles { set, stored })
}

/// Recalcula as decisões e os limites efectivos de TODOS os papéis da
/// organização, na transacção da escrita (ADR-0008 §4).
pub async fn recompute_effective(db: &mut PgConnection, org_id: Uuid) -> Result<(), DomainError> {
    let roles = load(db, org_id).await?;
    let written = write_effective(db, org_id, &roles).await;
    written.map_err(DomainError::internal)
}

async fn write_effective(
    db: &mut PgConnection,
    org_id: Uuid,
    roles: &OrgRoles,
) -> sqlx::Result<()> {
    let mut role_ids = Vec::new();
    let mut capabilities = Vec::new();
    let mut organization = Vec::new();
    let mut own_department = Vec::new();
    for role in &roles.stored {
        let id = role.def.id;
        for (capability, effective) in authz::effective_for_role(&roles.set, id) {
            role_ids.push(id);
            capabilities.push(capability.as_str());
            organization.push(effective.organization.as_str());
            own_department.push(effective.own_department.as_str());
        }
        let limits = authz::effective_limits(&roles.set, id);
        sqlx::query(
            "UPDATE org_roles SET eff_max_simultaneous_destinations = $2,
                                  eff_max_external_guests_per_month = $3
              WHERE id = $1",
        )
        .bind(id)
        .bind(limits.max_simultaneous_destinations)
        .bind(limits.max_external_guests_per_month)
        .execute(&mut *db)
        .await?;
    }
    sqlx::query(
        "DELETE FROM org_role_effective_capabilities
          WHERE role_id IN (SELECT id FROM org_roles WHERE org_id = $1)",
    )
    .bind(org_id)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "INSERT INTO org_role_effective_capabilities (role_id, capability, org_decision, dept_decision)
         SELECT * FROM unnest($1::uuid[], $2::text[], $3::text[], $4::text[])",
    )
    .bind(&role_ids)
    .bind(&capabilities)
    .bind(&organization)
    .bind(&own_department)
    .execute(&mut *db)
    .await?;
    Ok(())
}

pub struct PgRoles {
    db: PgPool,
}

impl PgRoles {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl RoleRepository for PgRoles {
    async fn load(&self, org_id: Uuid) -> Result<OrgRoles, DomainError> {
        let mut db = self.db.acquire().await.map_err(DomainError::internal)?;
        load(&mut db, org_id).await
    }
}
