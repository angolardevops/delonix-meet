//! Adaptador Postgres dos departamentos.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::organization::department::{
    Department, DepartmentPosition, DepartmentRepository, RepositoryError,
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// A pertença vista pelos departamentos. A regra vive em `org.rs`, e este
/// adaptador não a repete.
#[async_trait]
pub trait DepartmentMembers: Send + Sync {
    /// Membros activos por departamento.
    async fn counts(&self, db: &PgPool, org_id: Uuid) -> Result<HashMap<Uuid, i64>, sqlx::Error>;
    /// Tira o departamento a quem o tinha; devolve quantas pessoas eram.
    async fn clear(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        org_id: Uuid,
        department_id: Uuid,
    ) -> Result<u64, sqlx::Error>;
}

#[derive(sqlx::FromRow)]
struct DepartmentRow {
    id: Uuid,
    org_id: Uuid,
    name: String,
    source: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl DepartmentRow {
    fn with(self, counts: &HashMap<Uuid, i64>) -> Department {
        Department {
            member_count: counts.get(&self.id).copied().unwrap_or(0),
            id: self.id,
            org_id: self.org_id,
            name: self.name,
            source: self.source,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

fn duplicate(e: sqlx::Error) -> DomainError {
    match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => DomainError::conflict(
            "department.duplicate_name",
            "já existe um departamento com esse nome",
        ),
        _ => DomainError::internal(e),
    }
}

pub struct PgDepartments<M> {
    db: PgPool,
    members: M,
}

impl<M: DepartmentMembers> PgDepartments<M> {
    #[must_use]
    pub fn new(db: PgPool, members: M) -> Self {
        Self { db, members }
    }

    async fn delete_tx(&self, org_id: Uuid, id: Uuid) -> Result<u64, sqlx::Error> {
        let mut tx = self.db.begin().await?;
        let cleared = self.members.clear(&mut tx, org_id, id).await?;
        sqlx::query(
            "UPDATE org_invitations SET department_id = NULL WHERE org_id = $1 AND department_id = $2",
        )
        .bind(org_id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM departments WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(cleared)
    }
}

#[async_trait]
impl<M: DepartmentMembers> DepartmentRepository for PgDepartments<M> {
    async fn list(
        &self,
        org_id: Uuid,
        after: Option<&DepartmentPosition>,
        limit: i64,
    ) -> Result<Vec<Department>, RepositoryError> {
        let rows: Vec<DepartmentRow> = sqlx::query_as(
            "SELECT id, org_id, name, source, created_at, updated_at FROM departments
              WHERE org_id = $1 AND ($2::text IS NULL OR (lower(name), id) > ($2, $3))
              ORDER BY lower(name), id LIMIT $4",
        )
        .bind(org_id)
        .bind(after.map(|p| p.name.as_str()))
        .bind(after.map(|p| p.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(RepositoryError::new)?;
        let counts = self.members.counts(&self.db, org_id).await;
        let counts = counts.map_err(RepositoryError::new)?;
        Ok(rows.into_iter().map(|r| r.with(&counts)).collect())
    }

    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<Department>, RepositoryError> {
        let row: Option<DepartmentRow> = sqlx::query_as(
            "SELECT id, org_id, name, source, created_at, updated_at FROM departments
              WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(id)
        .fetch_optional(&self.db)
        .await
        .map_err(RepositoryError::new)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let counts = self.members.counts(&self.db, org_id).await;
        Ok(Some(row.with(&counts.map_err(RepositoryError::new)?)))
    }

    async fn insert(&self, org_id: Uuid, name: &str) -> Result<Uuid, DomainError> {
        sqlx::query_scalar("INSERT INTO departments (org_id, name) VALUES ($1, $2) RETURNING id")
            .bind(org_id)
            .bind(name)
            .fetch_one(&self.db)
            .await
            .map_err(duplicate)
    }

    async fn rename(&self, org_id: Uuid, id: Uuid, name: &str) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE departments SET name = $3, updated_at = now() WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(id)
        .bind(name)
        .execute(&self.db)
        .await
        .map_err(duplicate)?;
        Ok(())
    }

    async fn scopes_a_role(&self, org_id: Uuid, id: Uuid) -> Result<bool, RepositoryError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM org_roles WHERE org_id = $1 AND scope_department_id = $2)",
        )
        .bind(org_id)
        .bind(id)
        .fetch_one(&self.db)
        .await
        .map_err(RepositoryError::new)
    }

    async fn delete(&self, org_id: Uuid, id: Uuid) -> Result<u64, RepositoryError> {
        self.delete_tx(org_id, id)
            .await
            .map_err(RepositoryError::new)
    }
}
