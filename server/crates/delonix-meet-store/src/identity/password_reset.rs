//! Adaptador Postgres da reposição da palavra-passe (`password_resets`).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::identity::password_reset::{
    self as rules, NewReset, PasswordResetRepository, Redeemed,
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// A palavra-passe desta conta é a de um Odoo? Lê-se pela transacção ABERTA:
/// uma segunda ligação à pool esgotava-a.
#[async_trait]
pub trait ExternalPassword: Send + Sync {
    async fn is_external(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        user_id: Uuid,
    ) -> Result<bool, DomainError>;
}

pub struct PgPasswordResets<E> {
    db: PgPool,
    accounts: E,
}

impl<E> PgPasswordResets<E> {
    #[must_use]
    pub fn new(db: PgPool, accounts: E) -> Self {
        Self { db, accounts }
    }
}

type PendingRow = (Uuid, Uuid, Option<Uuid>, DateTime<Utc>);

#[async_trait]
impl<E: ExternalPassword> PasswordResetRepository for PgPasswordResets<E> {
    async fn issue(&self, reset: &NewReset) -> Result<Uuid, DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        // Uma pendente por pessoa (índice parcial único): emitir outra REVOGA a
        // anterior.
        sqlx::query(
            "UPDATE password_resets SET status = 'revoked' WHERE user_id = $1 AND status = 'pending'",
        )
        .bind(reset.user_id)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        let id = sqlx::query_scalar(
            "INSERT INTO password_resets (user_id, org_id, token_hash, token_prefix, expires_at, issued_by)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
        )
        .bind(reset.user_id)
        .bind(reset.org_id)
        .bind(&reset.token_hash)
        .bind(&reset.token_prefix)
        .bind(reset.expires_at)
        .bind(reset.issued_by)
        .fetch_one(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)?;
        Ok(id)
    }

    async fn redeem(&self, token_hash: &str, password: &str) -> Result<Redeemed, DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        // A busca É a comparação: a linha é encontrada PELO hash, que tem 256
        // bits imprevisíveis. Compará-lo outra vez era fingir um controlo.
        let row: Option<PendingRow> = sqlx::query_as(
            "SELECT id, user_id, org_id, expires_at FROM password_resets
              WHERE token_hash = $1 AND status = 'pending' FOR UPDATE",
        )
        .bind(token_hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        let (id, user_id, org_id, expires_at) = row.ok_or_else(rules::not_found)?;
        if let Err(expired) = rules::ensure_fresh(expires_at, Utc::now()) {
            sqlx::query("UPDATE password_resets SET status = 'expired' WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(DomainError::internal)?;
            tx.commit().await.map_err(DomainError::internal)?;
            return Err(expired);
        }
        // Reconfere AGORA: a conta pode ter passado a ser gerida pelo Odoo
        // depois de a reposição ter sido emitida.
        rules::ensure_local(self.accounts.is_external(&mut tx, user_id).await?)?;
        let password_hash = crypto::hash_password(password).map_err(DomainError::internal)?;
        sqlx::query(
            "UPDATE users SET password_hash = $1, password_changed_at = now() WHERE id = $2",
        )
        .bind(&password_hash)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        sqlx::query("UPDATE password_resets SET status = 'used', used_at = now() WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)?;
        Ok(Redeemed { user_id, org_id })
    }
}
