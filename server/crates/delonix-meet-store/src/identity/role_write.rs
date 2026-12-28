//! Adaptador Postgres da escrita dos papéis.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::role_write::{
    duplicate_group, duplicate_name, NewRole, RoleChange, RoleWriter, Values,
};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::role::recompute_effective;

/// A pertença vista por quem apaga um papel. A regra vive em `org.rs`.
#[async_trait]
pub trait RoleMembers: Send + Sync {
    /// Passa toda a gente de um papel para outro; devolve quem mudou.
    async fn reassign(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        org_id: Uuid,
        from: Uuid,
        to: Uuid,
    ) -> Result<Vec<Uuid>, DomainError>;
    /// O que a base de dados recusa ao fechar (o último Proprietário).
    fn refused(&self, e: sqlx::Error) -> DomainError;
}

pub struct PgRoleWriter<M> {
    db: PgPool,
    members: M,
}

impl<M: RoleMembers> PgRoleWriter<M> {
    #[must_use]
    pub fn new(db: PgPool, members: M) -> Self {
        Self { db, members }
    }

    async fn begin(&self) -> Result<Transaction<'static, Postgres>, DomainError> {
        self.db.begin().await.map_err(DomainError::internal)
    }
}

fn or_duplicate(error: fn() -> DomainError) -> impl Fn(sqlx::Error) -> DomainError {
    move |e| match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => error(),
        _ => DomainError::internal(e),
    }
}

async fn commit(tx: Transaction<'_, Postgres>) -> Result<(), DomainError> {
    tx.commit().await.map_err(DomainError::internal)
}

async fn write_values(
    db: &mut PgConnection,
    role_id: Uuid,
    values: &Values,
) -> Result<(), DomainError> {
    sqlx::query("DELETE FROM org_role_capabilities WHERE role_id = $1")
        .bind(role_id)
        .execute(&mut *db)
        .await
        .map_err(DomainError::internal)?;
    let (capabilities, stored): (Vec<&str>, Vec<&str>) =
        values.iter().map(|(c, v)| (c.as_str(), v.as_str())).unzip();
    sqlx::query(
        "INSERT INTO org_role_capabilities (role_id, capability, value)
         SELECT $1, c, v FROM unnest($2::text[], $3::text[]) AS t(c, v) WHERE v <> 'inherit'",
    )
    .bind(role_id)
    .bind(&capabilities)
    .bind(&stored)
    .execute(&mut *db)
    .await
    .map_err(DomainError::internal)?;
    Ok(())
}

async fn set_group(
    db: &mut PgConnection,
    role_id: Uuid,
    group: Option<&str>,
) -> Result<(), DomainError> {
    sqlx::query("UPDATE org_roles SET odoo_group = $2 WHERE id = $1")
        .bind(role_id)
        .bind(group)
        .execute(&mut *db)
        .await
        .map_err(or_duplicate(duplicate_group))?;
    Ok(())
}

#[async_trait]
impl<M: RoleMembers> RoleWriter for PgRoleWriter<M> {
    async fn department_exists(&self, org_id: Uuid, id: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM departments WHERE org_id = $1 AND id = $2)",
        )
        .bind(org_id)
        .bind(id)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn name_taken(&self, org_id: Uuid, name: &str) -> Result<bool, DomainError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM org_roles WHERE org_id = $1 AND lower(name) = lower($2))",
        )
        .bind(org_id)
        .bind(name)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn pending_invitations(&self, org_id: Uuid, role_id: Uuid) -> Result<i64, DomainError> {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM org_invitations
              WHERE org_id = $1 AND role_id = $2 AND status = 'pending'",
        )
        .bind(org_id)
        .bind(role_id)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn insert(&self, org_id: Uuid, role: &NewRole, by: Uuid) -> Result<(), DomainError> {
        let def = &role.def;
        let mut tx = self.begin().await?;
        sqlx::query(
            "INSERT INTO org_roles (id, org_id, name, description, inherits_from, scope,
                                    scope_department_id, max_simultaneous_destinations,
                                    max_external_guests_per_month, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(def.id)
        .bind(org_id)
        .bind(&def.name)
        .bind(&role.description)
        .bind(def.inherits_from)
        .bind(def.scope.kind())
        .bind(def.scope.department_id())
        .bind(def.limits.max_simultaneous_destinations)
        .bind(def.limits.max_external_guests_per_month)
        .bind(by)
        .execute(&mut *tx)
        .await
        .map_err(or_duplicate(duplicate_name))?;
        write_values(&mut tx, def.id, &def.values).await?;
        if let Some(group) = &role.odoo_group {
            set_group(&mut tx, def.id, Some(group)).await?;
        }
        recompute_effective(&mut tx, org_id).await?;
        commit(tx).await
    }

    async fn change(
        &self,
        org_id: Uuid,
        role_id: Uuid,
        change: &RoleChange,
        by: Uuid,
    ) -> Result<(), DomainError> {
        let limits = change.limits.as_ref();
        let mut tx = self.begin().await?;
        sqlx::query(
            "UPDATE org_roles SET
                name = COALESCE($3, name),
                description = COALESCE($4, description),
                inherits_from = COALESCE($5, inherits_from),
                scope = COALESCE($6, scope),
                scope_department_id = CASE WHEN $6::text IS NULL THEN scope_department_id ELSE $7 END,
                max_simultaneous_destinations = CASE WHEN $8 THEN $9 ELSE max_simultaneous_destinations END,
                max_external_guests_per_month = CASE WHEN $8 THEN $10 ELSE max_external_guests_per_month END,
                updated_at = now(), updated_by = $11
              WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(role_id)
        .bind(&change.name)
        .bind(&change.description)
        .bind(change.inherits_from)
        .bind(change.scope.map(|s| s.kind()))
        .bind(change.scope.and_then(|s| s.department_id()))
        .bind(limits.is_some())
        .bind(limits.and_then(|l| l.max_simultaneous_destinations))
        .bind(limits.and_then(|l| l.max_external_guests_per_month))
        .bind(by)
        .execute(&mut *tx)
        .await
        .map_err(or_duplicate(duplicate_name))?;
        if let Some(group) = &change.odoo_group {
            set_group(&mut tx, role_id, group.as_deref()).await?;
        }
        recompute_effective(&mut tx, org_id).await?;
        commit(tx).await
    }

    async fn set_values(
        &self,
        org_id: Uuid,
        role_id: Uuid,
        values: &Values,
        by: Uuid,
    ) -> Result<(), DomainError> {
        let mut tx = self.begin().await?;
        write_values(&mut tx, role_id, values).await?;
        sqlx::query("UPDATE org_roles SET updated_at = now(), updated_by = $2 WHERE id = $1")
            .bind(role_id)
            .bind(by)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        recompute_effective(&mut tx, org_id).await?;
        commit(tx).await
    }

    async fn delete(
        &self,
        org_id: Uuid,
        role_id: Uuid,
        reassign_to: Option<Uuid>,
    ) -> Result<Vec<Uuid>, DomainError> {
        let mut tx = self.begin().await?;
        let mut moved = Vec::new();
        if let Some(to) = reassign_to {
            moved = self.members.reassign(&mut tx, org_id, role_id, to).await?;
            sqlx::query(
                "UPDATE org_invitations SET role_id = $3
                  WHERE org_id = $1 AND role_id = $2 AND status = 'pending'",
            )
            .bind(org_id)
            .bind(role_id)
            .bind(to)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        }
        // Os convites já fechados que apontem para o papel caem com ele.
        for sql in [
            "DELETE FROM org_invitations WHERE org_id = $1 AND role_id = $2",
            "DELETE FROM org_roles WHERE org_id = $1 AND id = $2",
        ] {
            sqlx::query(sql)
                .bind(org_id)
                .bind(role_id)
                .execute(&mut *tx)
                .await
                .map_err(DomainError::internal)?;
        }
        recompute_effective(&mut tx, org_id).await?;
        tx.commit().await.map_err(|e| self.members.refused(e))?;
        Ok(moved)
    }
}
