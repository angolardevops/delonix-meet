//! Adaptador Postgres dos convites.

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::organization::entry_rules::EntryRulesRepository;
use delonix_meet_domain::organization::invitation::{
    self as rules, AcceptedInvitation, Invitation, InvitationAcceptance, InvitationRepository,
    InvitationSearch, InvitedRole, NewInvitation, PendingInvitation, RepositoryError, StoredToken,
};
use sqlx::{postgres::PgRow, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use super::entry_rules::PgEntryRules;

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

    async fn role(
        &self,
        org_id: Uuid,
        role_id: Uuid,
    ) -> Result<Option<InvitedRole>, RepositoryError> {
        let key: Option<Option<String>> =
            sqlx::query_scalar("SELECT system_key FROM org_roles WHERE org_id = $1 AND id = $2")
                .bind(org_id)
                .bind(role_id)
                .fetch_optional(&self.db)
                .await
                .map_err(boom)?;
        Ok(key.map(|system_key| InvitedRole { system_key }))
    }

    async fn has_department(&self, org_id: Uuid, id: Uuid) -> Result<bool, RepositoryError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM departments WHERE org_id = $1 AND id = $2)",
        )
        .bind(org_id)
        .bind(id)
        .fetch_one(&self.db)
        .await
        .map_err(boom)
    }

    async fn org_domain(&self, org_id: Uuid) -> Result<String, RepositoryError> {
        sqlx::query_scalar("SELECT email_domain FROM organizations WHERE id = $1")
            .bind(org_id)
            .fetch_one(&self.db)
            .await
            .map_err(boom)
    }

    async fn guest_limit(&self, role_id: Uuid) -> Result<Option<i32>, RepositoryError> {
        sqlx::query_scalar("SELECT eff_max_external_guests_per_month FROM org_roles WHERE id = $1")
            .bind(role_id)
            .fetch_one(&self.db)
            .await
            .map_err(boom)
    }

    async fn guests_invited_this_month(
        &self,
        org_id: Uuid,
        by: Uuid,
    ) -> Result<i64, RepositoryError> {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM org_invitations
              WHERE org_id = $1 AND invited_by = $2 AND external
                AND created_at >= (date_trunc('month', now() AT TIME ZONE 'Africa/Luanda') AT TIME ZONE 'Africa/Luanda')",
        )
        .bind(org_id)
        .bind(by)
        .fetch_one(&self.db)
        .await
        .map_err(boom)
    }

    async fn insert(&self, new: &NewInvitation) -> Result<Uuid, DomainError> {
        // Um convite pendente mas já expirado não bloqueia um novo (o sweeper é
        // de hora a hora).
        sqlx::query(
            "UPDATE org_invitations SET status = 'expired'
              WHERE org_id = $1 AND lower(email) = $2 AND status = 'pending' AND expires_at <= now()",
        )
        .bind(new.org_id)
        .bind(&new.email)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        sqlx::query_scalar(
            "INSERT INTO org_invitations (org_id, email, role_id, department_id, external, delivery,
                                          token_hash, token_prefix, expires_at, invited_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now() + make_interval(hours => $9), $10)
             RETURNING id",
        )
        .bind(new.org_id)
        .bind(&new.email)
        .bind(new.role_id)
        .bind(new.department_id)
        .bind(new.external)
        .bind(&new.delivery)
        .bind(&new.token.hash)
        .bind(&new.token.prefix)
        .bind(new.hours as i32)
        .bind(new.invited_by)
        .fetch_one(&self.db)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(db) if db.is_unique_violation() => DomainError::conflict(
                "invitation.already_pending",
                "já há um convite pendente para este correio — reenvie-o",
            ),
            _ => DomainError::internal(e),
        })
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

    async fn retarget(
        &self,
        org_id: Uuid,
        id: Uuid,
        role_id: Uuid,
        department_id: Option<Uuid>,
    ) -> Result<bool, DomainError> {
        let done = sqlx::query(
            "UPDATE org_invitations SET role_id = $3, department_id = $4
              WHERE org_id = $1 AND id = $2 AND status = 'pending'
                AND (role_id <> $3 OR department_id IS DISTINCT FROM $4)
                AND EXISTS (SELECT 1 FROM org_roles WHERE org_id = $1 AND id = $3
                             AND system_key IS DISTINCT FROM 'owner')",
        )
        .bind(org_id)
        .bind(id)
        .bind(role_id)
        .bind(department_id)
        .execute(&self.db)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(db) if db.is_foreign_key_violation() => {
                DomainError::not_found("department.not_found")
            }
            _ => DomainError::internal(e),
        })?;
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

/// A pertença que um convite activa.
pub struct Activation {
    pub org_id: Uuid,
    pub user_id: Uuid,
    pub role_id: Uuid,
    pub department_id: Option<Uuid>,
    pub origin: &'static str,
    pub access_expires_at: Option<DateTime<Utc>>,
}

/// Activa a pertença dentro da transacção que aceita o convite. A regra vive em
/// `org.rs` (outra organização, lugares, último dono), e este adaptador não a
/// repete.
#[async_trait]
pub trait MembershipActivator: Send + Sync {
    async fn activate(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        member: &Activation,
    ) -> Result<(), DomainError>;
    /// Os gatilhos da pertença também recusam no COMMIT.
    fn refusal(&self, e: sqlx::Error) -> DomainError;
}

#[derive(sqlx::FromRow)]
struct PendingRow {
    id: Uuid,
    org_id: Uuid,
    email: String,
    role_id: Uuid,
    department_id: Option<Uuid>,
    external: bool,
    delivery: String,
    expires_at: DateTime<Utc>,
    token_hash: String,
}

pub struct PgInvitationAcceptance<M> {
    db: PgPool,
    members: M,
}

impl<M: MembershipActivator> PgInvitationAcceptance<M> {
    #[must_use]
    pub fn new(db: PgPool, members: M) -> Self {
        Self { db, members }
    }

    /// O convite do token, preso até ao fim da transacção.
    async fn lock(
        tx: &mut Transaction<'_, Postgres>,
        token_hash: &str,
    ) -> Result<PendingInvitation, DomainError> {
        let row: Option<PendingRow> = sqlx::query_as(
            "SELECT id, org_id, email, role_id, department_id, external, delivery, expires_at, token_hash
               FROM org_invitations WHERE token_hash = $1 AND status = 'pending' FOR UPDATE",
        )
        .bind(token_hash)
        .fetch_optional(&mut **tx)
        .await
        .map_err(DomainError::internal)?;
        let row = row.ok_or_else(rules::not_found)?;
        if !crypto::ct_eq(row.token_hash.as_bytes(), token_hash.as_bytes()) {
            return Err(rules::not_found());
        }
        Ok(PendingInvitation {
            id: row.id,
            org_id: row.org_id,
            email: row.email,
            role_id: row.role_id,
            department_id: row.department_id,
            external: row.external,
            delivery: row.delivery,
            expires_at: row.expires_at,
        })
    }
}

#[async_trait]
impl<M: MembershipActivator> InvitationAcceptance for PgInvitationAcceptance<M> {
    async fn accept(
        &self,
        token_hash: &str,
        user_id: Uuid,
    ) -> Result<AcceptedInvitation, DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        let invitation = Self::lock(&mut tx, token_hash).await?;
        if let Err(expired) = invitation.ensure_fresh(Utc::now()) {
            sqlx::query("UPDATE org_invitations SET status = 'expired' WHERE id = $1")
                .bind(invitation.id)
                .execute(&mut *tx)
                .await
                .map_err(DomainError::internal)?;
            tx.commit().await.map_err(DomainError::internal)?;
            return Err(expired);
        }
        let email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(missing_account)?;
        invitation.ensure_addressed_to(&email)?;
        let access_expires_at = if invitation.external {
            let rules = PgEntryRules::new(self.db.clone());
            let rules = rules.load(invitation.org_id).await;
            let hours = rules
                .map_err(DomainError::internal)?
                .external_guest_ttl_hours;
            Some(Utc::now() + Duration::hours(i64::from(hours)))
        } else {
            None
        };
        let member = Activation {
            org_id: invitation.org_id,
            user_id,
            role_id: invitation.role_id,
            department_id: invitation.department_id,
            origin: invitation.origin(),
            access_expires_at,
        };
        self.members.activate(&mut tx, &member).await?;
        sqlx::query(
            "UPDATE org_invitations SET status = 'accepted', accepted_by = $2, accepted_at = now()
              WHERE id = $1 AND status = 'pending'",
        )
        .bind(invitation.id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        tx.commit().await.map_err(|e| self.members.refusal(e))?;
        Ok(AcceptedInvitation {
            id: invitation.id,
            org_id: invitation.org_id,
            role_id: invitation.role_id,
            department_id: invitation.department_id,
            access_expires_at,
        })
    }
}

/// Uma sessão de uma conta que já não existe é um 404, como sempre foi.
fn missing_account(e: sqlx::Error) -> DomainError {
    match e {
        sqlx::Error::RowNotFound => DomainError::new(
            delonix_meet_core::ErrorKind::NotFound,
            "not_found",
            "not found",
        ),
        other => DomainError::internal(other),
    }
}
