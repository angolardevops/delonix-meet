//! Contrato das acções sobre muitas pessoas ou convites, item a item.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Serialize, utoipa::ToSchema)]
pub struct BulkItemResult {
    /// `member` | `invitation`.
    pub kind: &'static str,
    pub id: Uuid,
    pub ok: bool,
    /// Houve mudança (um item já no estado pedido dá `ok` sem mudança).
    pub changed: bool,
    pub code: Option<String>,
    pub message: Option<String>,
    /// Só em `resend_invitation`: o token novo, esta única vez.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl BulkItemResult {
    #[must_use]
    pub fn done(kind: &'static str, id: Uuid, changed: bool, token: Option<String>) -> Self {
        Self {
            kind,
            id,
            ok: true,
            changed,
            code: None,
            message: None,
            token,
        }
    }

    #[must_use]
    pub fn failed(kind: &'static str, id: Uuid, code: String, message: String) -> Self {
        Self {
            kind,
            id,
            ok: false,
            changed: false,
            code: Some(code),
            message: Some(message),
            token: None,
        }
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct BulkActionReq {
    /// `change_role` | `change_department` | `resend_invitation` | `revoke_invitation` | `suspend` | `reactivate`.
    pub action: String,
    #[serde(default)]
    pub user_ids: Vec<Uuid>,
    #[serde(default)]
    pub invitation_ids: Vec<Uuid>,
    /// `change_role`.
    #[serde(default)]
    pub role_id: Option<Uuid>,
    /// `change_department`; `null` tira o departamento.
    #[serde(default)]
    pub department_id: Option<Uuid>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct BulkActionResult {
    pub action: String,
    pub succeeded: usize,
    pub failed: usize,
    pub results: Vec<BulkItemResult>,
}

/// `within` é o departamento a que quem pede está limitado; `None` é a
/// organização toda.
#[facade(version = "v1")]
pub trait BulkActions {
    #[requires("admin.manage_accounts")]
    async fn run(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        cmd: BulkActionReq,
    ) -> Result<BulkActionResult, DomainError>;
}
