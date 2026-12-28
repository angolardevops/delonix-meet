//! Acções em massa sobre membros e convites: cada item é atómico por si.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

const MAX_ITEMS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkAction {
    /// O papel pode faltar no pedido: recusa-se item a item.
    ChangeRole(Option<Uuid>),
    /// `None` tira o departamento.
    ChangeDepartment(Option<Uuid>),
    ResendInvitation,
    RevokeInvitation,
    Suspend,
    Reactivate,
}

impl BulkAction {
    pub fn parse(
        action: &str,
        role_id: Option<Uuid>,
        department_id: Option<Uuid>,
    ) -> Result<Self, DomainError> {
        Ok(match action {
            "change_role" => Self::ChangeRole(role_id),
            "change_department" => Self::ChangeDepartment(department_id),
            "resend_invitation" => Self::ResendInvitation,
            "revoke_invitation" => Self::RevokeInvitation,
            "suspend" => Self::Suspend,
            "reactivate" => Self::Reactivate,
            _ => return Err(DomainError::invalid("bulk.invalid_action", "acção desconhecida")
                .with_field("action", "change_role | change_department | resend_invitation | revoke_invitation | suspend | reactivate")),
        })
    }
}

pub fn ensure_size(items: usize) -> Result<(), DomainError> {
    if items == 0 {
        return Err(
            DomainError::invalid("bulk.empty", "sem itens").with_field("user_ids", "≥ 1 item")
        );
    }
    if items > MAX_ITEMS {
        return Err(
            DomainError::invalid("bulk.too_many", format!("no máximo {MAX_ITEMS} itens"))
                .with_field("user_ids", "≤ 200 itens"),
        );
    }
    Ok(())
}

pub fn required_role(role_id: Option<Uuid>) -> Result<Uuid, DomainError> {
    role_id.ok_or_else(|| {
        DomainError::invalid("bulk.role_required", "change_role exige role_id")
            .with_field("role_id", "uuid")
    })
}

#[must_use]
pub fn not_applicable(message: &str) -> DomainError {
    DomainError::precondition("bulk.not_applicable", message)
}

/// Uma pertença, activa ou suspensa.
#[derive(Debug, Clone)]
pub struct MemberSnapshot {
    pub role_id: Uuid,
    pub department_id: Option<Uuid>,
    pub archived_reason: Option<String>,
}

/// O que se pode fazer a uma pertença. As regras (último Proprietário, lugares,
/// escalada de papel) são de quem a implementa, uma só vez.
#[async_trait]
pub trait MemberAdministration: Send + Sync {
    async fn find(
        &self,
        org_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<MemberSnapshot>, DomainError>;
    /// Regista a própria auditoria, com os nomes dos papéis.
    async fn assign_role(
        &self,
        org_id: Uuid,
        actor: Uuid,
        user_id: Uuid,
        role_id: Uuid,
    ) -> Result<bool, DomainError>;
    async fn set_department(
        &self,
        org_id: Uuid,
        user_id: Uuid,
        department_id: Option<Uuid>,
    ) -> Result<bool, DomainError>;
    async fn suspend(&self, org_id: Uuid, user_id: Uuid, actor: Uuid) -> Result<bool, DomainError>;
    async fn reactivate(&self, org_id: Uuid, user_id: Uuid) -> Result<bool, DomainError>;
}
