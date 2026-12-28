//! Adaptador Postgres dos conflitos de papel.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::role_conflict::{
    ConflictPosition, Resolution, RoleConflict, RoleConflictRepository,
};
use sqlx::PgPool;
use uuid::Uuid;

const SELECT: &str = "SELECT c.id, c.org_id, c.user_id, u.username, u.email, c.current_role_id,
            c.proposed_role_ids, c.odoo_groups, c.status, c.decision, c.applied_role_id,
            c.resolved_by, c.resolved_at, c.created_at
       FROM role_conflicts c JOIN users u ON u.id = c.user_id";

#[derive(sqlx::FromRow)]
struct ConflictRow {
    id: Uuid,
    org_id: Uuid,
    user_id: Uuid,
    username: String,
    email: String,
    current_role_id: Uuid,
    proposed_role_ids: Vec<Uuid>,
    odoo_groups: Vec<String>,
    status: String,
    decision: Option<String>,
    applied_role_id: Option<Uuid>,
    resolved_by: Option<Uuid>,
    resolved_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

impl From<ConflictRow> for RoleConflict {
    fn from(r: ConflictRow) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            user_id: r.user_id,
            username: r.username,
            email: r.email,
            current_role_id: r.current_role_id,
            proposed_role_ids: r.proposed_role_ids,
            odoo_groups: r.odoo_groups,
            status: r.status,
            decision: r.decision,
            applied_role_id: r.applied_role_id,
            resolved_by: r.resolved_by,
            resolved_at: r.resolved_at,
            created_at: r.created_at,
        }
    }
}

pub struct PgRoleConflicts {
    db: PgPool,
}

impl PgRoleConflicts {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl RoleConflictRepository for PgRoleConflicts {
    async fn page(
        &self,
        org_id: Uuid,
        status: &str,
        after: Option<ConflictPosition>,
        limit: i64,
    ) -> Result<Vec<RoleConflict>, DomainError> {
        let rows: Vec<ConflictRow> = sqlx::query_as(&format!(
            "{SELECT}
              WHERE c.org_id = $1 AND c.status = $2
                AND ($3::timestamptz IS NULL OR (c.created_at, c.id) > ($3, $4))
              ORDER BY c.created_at, c.id LIMIT $5"
        ))
        .bind(org_id)
        .bind(status)
        .bind(after.map(|p| p.at))
        .bind(after.map(|p| p.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(RoleConflict::from).collect())
    }

    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<RoleConflict>, DomainError> {
        let row: Option<ConflictRow> =
            sqlx::query_as(&format!("{SELECT} WHERE c.org_id = $1 AND c.id = $2"))
                .bind(org_id)
                .bind(id)
                .fetch_optional(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(row.map(RoleConflict::from))
    }

    async fn close(&self, org_id: Uuid, id: Uuid, how: &Resolution) -> Result<bool, DomainError> {
        let done = sqlx::query(
            "UPDATE role_conflicts SET status = 'resolved', decision = $3, applied_role_id = $4,
                    resolved_by = $5, resolved_at = now()
              WHERE org_id = $1 AND id = $2 AND status = 'pending'",
        )
        .bind(org_id)
        .bind(id)
        .bind(&how.decision)
        .bind(how.applied_role_id)
        .bind(how.resolved_by)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(done.rows_affected() > 0)
    }
}
