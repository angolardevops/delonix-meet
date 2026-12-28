//! Contrato do directório de pessoas de uma organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

/// Uma linha do directório: um membro (activo ou suspenso) ou um convite pendente.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct DirectoryEntry {
    /// `member` | `invitation`.
    pub kind: String,
    /// `user_id` num membro, `invitation_id` num convite.
    pub id: Uuid,
    pub user_id: Option<Uuid>,
    pub invitation_id: Option<Uuid>,
    pub name: String,
    pub email: String,
    pub role_id: Uuid,
    pub role_name: String,
    pub role_key: Option<String>,
    pub department_id: Option<Uuid>,
    pub department_name: Option<String>,
    /// `odoo_sso` | `invitation` | `code` | `registration` | `sso` | `api` | `manual`.
    pub origin: String,
    /// `active` | `invited` | `suspended`.
    pub status: String,
    /// Razão da suspensão (`suspended` | `inactive` | `guest_expired`), só em `suspended`.
    pub suspension_reason: Option<String>,
    pub last_access_at: Option<DateTime<Utc>>,
    /// Convite: quando expira. Convidado externo activo: quando o acesso expira.
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct UsersQuery {
    /// Nome, correio, papel ou departamento (termos em E, sem maiúsculas).
    pub q: Option<String>,
    /// Filtros pré-definidos separados por vírgulas (ver `GET /api/search/schemas/users`).
    pub filters: Option<String>,
    /// O domínio JSON da pesquisa profunda — ainda não ligado nesta linha (`search.filter_unsupported`).
    pub filter: Option<String>,
    /// `department` | `role` | `status` | `origin`.
    pub group_by: Option<String>,
    /// `name` (omissão) | `-name` | `-last_access_at` | `last_access_at`.
    pub order_by: Option<String>,
    pub department_id: Option<Uuid>,
    pub role_id: Option<Uuid>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DirectoryGroup {
    pub key: Option<String>,
    pub label: Option<String>,
    pub count: i64,
    /// Parâmetros a juntar para abrir o grupo (`department_id`, `role_id`, ou um filtro).
    #[schema(value_type = Object)]
    pub open: serde_json::Value,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DirectoryCounts {
    pub active: i64,
    pub invited: i64,
    pub suspended: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DirectoryPage {
    pub items: Vec<DirectoryEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
    /// Total do conjunto filtrado (exacto).
    pub total: i64,
    pub total_kind: &'static str,
    /// Contagens da org (ou do departamento de quem pede, se só gere esse).
    pub counts: DirectoryCounts,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<DirectoryGroup>>,
    /// `null` = toda a org; um id = só o departamento que quem pede gere.
    pub restricted_to_department: Option<Uuid>,
}

pub struct ListDirectory {
    pub query: UsersQuery,
    /// O departamento a que quem pede está preso, decidido pelo bordo a partir
    /// do papel. `None`: gere a organização inteira.
    pub restricted_to_department: Option<Uuid>,
}

#[facade(version = "v1")]
pub trait Directory {
    #[requires("admin.manage_accounts")]
    async fn list(&self, caller: &Caller, cmd: ListDirectory)
        -> Result<DirectoryPage, DomainError>;
}
