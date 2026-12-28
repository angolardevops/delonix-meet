//! Adaptador Postgres da segregação de funções.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::segregation::{
    duplicate_name, Acceptance, NewAcceptance, NewRule, RuleChange, RulePosition,
    SegregationRepository, StoredRule,
};
use sqlx::PgPool;
use uuid::Uuid;

const COLUMNS: &str =
    "id, org_id, name, description, capabilities, exempt_role_ids, created_at, updated_at";

#[derive(sqlx::FromRow)]
struct RuleRow {
    id: Uuid,
    org_id: Uuid,
    name: String,
    description: String,
    capabilities: Vec<String>,
    exempt_role_ids: Vec<Uuid>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl From<RuleRow> for StoredRule {
    fn from(r: RuleRow) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            name: r.name,
            description: r.description,
            capabilities: r.capabilities,
            exempt_role_ids: r.exempt_role_ids,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct AcceptanceRow {
    rule_id: Uuid,
    user_id: Uuid,
    role_id: Uuid,
    justification: String,
    accepted_by: Option<Uuid>,
    accepted_by_name: Option<String>,
    accepted_at: DateTime<Utc>,
}

impl From<AcceptanceRow> for Acceptance {
    fn from(a: AcceptanceRow) -> Self {
        Self {
            rule_id: a.rule_id,
            user_id: a.user_id,
            role_id: a.role_id,
            justification: a.justification,
            accepted_by: a.accepted_by,
            accepted_by_name: a.accepted_by_name,
            accepted_at: a.accepted_at,
        }
    }
}

fn duplicate(e: sqlx::Error) -> DomainError {
    match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => duplicate_name(),
        _ => DomainError::internal(e),
    }
}

fn rules(rows: Vec<RuleRow>) -> Vec<StoredRule> {
    rows.into_iter().map(StoredRule::from).collect()
}

pub struct PgSegregation {
    db: PgPool,
}

impl PgSegregation {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl SegregationRepository for PgSegregation {
    async fn page(
        &self,
        org_id: Uuid,
        after: Option<&RulePosition>,
        limit: i64,
    ) -> Result<Vec<StoredRule>, DomainError> {
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM sod_rules
              WHERE org_id = $1 AND ($2::text IS NULL OR (lower(name), id) > ($2, $3))
              ORDER BY lower(name), id LIMIT $4"
        ))
        .bind(org_id)
        .bind(after.map(|p| p.name.as_str()))
        .bind(after.map(|p| p.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map(rules)
        .map_err(DomainError::internal)
    }

    async fn all(&self, org_id: Uuid) -> Result<Vec<StoredRule>, DomainError> {
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM sod_rules WHERE org_id = $1 ORDER BY lower(name), id"
        ))
        .bind(org_id)
        .fetch_all(&self.db)
        .await
        .map(rules)
        .map_err(DomainError::internal)
    }

    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<StoredRule>, DomainError> {
        let row: Option<RuleRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM sod_rules WHERE org_id = $1 AND id = $2"
        ))
        .bind(org_id)
        .bind(id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(StoredRule::from))
    }

    async fn insert(&self, org_id: Uuid, rule: &NewRule) -> Result<Uuid, DomainError> {
        sqlx::query_scalar(
            "INSERT INTO sod_rules (org_id, name, description, capabilities, exempt_role_ids, created_by)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
        )
        .bind(org_id)
        .bind(&rule.name)
        .bind(&rule.description)
        .bind(&rule.capabilities)
        .bind(&rule.exempt_role_ids)
        .bind(rule.created_by)
        .fetch_one(&self.db)
        .await
        .map_err(duplicate)
    }

    async fn change(&self, org_id: Uuid, id: Uuid, change: &RuleChange) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE sod_rules SET name = COALESCE($3, name), description = COALESCE($4, description),
                    capabilities = COALESCE($5, capabilities),
                    exempt_role_ids = COALESCE($6, exempt_role_ids), updated_at = now()
              WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(id)
        .bind(&change.name)
        .bind(&change.description)
        .bind(&change.capabilities)
        .bind(&change.exempt_role_ids)
        .execute(&self.db)
        .await
        .map_err(duplicate)?;
        Ok(())
    }

    async fn delete(&self, org_id: Uuid, id: Uuid) -> Result<(), DomainError> {
        sqlx::query("DELETE FROM sod_rules WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(id)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn owner_role(&self, org_id: Uuid) -> Result<Uuid, DomainError> {
        sqlx::query_scalar("SELECT id FROM org_roles WHERE org_id = $1 AND system_key = 'owner'")
            .bind(org_id)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn known_roles(&self, org_id: Uuid, ids: &[Uuid]) -> Result<i64, DomainError> {
        sqlx::query_scalar("SELECT COUNT(*) FROM org_roles WHERE org_id = $1 AND id = ANY($2)")
            .bind(org_id)
            .bind(ids)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn acceptances(&self, org_id: Uuid) -> Result<Vec<Acceptance>, DomainError> {
        let rows: Vec<AcceptanceRow> = sqlx::query_as(
            "SELECT a.rule_id, a.user_id, a.role_id, a.justification, a.accepted_by,
                    u.username AS accepted_by_name, a.accepted_at
               FROM sod_risk_acceptances a JOIN sod_rules r ON r.id = a.rule_id
          LEFT JOIN users u ON u.id = a.accepted_by
              WHERE r.org_id = $1",
        )
        .bind(org_id)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Acceptance::from).collect())
    }

    async fn accept(&self, new: &NewAcceptance) -> Result<DateTime<Utc>, DomainError> {
        sqlx::query_scalar(
            "INSERT INTO sod_risk_acceptances (rule_id, user_id, role_id, justification, accepted_by)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (rule_id, user_id) DO UPDATE
                SET role_id = EXCLUDED.role_id, justification = EXCLUDED.justification,
                    accepted_by = EXCLUDED.accepted_by, accepted_at = now()
             RETURNING accepted_at",
        )
        .bind(new.rule_id)
        .bind(new.user_id)
        .bind(new.role_id)
        .bind(&new.justification)
        .bind(new.accepted_by)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}
