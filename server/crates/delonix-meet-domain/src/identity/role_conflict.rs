//! Um conflito de papel: o Odoo propõe papéis e uma pessoa decide.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub const PENDING: &str = "pending";

#[derive(Debug, Clone)]
pub struct RoleConflict {
    pub id: Uuid,
    pub org_id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub email: String,
    pub current_role_id: Uuid,
    pub proposed_role_ids: Vec<Uuid>,
    pub odoo_groups: Vec<String>,
    pub status: String,
    pub decision: Option<String>,
    pub applied_role_id: Option<Uuid>,
    pub resolved_by: Option<Uuid>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// O último conflito da página anterior.
#[derive(Debug, Clone, Copy)]
pub struct ConflictPosition {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

#[derive(Debug, Clone)]
pub struct Resolution {
    pub decision: String,
    pub applied_role_id: Option<Uuid>,
    pub resolved_by: Uuid,
}

pub fn status_filter(raw: Option<String>) -> Result<String, DomainError> {
    let status = raw.unwrap_or_else(|| PENDING.into());
    if !matches!(status.as_str(), PENDING | "resolved" | "superseded") {
        return Err(
            DomainError::invalid("role_conflict.invalid_status", "estado desconhecido")
                .with_field("status", "pending | resolved | superseded"),
        );
    }
    Ok(status)
}

#[must_use]
pub fn not_found() -> DomainError {
    DomainError::not_found("role_conflict.not_found")
}

#[must_use]
pub fn not_pending() -> DomainError {
    DomainError::conflict("role_conflict.not_pending", "o conflito já foi decidido")
}

/// O papel a aplicar, ou `None` para manter o actual. Só vale um dos papéis que
/// o Odoo propôs; com mais de um, quem decide diz qual.
pub fn decide(
    conflict: &RoleConflict,
    decision: &str,
    role_id: Option<Uuid>,
) -> Result<Option<Uuid>, DomainError> {
    if conflict.status != PENDING {
        return Err(not_pending());
    }
    match decision {
        "keep_current" => Ok(None),
        "apply_proposed" => match (role_id, conflict.proposed_role_ids.as_slice()) {
            (Some(role), proposed) if proposed.contains(&role) => Ok(Some(role)),
            (None, [only]) => Ok(Some(*only)),
            _ => Err(DomainError::invalid(
                "role_conflict.role_required",
                "indique qual dos papéis propostos aplicar",
            )
            .with_field("role_id", "um de proposed_role_ids")),
        },
        _ => Err(
            DomainError::invalid("role_conflict.invalid_decision", "decisão desconhecida")
                .with_field("decision", "keep_current | apply_proposed"),
        ),
    }
}

#[async_trait]
pub trait RoleConflictRepository: Send + Sync {
    async fn page(
        &self,
        org_id: Uuid,
        status: &str,
        after: Option<ConflictPosition>,
        limit: i64,
    ) -> Result<Vec<RoleConflict>, DomainError>;
    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<RoleConflict>, DomainError>;
    /// Fecha o conflito, se ainda estiver por decidir; `false` = já não estava.
    async fn close(&self, org_id: Uuid, id: Uuid, how: &Resolution) -> Result<bool, DomainError>;
}

/// A atribuição de papéis, que é da pertença.
#[async_trait]
pub trait RoleGrants: Send + Sync {
    /// Ninguém atribui um papel com mais permissões do que as suas.
    async fn ensure_can_assign(
        &self,
        org_id: Uuid,
        actor: Uuid,
        role_id: Uuid,
    ) -> Result<(), DomainError>;
    async fn apply(&self, org_id: Uuid, user_id: Uuid, role_id: Uuid) -> Result<(), DomainError>;
}
