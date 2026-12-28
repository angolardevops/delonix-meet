//! Adaptador Postgres da configuração do armazenamento: uma linha, `id = 1`.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::operations::storage::{Settings, StorageRepository};
use sqlx::PgPool;

#[derive(sqlx::FromRow)]
struct SettingsRow {
    storage_type: String,
    nfs_server: Option<String>,
    nfs_path: Option<String>,
    webdav_url: Option<String>,
    webdav_user: Option<String>,
    webdav_path: Option<String>,
    webdav_password: Option<String>,
}

pub struct PgStorage {
    db: PgPool,
}

impl PgStorage {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl StorageRepository for PgStorage {
    async fn load(&self) -> Result<Option<Settings>, DomainError> {
        let row: Option<SettingsRow> = sqlx::query_as(
            "SELECT storage_type, nfs_server, nfs_path, webdav_url, webdav_user, webdav_path,
                    webdav_password
               FROM platform_storage WHERE id = 1",
        )
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| Settings {
            kind: r.storage_type,
            nfs_server: r.nfs_server,
            nfs_path: r.nfs_path,
            webdav_url: r.webdav_url,
            webdav_user: r.webdav_user,
            webdav_path: r.webdav_path,
            webdav_password: r.webdav_password,
        }))
    }

    async fn save(&self, s: &Settings) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO platform_storage (id, storage_type, nfs_server, nfs_path, webdav_url,
                                           webdav_user, webdav_password, webdav_path, updated_at)
             VALUES (1, $1, $2, $3, $4, $5, $6, $7, now())
             ON CONFLICT (id) DO UPDATE
             SET storage_type = EXCLUDED.storage_type,
                 nfs_server   = EXCLUDED.nfs_server,
                 nfs_path     = EXCLUDED.nfs_path,
                 webdav_url   = EXCLUDED.webdav_url,
                 webdav_user  = EXCLUDED.webdav_user,
                 webdav_password = COALESCE(EXCLUDED.webdav_password,
                                            platform_storage.webdav_password),
                 webdav_path  = EXCLUDED.webdav_path,
                 updated_at   = now()",
        )
        .bind(&s.kind)
        .bind(&s.nfs_server)
        .bind(&s.nfs_path)
        .bind(&s.webdav_url)
        .bind(&s.webdav_user)
        .bind(&s.webdav_password)
        .bind(&s.webdav_path)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }
}
