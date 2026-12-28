//! Adaptador Postgres da prova do endereço de email (`email_verifications`).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_domain::identity::email_proof as rules;
use sqlx::PgPool;
use uuid::Uuid;

type AccountRow = (String, String, Option<DateTime<Utc>>, Option<DateTime<Utc>>);

fn boom(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

pub struct PgEmailProof {
    db: PgPool,
}

impl PgEmailProof {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl rules::EmailProofRepository for PgEmailProof {
    async fn account(
        &self,
        user_id: Uuid,
    ) -> Result<Option<rules::Account>, rules::RepositoryError> {
        let row: Option<AccountRow> = sqlx::query_as(
            "SELECT u.email, COALESCE(u.locale, 'pt'), u.email_verified_at,
                    (SELECT v.expires_at FROM email_verifications v
                      WHERE v.user_id = u.id AND v.status = 'pending' AND v.expires_at > now())
               FROM users u WHERE u.id = $1",
        )
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(
            |(email, locale, verified_at, pending_until)| rules::Account {
                email,
                locale,
                verified_at,
                pending_until,
            },
        ))
    }

    async fn issue(
        &self,
        link: &rules::NewLink,
        interval_secs: i64,
    ) -> Result<rules::IssueOutcome, rules::RepositoryError> {
        let mut tx = self.db.begin().await.map_err(boom)?;
        // A linha da pessoa fica bloqueada: dois pedidos simultâneos não passam
        // os dois.
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
            .bind(link.user_id)
            .execute(&mut *tx)
            .await
            .map_err(boom)?;
        let last: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT max(created_at) FROM email_verifications WHERE user_id = $1",
        )
        .bind(link.user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(boom)?;
        if let Some(last) = last {
            let elapsed_secs = (Utc::now() - last).num_seconds();
            if elapsed_secs < interval_secs {
                return Ok(rules::IssueOutcome::TooSoon { elapsed_secs });
            }
        }
        sqlx::query(
            "UPDATE email_verifications SET status = 'revoked'
              WHERE user_id = $1 AND status = 'pending'",
        )
        .bind(link.user_id)
        .execute(&mut *tx)
        .await
        .map_err(boom)?;
        sqlx::query(
            "INSERT INTO email_verifications (user_id, email, token_hash, token_prefix, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(link.user_id)
        .bind(&link.email)
        .bind(&link.token_hash)
        .bind(&link.token_prefix)
        .bind(link.expires_at)
        .execute(&mut *tx)
        .await
        .map_err(boom)?;
        tx.commit().await.map_err(boom)?;
        Ok(rules::IssueOutcome::Issued)
    }

    async fn accept(
        &self,
        token_hash: &str,
    ) -> Result<rules::AcceptOutcome, rules::RepositoryError> {
        let mut tx = self.db.begin().await.map_err(boom)?;
        // A busca É a comparação: a linha encontra-se PELO hash (256 bits).
        let row: Option<(Uuid, Uuid, String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT id, user_id, email, expires_at FROM email_verifications
              WHERE token_hash = $1 AND status = 'pending' FOR UPDATE",
        )
        .bind(token_hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(boom)?;
        let Some((id, user_id, email, expires_at)) = row else {
            return Ok(rules::AcceptOutcome::Unknown);
        };
        if expires_at <= Utc::now() {
            sqlx::query("UPDATE email_verifications SET status = 'expired' WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(boom)?;
            tx.commit().await.map_err(boom)?;
            return Ok(rules::AcceptOutcome::Expired);
        }
        // O token prova o endereço de QUANDO foi pedido. Se a conta tiver outro
        // email agora, provar o novo com ele seria provar o que ninguém recebeu.
        let verified_at: Option<DateTime<Utc>> = sqlx::query_scalar(
            "UPDATE users SET email_verified_at = now()
              WHERE id = $1 AND email = $2 RETURNING email_verified_at",
        )
        .bind(user_id)
        .bind(&email)
        .fetch_optional(&mut *tx)
        .await
        .map_err(boom)?;
        let Some(verified_at) = verified_at else {
            sqlx::query("UPDATE email_verifications SET status = 'revoked' WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(boom)?;
            tx.commit().await.map_err(boom)?;
            return Ok(rules::AcceptOutcome::EmailChanged);
        };
        sqlx::query(
            "UPDATE email_verifications SET status = 'used', used_at = now() WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(boom)?;
        tx.commit().await.map_err(boom)?;
        Ok(rules::AcceptOutcome::Verified {
            user_id,
            email,
            verified_at,
        })
    }
}
