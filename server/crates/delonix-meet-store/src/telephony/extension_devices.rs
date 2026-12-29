//! Adaptador Postgres dos aparelhos de um ramal e dos pedidos de *wake*.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    extension_device::{MAX_DEVICES_PER_EXTENSION, WAKE_RETENTION_HOURS},
    extension_devices::{
        CalledExtension, Device, DeviceRegistration, DeviceRepository, Registered, SealedPush,
        WakeRepository, WakeTarget,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    platform: String,
    provider: String,
    app_version: String,
    created_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
}

impl From<Row> for Device {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            platform: r.platform,
            provider: r.provider,
            app_version: r.app_version,
            created_at: r.created_at,
            last_seen_at: r.last_seen_at,
        }
    }
}

pub struct PgExtensionDevices {
    pub db: PgPool,
}

#[async_trait]
impl DeviceRepository for PgExtensionDevices {
    async fn is_known(&self, device: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM voice_devices WHERE id = $1)")
            .bind(device)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn register(&self, d: &DeviceRegistration) -> Result<Registered, DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        let existing: Option<(Uuid, Uuid, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT extension_id, user_id, revoked_at FROM voice_devices WHERE id = $1 FOR UPDATE",
        )
        .bind(d.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        let created = match existing {
            Some((extension, user, _)) if extension != d.extension_id || user != d.user_id => {
                return Ok(Registered::NotYours)
            }
            Some((_, _, Some(_))) => return Ok(Registered::Revoked),
            Some(_) => false,
            None => {
                let active: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM voice_devices
                      WHERE extension_id = $1 AND revoked_at IS NULL",
                )
                .bind(d.extension_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(DomainError::internal)?;
                if active >= MAX_DEVICES_PER_EXTENSION {
                    return Ok(Registered::TooMany);
                }
                true
            }
        };
        sqlx::query(
            "UPDATE voice_devices SET revoked_at = now()
              WHERE extension_id = $1 AND provider = $2 AND push_token_hash = $3
                AND id <> $4 AND revoked_at IS NULL",
        )
        .bind(d.extension_id)
        .bind(d.provider.as_str())
        .bind(&d.token_hash)
        .bind(d.id)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        let row: Row = if created {
            sqlx::query_as(
                "INSERT INTO voice_devices
                     (id, org_id, extension_id, user_id, session_id, platform, provider,
                      push_token, push_token_hash, app_version)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                 RETURNING id, platform, provider, app_version, created_at, last_seen_at",
            )
            .bind(d.id)
            .bind(d.org_id)
            .bind(d.extension_id)
            .bind(d.user_id)
            .bind(d.session_id)
            .bind(d.platform.as_str())
            .bind(d.provider.as_str())
            .bind(&d.token_sealed)
            .bind(&d.token_hash)
            .bind(&d.app_version)
            .fetch_one(&mut *tx)
            .await
        } else {
            sqlx::query_as(
                "UPDATE voice_devices
                    SET platform = $2, provider = $3,
                        push_token = CASE WHEN $3 = 'delonix' AND provider = 'delonix' AND $8
                                          THEN push_token ELSE $4 END,
                        push_token_hash = CASE WHEN $3 = 'delonix' AND provider = 'delonix' AND $8
                                               THEN push_token_hash ELSE $5 END,
                        app_version = $6, session_id = $7, last_seen_at = now()
                  WHERE id = $1
                  RETURNING id, platform, provider, app_version, created_at, last_seen_at",
            )
            .bind(d.id)
            .bind(d.platform.as_str())
            .bind(d.provider.as_str())
            .bind(&d.token_sealed)
            .bind(&d.token_hash)
            .bind(&d.app_version)
            .bind(d.session_id)
            .bind(d.keeps_minted_token)
            .fetch_one(&mut *tx)
            .await
        }
        .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)?;
        Ok(if created {
            Registered::Created(row.into())
        } else {
            Registered::Renewed(row.into())
        })
    }

    async fn active(&self, org: Uuid, extension: Uuid) -> Result<Vec<Device>, DomainError> {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, platform, provider, app_version, created_at, last_seen_at
               FROM voice_devices
              WHERE org_id = $1 AND extension_id = $2 AND revoked_at IS NULL
              ORDER BY created_at, id",
        )
        .bind(org)
        .bind(extension)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn revoke(
        &self,
        org: Uuid,
        extension: Uuid,
        device: Uuid,
    ) -> Result<Option<SealedPush>, DomainError> {
        let row: Option<(String, String)> = sqlx::query_as(
            "UPDATE voice_devices SET revoked_at = now()
              WHERE id = $1 AND org_id = $2 AND extension_id = $3 AND revoked_at IS NULL
              RETURNING provider, push_token",
        )
        .bind(device)
        .bind(org)
        .bind(extension)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(provider, token_sealed)| SealedPush {
            device_id: device,
            provider,
            token_sealed,
        }))
    }

    async fn to_revoke_upstream(&self) -> Result<Vec<SealedPush>, DomainError> {
        let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT d.id, d.provider, d.push_token
               FROM voice_devices d
               LEFT JOIN user_sessions s ON s.id = d.session_id
              WHERE d.provider = 'delonix' AND d.push_revoked_at IS NULL
                AND (d.revoked_at IS NOT NULL OR s.revoked_at IS NOT NULL)
              ORDER BY d.created_at
              LIMIT 50",
        )
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let sealed = |(device_id, provider, token_sealed)| SealedPush {
            device_id,
            provider,
            token_sealed,
        };
        Ok(rows.into_iter().map(sealed).collect())
    }

    async fn revoked_upstream(&self, device: Uuid) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE voice_devices
                SET push_revoked_at = now(), revoked_at = COALESCE(revoked_at, now())
              WHERE id = $1",
        )
        .bind(device)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }
}

#[async_trait]
impl WakeRepository for PgExtensionDevices {
    async fn by_account(
        &self,
        org: Uuid,
        sip_username: &str,
    ) -> Result<Option<CalledExtension>, DomainError> {
        let row: Option<(Uuid, String, bool)> = sqlx::query_as(
            "SELECT id, extension, active FROM voice_extensions
              WHERE org_id = $1 AND sip_username = $2",
        )
        .bind(org)
        .bind(sip_username)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(id, number, active)| CalledExtension { id, number, active }))
    }

    async fn recent_calls(&self, extension: Uuid, call: &str) -> Result<i64, DomainError> {
        // De caminho, sai o que já não serve à idempotência nem ao limite.
        sqlx::query(
            "DELETE FROM voice_push_wakes
              WHERE created_at < now() - make_interval(hours => $1::int)",
        )
        .bind(WAKE_RETENTION_HOURS as i32)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        sqlx::query_scalar(
            "SELECT count(DISTINCT call_uuid) FROM voice_push_wakes
              WHERE extension_id = $1 AND created_at > now() - interval '1 minute'
                AND call_uuid <> $2",
        )
        .bind(extension)
        .bind(call)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn targets(&self, org: Uuid, extension: Uuid) -> Result<Vec<WakeTarget>, DomainError> {
        let rows: Vec<(Uuid, String, String, String)> = sqlx::query_as(
            "SELECT d.id, d.platform, d.provider, d.push_token
               FROM voice_devices d
               JOIN user_sessions s ON s.id = d.session_id AND s.revoked_at IS NULL
              WHERE d.extension_id = $1 AND d.org_id = $2 AND d.revoked_at IS NULL
              ORDER BY d.created_at, d.id",
        )
        .bind(extension)
        .bind(org)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let target = |(device_id, platform, provider, token_sealed)| WakeTarget {
            platform,
            push: SealedPush {
                device_id,
                provider,
                token_sealed,
            },
        };
        Ok(rows.into_iter().map(target).collect())
    }

    async fn claim(&self, call: &str, device: Uuid, extension: Uuid) -> Result<bool, DomainError> {
        let done = sqlx::query(
            "INSERT INTO voice_push_wakes (call_uuid, device_id, extension_id)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(call)
        .bind(device)
        .bind(extension)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(done.rows_affected() > 0)
    }
}
