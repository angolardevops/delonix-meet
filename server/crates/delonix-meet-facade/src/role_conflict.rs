//! Contrato dos conflitos de papel que a sincronização do Odoo não decidiu.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Serialize, utoipa::ToSchema)]
pub struct RoleConflict {
    pub id: Uuid,
    pub org_id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub email: String,
    pub current_role_id: Uuid,
    pub proposed_role_ids: Vec<Uuid>,
    pub odoo_groups: Vec<String>,
    /// `pending` | `resolved` | `superseded`.
    pub status: String,
    pub decision: Option<String>,
    pub applied_role_id: Option<Uuid>,
    pub resolved_by: Option<Uuid>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RoleConflictPage {
    pub items: Vec<RoleConflict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ConflictQuery {
    /// Omissão: `pending`.
    pub status: Option<String>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ResolveConflictReq {
    /// `keep_current` | `apply_proposed`.
    pub decision: String,
    /// Obrigatório com `apply_proposed` quando há mais de um papel proposto.
    #[serde(default)]
    pub role_id: Option<Uuid>,
}

#[facade(version = "v1")]
pub trait RoleConflicts {
    #[requires("admin.manage_accounts")]
    async fn list(
        &self,
        caller: &Caller,
        query: ConflictQuery,
    ) -> Result<RoleConflictPage, DomainError>;

    #[requires("admin.manage_accounts")]
    async fn resolve(
        &self,
        caller: &Caller,
        conflict_id: Uuid,
        cmd: ResolveConflictReq,
    ) -> Result<RoleConflict, DomainError>;
}
