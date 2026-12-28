//! O token da sincronização e o nome das contas que ela escreve.

use async_trait::async_trait;
use delonix_meet_domain::organization::directory_sync::{
    DirectorySyncRepository, RepositoryError, SyncToken,
};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgDirectorySync {
    db: PgPool,
}

impl PgDirectorySync {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

fn boom(e: sqlx::Error) -> RepositoryError {
    RepositoryError::new(e)
}

#[async_trait]
impl DirectorySyncRepository for PgDirectorySync {
    async fn organization_of(&self, token_hash: &str) -> Result<Option<Uuid>, RepositoryError> {
        let org_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM organizations WHERE scim_token_hash = $1 AND scim_enabled",
        )
        .bind(token_hash)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        if let Some(org_id) = org_id {
            // «O SCIM parou» é a queixa, e esta coluna é a resposta. Falhar a
            // escrevê-la não recusa o pedido.
            let _ = sqlx::query("UPDATE organizations SET scim_last_seen_at = now() WHERE id = $1")
                .bind(org_id)
                .execute(&self.db)
                .await;
        }
        Ok(org_id)
    }

    async fn store_token(&self, org_id: Uuid, token: &SyncToken) -> Result<(), RepositoryError> {
        sqlx::query(
            "UPDATE organizations
                SET scim_token_hash = $1, scim_token_prefix = $2, scim_enabled = TRUE
              WHERE id = $3",
        )
        .bind(&token.hash)
        .bind(&token.prefix)
        .bind(org_id)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(())
    }

    async fn rename(&self, user_id: Uuid, name: &str) -> Result<(), RepositoryError> {
        sqlx::query("UPDATE users SET username = $1 WHERE id = $2")
            .bind(name)
            .bind(user_id)
            .execute(&self.db)
            .await
            .map_err(boom)?;
        Ok(())
    }
}
