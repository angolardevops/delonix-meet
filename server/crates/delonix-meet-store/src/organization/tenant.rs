//! Adaptador Postgres das organizações vistas pelo operador.

use async_trait::async_trait;
use delonix_meet_domain::organization::tenant::{
    PlanQuotas, RepositoryError, Tenant, TenantPosition, TenantRepository,
};
use sqlx::{postgres::PgRow, PgPool, Row};
use uuid::Uuid;

fn tenant(row: &PgRow) -> sqlx::Result<Tenant> {
    Ok(Tenant {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        slug: row.try_get("slug")?,
        domain: row.try_get("domain")?,
        created_at: row.try_get("created_at")?,
        member_count: row.try_get("member_count")?,
        max_groups: row.try_get("max_groups")?,
        max_rooms: row.try_get("max_rooms")?,
        max_meetings: row.try_get("max_meetings")?,
        max_storage_bytes: row.try_get("max_storage_bytes")?,
        max_seats: row.try_get("max_seats")?,
        max_concurrent_participants: row.try_get("max_concurrent_participants")?,
    })
}

fn boom(e: sqlx::Error) -> RepositoryError {
    RepositoryError::new(e)
}

pub struct PgTenants {
    db: PgPool,
    /// Subconsulta que conta os membros activos de `o.id`. Vem de `org.rs`, onde
    /// se decide a pertença.
    member_count: String,
}

impl PgTenants {
    #[must_use]
    pub fn new(db: PgPool, active_member_count: fn(&str) -> String) -> Self {
        Self {
            db,
            member_count: active_member_count("o.id"),
        }
    }

    fn select(&self) -> String {
        format!(
            "SELECT o.id, o.name, o.slug, o.domain, o.created_at,
                    {} AS member_count,
                    o.max_groups, o.max_rooms, o.max_meetings, o.max_storage_bytes,
                    o.max_seats, o.max_concurrent_participants
               FROM organizations o",
            self.member_count
        )
    }
}

#[async_trait]
impl TenantRepository for PgTenants {
    async fn list(
        &self,
        after: Option<&TenantPosition>,
        limit: i64,
    ) -> Result<Vec<Tenant>, RepositoryError> {
        let rows = sqlx::query(&format!(
            "{}
              WHERE ($1::text IS NULL OR (lower(o.name), o.id) > ($1, $2))
              ORDER BY lower(o.name), o.id LIMIT $3",
            self.select()
        ))
        .bind(after.map(|p| p.name.as_str()))
        .bind(after.map(|p| p.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        rows.iter()
            .map(tenant)
            .collect::<sqlx::Result<_>>()
            .map_err(boom)
    }

    async fn find(&self, org_id: Uuid) -> Result<Option<Tenant>, RepositoryError> {
        let row = sqlx::query(&format!("{} WHERE o.id = $1", self.select()))
            .bind(org_id)
            .fetch_optional(&self.db)
            .await
            .map_err(boom)?;
        row.as_ref().map(tenant).transpose().map_err(boom)
    }

    async fn set_quotas(&self, org_id: Uuid, quotas: &PlanQuotas) -> Result<bool, RepositoryError> {
        let done = sqlx::query(
            "UPDATE organizations SET max_groups = $2, max_rooms = $3, max_meetings = $4,
                 voice_media_backend = COALESCE($5, voice_media_backend),
                 voice_did_model = COALESCE($6, voice_did_model)
             WHERE id = $1",
        )
        .bind(org_id)
        .bind(quotas.max_groups)
        .bind(quotas.max_rooms)
        .bind(quotas.max_meetings)
        .bind(&quotas.voice_media_backend)
        .bind(&quotas.voice_did_model)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(done.rows_affected() > 0)
    }

    async fn set_seat_limit(
        &self,
        org_id: Uuid,
        limit: Option<i64>,
    ) -> Result<bool, RepositoryError> {
        let done = sqlx::query("UPDATE organizations SET max_seats = $2 WHERE id = $1")
            .bind(org_id)
            .bind(limit)
            .execute(&self.db)
            .await
            .map_err(boom)?;
        Ok(done.rows_affected() > 0)
    }

    async fn set_concurrency(
        &self,
        org_id: Uuid,
        limit: Option<i32>,
    ) -> Result<bool, RepositoryError> {
        let done =
            sqlx::query("UPDATE organizations SET max_concurrent_participants = $2 WHERE id = $1")
                .bind(org_id)
                .bind(limit)
                .execute(&self.db)
                .await
                .map_err(boom)?;
        Ok(done.rows_affected() > 0)
    }
}
