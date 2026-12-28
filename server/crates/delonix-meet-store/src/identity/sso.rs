//! Adaptador Postgres da entrada por SSO.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::sign_in::Account;
use delonix_meet_domain::identity::sso as rules;
use sqlx::PgPool;
use uuid::Uuid;

use super::registration::MembershipWriter;

const ACCOUNT_COLUMNS: &str = "id, email, username, created_at, COALESCE(locale, 'pt') AS locale";

#[derive(sqlx::FromRow)]
struct AccountRow {
    id: Uuid,
    email: String,
    username: String,
    created_at: DateTime<Utc>,
    locale: String,
}

impl From<AccountRow> for Account {
    fn from(row: AccountRow) -> Self {
        Self {
            id: row.id,
            email: row.email,
            username: row.username,
            created_at: row.created_at,
            locale: row.locale,
        }
    }
}

/// `(org_id, issuer_url, client_id, client_secret)`.
type ProviderRow = (Uuid, String, String, String);

fn provider(row: ProviderRow) -> rules::IdentityProviderConfig {
    let (org_id, issuer_url, client_id, client_secret) = row;
    rules::IdentityProviderConfig {
        org_id,
        issuer_url,
        client_id,
        client_secret,
    }
}

fn boom(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

pub struct PgSso<M> {
    db: PgPool,
    members: M,
}

impl<M: MembershipWriter> PgSso<M> {
    #[must_use]
    pub fn new(db: PgPool, members: M) -> Self {
        Self { db, members }
    }
}

#[async_trait]
impl<M: MembershipWriter> rules::SsoRepository for PgSso<M> {
    async fn enforcement(&self, domain: &str) -> Result<Option<bool>, rules::RepositoryError> {
        sqlx::query_scalar(
            "SELECT s.enforce_sso FROM org_sso_configs s
             JOIN organizations o ON o.id = s.org_id
             WHERE o.email_domain = $1",
        )
        .bind(domain)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)
    }

    async fn provider_by_domain(
        &self,
        domain: &str,
    ) -> Result<Option<rules::IdentityProviderConfig>, rules::RepositoryError> {
        let row: Option<ProviderRow> = sqlx::query_as(
            "SELECT s.org_id, s.issuer_url, s.client_id, s.client_secret
             FROM org_sso_configs s
             JOIN organizations o ON o.id = s.org_id
             WHERE o.email_domain = $1",
        )
        .bind(domain)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(provider))
    }

    async fn provider_of(
        &self,
        org_id: Uuid,
    ) -> Result<Option<rules::IdentityProviderConfig>, rules::RepositoryError> {
        let row: Option<ProviderRow> = sqlx::query_as(
            "SELECT s.org_id, s.issuer_url, s.client_id, s.client_secret
             FROM org_sso_configs s WHERE s.org_id = $1",
        )
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(provider))
    }

    // Em Postgres e não na memória do processo: o `authorize` pode cair numa
    // réplica e o `callback` noutra (A2). Um `state` repetido dá erro em vez de
    // escrever por cima do login de outra pessoa.
    async fn save_pending(
        &self,
        state: &str,
        pending: &rules::PendingSignIn,
    ) -> Result<(), rules::RepositoryError> {
        sqlx::query(
            "INSERT INTO sso_pending_states (state, org_id, verifier, nonce, next)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(state)
        .bind(pending.org_id)
        .bind(&pending.verifier)
        .bind(&pending.nonce)
        .bind(&pending.next)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(())
    }

    async fn take_pending(
        &self,
        state: &str,
    ) -> Result<Option<rules::PendingSignIn>, rules::RepositoryError> {
        let row: Option<(Uuid, String, String, Option<String>)> = sqlx::query_as(
            "DELETE FROM sso_pending_states
              WHERE state = $1 AND created_at > now() - interval '10 minutes'
              RETURNING org_id, verifier, nonce, next",
        )
        .bind(state)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(
            row.map(|(org_id, verifier, nonce, next)| rules::PendingSignIn {
                verifier,
                org_id,
                nonce,
                next,
            }),
        )
    }

    async fn accounts_of_identity(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<Vec<Account>, rules::RepositoryError> {
        let rows: Vec<AccountRow> = sqlx::query_as(&format!(
            "SELECT {ACCOUNT_COLUMNS} FROM users
              WHERE sso_provider = $1 AND sso_subject = $2 LIMIT 2"
        ))
        .bind(issuer)
        .bind(subject)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn account_by_email(
        &self,
        email: &str,
    ) -> Result<Option<Account>, rules::RepositoryError> {
        let row: Option<AccountRow> = sqlx::query_as(&format!(
            "SELECT {ACCOUNT_COLUMNS} FROM users WHERE email = $1"
        ))
        .bind(email)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(Into::into))
    }

    async fn binding(
        &self,
        user_id: Uuid,
    ) -> Result<Option<rules::AccountBinding>, rules::RepositoryError> {
        let row: Option<(String, String, Option<Uuid>, Option<i32>)> = sqlx::query_as(
            "SELECT sso_provider, sso_subject, odoo_org_id, odoo_uid FROM users WHERE id = $1",
        )
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(
            |(provider, subject, odoo_org_id, odoo_uid)| rules::AccountBinding {
                provider,
                subject,
                odoo_org_id,
                odoo_uid,
            },
        ))
    }

    async fn org_domain(&self, org_id: Uuid) -> Result<Option<String>, rules::RepositoryError> {
        sqlx::query_scalar("SELECT email_domain FROM organizations WHERE id = $1")
            .bind(org_id)
            .fetch_optional(&self.db)
            .await
            .map_err(boom)
    }

    async fn odoo_url(&self, org_id: Uuid) -> Result<Option<String>, rules::RepositoryError> {
        let url: Option<Option<String>> =
            sqlx::query_scalar("SELECT odoo_url FROM organizations WHERE id = $1 AND odoo_enabled")
                .bind(org_id)
                .fetch_optional(&self.db)
                .await
                .map_err(boom)?;
        Ok(url.flatten())
    }

    async fn bind(
        &self,
        user_id: Uuid,
        identity: &rules::FederatedIdentity,
    ) -> Result<(), rules::RepositoryError> {
        sqlx::query(
            "UPDATE users SET sso_provider = $1, sso_subject = $2
             WHERE id = $3 AND sso_provider = ''",
        )
        .bind(&identity.issuer)
        .bind(&identity.subject)
        .bind(user_id)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(())
    }

    async fn provision(&self, new: &rules::FederatedAccount<'_>) -> Result<Account, DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        let row: AccountRow = sqlx::query_as(&format!(
            "INSERT INTO users (email, username, password_hash, sso_provider, sso_subject)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING {ACCOUNT_COLUMNS}"
        ))
        .bind(&new.identity.email)
        .bind(&new.identity.name)
        .bind(&new.password_hash)
        .bind(&new.identity.issuer)
        .bind(&new.identity.subject)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                DomainError::conflict("conflict", "email ou username já em uso")
            }
            _ => DomainError::internal(e),
        })?;
        // Sempre membro simples: os administradores promovem-se à mão.
        self.members
            .insert(&mut tx, new.org_id, row.id, "member", "")
            .await
            .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)?;
        Ok(row.into())
    }
}
