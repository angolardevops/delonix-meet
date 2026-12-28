//! O que a importação por CSV lê da organização.

use async_trait::async_trait;
use delonix_meet_domain::organization::import::{
    ImportCatalog, ImportRepository, NamedRole, OpenInvitation, RepositoryError,
};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgImport {
    db: PgPool,
}

impl PgImport {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

fn boom(e: sqlx::Error) -> RepositoryError {
    RepositoryError(e.to_string())
}

#[async_trait]
impl ImportRepository for PgImport {
    async fn catalog(&self, org_id: Uuid) -> Result<ImportCatalog, RepositoryError> {
        let roles: Vec<(Uuid, Option<String>, String)> =
            sqlx::query_as("SELECT id, system_key, name FROM org_roles WHERE org_id = $1")
                .bind(org_id)
                .fetch_all(&self.db)
                .await
                .map_err(boom)?;
        let departments = sqlx::query_as("SELECT id, name FROM departments WHERE org_id = $1")
            .bind(org_id)
            .fetch_all(&self.db)
            .await
            .map_err(boom)?;
        let named = |(id, system_key, name)| NamedRole {
            id,
            system_key,
            name,
        };
        Ok(ImportCatalog {
            roles: roles.into_iter().map(named).collect(),
            departments,
        })
    }

    async fn open_invitation(
        &self,
        org_id: Uuid,
        email: &str,
    ) -> Result<Option<OpenInvitation>, RepositoryError> {
        let row: Option<(Uuid, Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, role_id, department_id FROM org_invitations
              WHERE org_id = $1 AND lower(email) = $2 AND status = 'pending' AND expires_at > now()",
        )
        .bind(org_id)
        .bind(email)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(|(id, role_id, department_id)| OpenInvitation {
            id,
            role_id,
            department_id,
        }))
    }
}
