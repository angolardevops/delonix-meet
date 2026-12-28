//! Adaptador Postgres do registo de conta.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::identity::registration::{
    Decision, InstallationSnapshot, NewAccount, OrgKind, Registered, RegistrationPlan,
    RegistrationRepository,
};
use delonix_meet_domain::identity::sign_in::Account;
use delonix_meet_domain::organization::slug::slugify;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

fn boom(e: sqlx::Error) -> DomainError {
    DomainError::internal(e)
}

fn duplicate(message: &'static str) -> impl Fn(sqlx::Error) -> DomainError {
    move |e| match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            DomainError::conflict("conflict", message)
        }
        _ => boom(e),
    }
}

/// Junta a conta à organização, na mesma transação. A regra da pertença tem um
/// sítio só (`org.rs`, até à B4), e este adaptador não a repete.
#[async_trait]
pub trait MembershipWriter: Send + Sync {
    async fn insert(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        org_id: Uuid,
        user_id: Uuid,
        role: &str,
        title: &str,
    ) -> Result<(), sqlx::Error>;
}

pub struct PgRegistration<M> {
    db: PgPool,
    members: M,
}

impl<M: MembershipWriter> PgRegistration<M> {
    #[must_use]
    pub fn new(db: PgPool, members: M) -> Self {
        Self { db, members }
    }
}

async fn snapshot<'e, E>(db: E, email: &str) -> Result<InstallationSnapshot, DomainError>
where
    E: sqlx::PgExecutor<'e>,
{
    let domain = email.split('@').nth(1).unwrap_or("");
    // As contas técnicas (`…@delonix.internal`, ex.: a de provisionamento) não
    // fazem de uma instalação vazia uma instalação com utilizadores.
    let (has_users, domain_taken, single_org): (bool, bool, Option<Uuid>) = sqlx::query_as(
        "SELECT
            EXISTS (SELECT 1 FROM users WHERE email NOT LIKE '%@delonix.internal'),
            EXISTS (SELECT 1 FROM organizations WHERE email_domain = $1 AND email_domain <> ''),
            (SELECT id FROM organizations ORDER BY created_at, id LIMIT 1)",
    )
    .bind(domain)
    .fetch_one(db)
    .await
    .map_err(boom)?;
    Ok(InstallationSnapshot {
        has_users,
        domain_taken,
        single_org,
    })
}

async fn insert_account(db: &mut PgConnection, new: &NewAccount) -> Result<Account, DomainError> {
    let (id, email, username, created_at, locale): (Uuid, String, String, DateTime<Utc>, String) =
        sqlx::query_as(
            "INSERT INTO users (email, username, password_hash) VALUES ($1, $2, $3)
             RETURNING id, email, username, created_at, COALESCE(locale, 'pt')",
        )
        .bind(&new.email)
        .bind(&new.username)
        .bind(&new.password_hash)
        .fetch_one(db)
        .await
        .map_err(duplicate("email ou nome de utilizador já em uso"))?;
    Ok(Account {
        id,
        email,
        username,
        created_at,
        locale,
    })
}

async fn insert_organization(
    db: &mut PgConnection,
    created_by: Uuid,
    name: &str,
    email_domain: Option<&str>,
    kind: OrgKind,
) -> Result<Uuid, DomainError> {
    let base = slugify(name);
    // Slug único: sufixo do domínio (histórico) ou aleatório (sem domínio).
    let slug = match email_domain {
        Some(d) => format!("{base}-{}", d.replace('.', "-")),
        None => format!("{base}-{}", crypto::random_hex(3)),
    };
    sqlx::query_scalar(
        "INSERT INTO organizations (name, slug, created_by, email_domain, kind)
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(name)
    .bind(&slug)
    .bind(created_by)
    .bind(email_domain.unwrap_or(""))
    .bind(kind.as_str())
    .fetch_one(db)
    .await
    .map_err(duplicate("já existe uma organização para este domínio"))
}

#[async_trait]
impl<M: MembershipWriter> RegistrationRepository for PgRegistration<M> {
    async fn snapshot(&self, email: &str) -> Result<InstallationSnapshot, DomainError> {
        snapshot(&self.db, email).await
    }

    async fn register(
        &self,
        new: &NewAccount,
        decide: Decision<'_>,
    ) -> Result<(Registered, RegistrationPlan), DomainError> {
        let mut tx = self.db.begin().await.map_err(boom)?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('delonix.registration'))")
            .execute(&mut *tx)
            .await
            .map_err(boom)?;
        let plan = decide(&snapshot(&mut *tx, &new.email).await?)?;
        let account = insert_account(&mut tx, new).await?;
        let org_id = match &plan {
            RegistrationPlan::CreateOrganization {
                name,
                email_domain,
                kind,
            } => {
                let domain = email_domain.as_deref();
                let org_id = insert_organization(&mut tx, account.id, name, domain, *kind).await?;
                self.members
                    .insert(&mut tx, org_id, account.id, "admin", "Administrador")
                    .await
                    .map_err(boom)?;
                org_id
            }
            RegistrationPlan::JoinOrganization { org_id, as_admin } => {
                let role = if *as_admin { "admin" } else { "member" };
                self.members
                    .insert(&mut tx, *org_id, account.id, role, "")
                    .await
                    .map_err(boom)?;
                *org_id
            }
        };
        tx.commit().await.map_err(boom)?;
        Ok((Registered { account, org_id }, plan))
    }
}
