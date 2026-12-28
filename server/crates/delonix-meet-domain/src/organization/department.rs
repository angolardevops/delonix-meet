//! Os departamentos de uma organização.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub use crate::identity::api_key::RepositoryError;

const MAX_NAME: usize = 80;

#[derive(Debug, Clone)]
pub struct Department {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    /// `manual` | `odoo`.
    pub source: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub member_count: i64,
}

impl Department {
    /// Um departamento do Odoo só se muda no Odoo; `message` diz o que fazer lá.
    pub fn ensure_editable(&self, message: &'static str) -> Result<(), DomainError> {
        if self.source == "odoo" {
            return Err(DomainError::conflict("department.managed_by_odoo", message));
        }
        Ok(())
    }
}

pub fn validate_name(raw: &str) -> Result<String, DomainError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME {
        return Err(
            DomainError::invalid("department.invalid_name", "nome com 1–80 caracteres")
                .with_field("name", "1–80"),
        );
    }
    Ok(name.to_string())
}

/// A última linha mostrada, na ordem do nome.
#[derive(Debug, Clone)]
pub struct DepartmentPosition {
    pub name: String,
    pub id: Uuid,
}

#[async_trait]
pub trait DepartmentRepository: Send + Sync {
    async fn list(
        &self,
        org_id: Uuid,
        after: Option<&DepartmentPosition>,
        limit: i64,
    ) -> Result<Vec<Department>, RepositoryError>;
    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<Department>, RepositoryError>;
    /// Um nome repetido é `department.duplicate_name`.
    async fn insert(&self, org_id: Uuid, name: &str) -> Result<Uuid, DomainError>;
    async fn rename(&self, org_id: Uuid, id: Uuid, name: &str) -> Result<(), DomainError>;
    /// Há papéis cujo âmbito é este departamento?
    async fn scopes_a_role(&self, org_id: Uuid, id: Uuid) -> Result<bool, RepositoryError>;
    /// Apaga-o e deixa sem departamento as pessoas e os convites que o tinham.
    /// Devolve quantas pessoas eram.
    async fn delete(&self, org_id: Uuid, id: Uuid) -> Result<u64, RepositoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(validate_name("  Vendas ").unwrap(), "Vendas");
        assert!(validate_name(&"é".repeat(80)).is_ok());
        for bad in ["", "  ", &"a".repeat(81)] {
            assert_eq!(
                validate_name(bad).unwrap_err().code,
                "department.invalid_name"
            );
        }
    }
}
