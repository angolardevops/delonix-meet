//! Contrato dos departamentos de uma organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Serialize, utoipa::ToSchema)]
pub struct Department {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    /// `manual` | `odoo` (este não se edita à mão).
    pub source: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub member_count: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DepartmentPage {
    pub items: Vec<Department>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct DepartmentReq {
    pub name: String,
}

/// Qualquer membro ACTIVO lê os departamentos da sua organização; mudá-los é de
/// quem gere as contas.
#[facade(version = "v1")]
pub trait Departments {
    #[requires("org.member")]
    async fn list(&self, caller: &Caller, page: PageRequest)
        -> Result<DepartmentPage, DomainError>;

    #[requires("org.member")]
    async fn get(&self, caller: &Caller, id: Uuid) -> Result<Department, DomainError>;

    #[requires("admin.manage_accounts")]
    async fn create(&self, caller: &Caller, cmd: DepartmentReq) -> Result<Department, DomainError>;

    #[requires("admin.manage_accounts")]
    async fn rename(
        &self,
        caller: &Caller,
        id: Uuid,
        cmd: DepartmentReq,
    ) -> Result<Department, DomainError>;

    #[requires("admin.manage_accounts")]
    async fn delete(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError>;
}
