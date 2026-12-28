//! Adaptador Postgres dos convites.

use async_trait::async_trait;
use delonix_meet_domain::organization::invitation::{
    Invitation, InvitationRepository, InvitationSearch, RepositoryError, StoredToken,
};
use sqlx::{postgres::PgRow, PgPool, Row};
use uuid::Uuid;

const INVITATION_COLUMNS: &str = "i.id, i.org_id, i.email, i.role_id, r.name AS role_name, i.department_id, \
     d.name AS department_name, i.external, i.delivery, i.token_prefix, \
     CASE WHEN i.status = 'pending' AND i.expires_at <= now() THEN 'expired' ELSE i.status END AS status, \
     i.expires_at, i.invited_by, i.created_at, i.resent_at, i.accepted_at";
const INVITATION_FROM: &str =
    "org_invitations i JOIN org_roles r ON r.id = i.role_id LEFT JOIN departments d ON d.id = i.department_id";

fn invitation(row: &PgRow) -> sqlx::Result<Invitation> {
    Ok(Invitation {
        id: row.try_get("id")?,
        org_id: row.try_get("org_id")?,
        email: row.try_get("email")?,
        role_id: row.try_get("role_id")?,
        role_name: row.try_get("role_name")?,
        department_id: row.try_get("department_id")?,
        department_name: row.try_get("department_name")?,
        external: row.try_get("external")?,
        delivery: row.try_get("delivery")?,
        token_prefix: row.try_get("token_prefix")?,
        status: row.try_get("status")?,
        expires_at: row.try_get("expires_at")?,
        invited_by: row.try_get("invited_by")?,
        created_at: row.try_get("created_at")?,
        resent_at: row.try_get("resent_at")?,
        accepted_at: row.try_get("accepted_at")?,
    })
}

fn boom(e: sqlx::Error) -> RepositoryError {
    RepositoryError::new(e)
}

pub struct PgInvitations {
    db: PgPool,
}

impl PgInvitations {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl InvitationRepository for PgInvitations {
    async fn list(
        &self,
        org_id: Uuid,
        search: &InvitationSearch,
    ) -> Result<Vec<Invitation>, RepositoryError> {
        let rows = sqlx::query(&format!(
            "SELECT * FROM (SELECT {INVITATION_COLUMNS} FROM {INVITATION_FROM} WHERE i.org_id = $1
                              AND ($5::uuid IS NULL OR i.department_id = $5)) x
              WHERE ($2 = 'all' OR x.status = $2)
                AND ($3::timestamptz IS NULL OR (x.created_at, x.id) > ($3, $4))
              ORDER BY x.created_at, x.id LIMIT $6"
        ))
        .bind(org_id)
        .bind(&search.status)
        .bind(search.after.map(|p| p.at))
        .bind(search.after.map(|p| p.id).unwrap_or_default())
        .bind(search.department_id)
        .bind(search.limit)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        rows.iter()
            .map(invitation)
            .collect::<sqlx::Result<_>>()
            .map_err(boom)
    }

    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<Invitation>, RepositoryError> {
        let row = sqlx::query(&format!(
            "SELECT {INVITATION_COLUMNS} FROM {INVITATION_FROM} WHERE i.org_id = $1 AND i.id = $2"
        ))
        .bind(org_id)
        .bind(id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        row.as_ref().map(invitation).transpose().map_err(boom)
    }

    async fn revoke(&self, org_id: Uuid, id: Uuid) -> Result<bool, RepositoryError> {
        let done = sqlx::query(
            "UPDATE org_invitations SET status = 'revoked'
              WHERE org_id = $1 AND id = $2 AND status = 'pending'",
        )
        .bind(org_id)
        .bind(id)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(done.rows_affected() > 0)
    }

    async fn rotate(
        &self,
        org_id: Uuid,
        id: Uuid,
        token: &StoredToken,
        hours: i64,
    ) -> Result<bool, RepositoryError> {
        let done = sqlx::query(
            "UPDATE org_invitations
                SET token_hash = $3, token_prefix = $4, expires_at = now() + make_interval(hours => $5),
                    status = 'pending', resent_at = now()
              WHERE org_id = $1 AND id = $2 AND status = 'pending'",
        )
        .bind(org_id)
        .bind(id)
        .bind(&token.hash)
        .bind(&token.prefix)
        .bind(hours as i32)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(done.rows_affected() > 0)
    }

    async fn expire_overdue(&self) -> Result<u64, RepositoryError> {
        let done = sqlx::query(
            "UPDATE org_invitations SET status = 'expired'
              WHERE status = 'pending' AND expires_at <= now()",
        )
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(done.rows_affected())
    }
}
