//! Os papéis guardados de uma organização e as pessoas que os têm. A policy
//! (herança, âmbito, escalada) é a de [`super::authorization`].

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::authorization::{self as authz, RoleDef, RoleLimits, RoleSet, Subject};
use super::segregation::StoredRule;

/// Um papel como está gravado, com o que o ecrã mostra à volta dele.
#[derive(Debug, Clone)]
pub struct StoredRole {
    pub def: RoleDef,
    pub description: String,
    pub department_name: Option<String>,
    /// Os limites com a herança resolvida.
    pub effective_limits: RoleLimits,
    pub odoo_group: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub updated_by_name: Option<String>,
}

/// Todos os papéis da organização: prontos para a policy, e pela ordem do ecrã
/// (os de sistema à volta dos personalizados).
#[derive(Debug, Clone)]
pub struct OrgRoles {
    pub set: RoleSet,
    pub stored: Vec<StoredRole>,
}

impl OrgRoles {
    #[must_use]
    pub fn find(&self, id: Uuid) -> Option<&StoredRole> {
        self.stored.iter().find(|r| r.def.id == id)
    }
}

/// Quantas pessoas o Odoo diz estarem no grupo, e dessas quantas têm o papel.
#[derive(Debug, Clone, Copy)]
pub struct GroupSync {
    pub total: i64,
    pub synced: i64,
}

#[derive(Debug, Clone)]
pub struct EffectiveCapability {
    pub capability: String,
    pub organization: String,
    pub own_department: String,
}

/// O que a própria pessoa pode, para a interface mostrar ou esconder botões.
#[derive(Debug, Clone)]
pub struct OwnCapabilities {
    pub role_id: Uuid,
    pub role_key: Option<&'static str>,
    pub department_id: Option<Uuid>,
    pub items: Vec<EffectiveCapability>,
}

#[must_use]
pub fn not_found() -> DomainError {
    DomainError::not_found("role.not_found")
}

/// As regras de segregação que o papel, sozinho, já viola.
#[must_use]
pub fn violated_alone(set: &RoleSet, rules: Vec<StoredRule>, role_id: Uuid) -> Vec<StoredRule> {
    let subject = Subject {
        role_id,
        department_id: None,
    };
    let alone = |r: &StoredRule| authz::violates(set, subject, &r.policy());
    rules.into_iter().filter(alone).collect()
}

#[async_trait]
pub trait RoleRepository: Send + Sync {
    async fn load(&self, org_id: Uuid) -> Result<OrgRoles, DomainError>;
}

/// Quem tem os papéis. Só membros ACTIVOS.
#[async_trait]
pub trait RoleHolders: Send + Sync {
    async fn counts(&self, org_id: Uuid) -> Result<HashMap<Uuid, i64>, DomainError>;
    async fn group_sync(
        &self,
        org_id: Uuid,
        group: &str,
        role_id: Uuid,
    ) -> Result<GroupSync, DomainError>;
    async fn subject(&self, org_id: Uuid, user_id: Uuid) -> Result<Option<Subject>, DomainError>;
    async fn own(
        &self,
        org_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<OwnCapabilities>, DomainError>;
}
