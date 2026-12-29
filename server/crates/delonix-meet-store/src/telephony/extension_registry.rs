//! Adaptador Postgres dos ramais de uma organização.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    extension_pin::{DEFAULT_RANGE_END, DEFAULT_RANGE_START},
    extension_registry::{
        ExtensionRecord, ExtensionRepository, Inserted, NewExtension, NumberRange,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

/// `LEFT JOIN`: um ramal da empresa não tem pessoa. O estado do PIN calcula-se
/// aqui para nenhuma leitura ter de tocar em `pin_hash`.
const SELECT: &str = "SELECT e.id, e.org_id, e.member_id, u.username AS member_username,
            u.email AS member_email, e.extension, e.sip_username, e.label, e.active, e.created_at,
            CASE WHEN e.pin_hash IS NULL THEN 'unset'
                 WHEN e.pin_locked_until > now() THEN 'locked'
                 ELSE 'set' END AS pin_state
     FROM voice_extensions e LEFT JOIN users u ON u.id = e.member_id";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    org_id: Uuid,
    member_id: Option<Uuid>,
    member_username: Option<String>,
    member_email: Option<String>,
    extension: String,
    sip_username: String,
    label: String,
    active: bool,
    created_at: DateTime<Utc>,
    pin_state: String,
}

impl From<Row> for ExtensionRecord {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            member_id: r.member_id,
            member_username: r.member_username,
            member_email: r.member_email,
            extension: r.extension,
            sip_username: r.sip_username,
            label: r.label,
            active: r.active,
            created_at: r.created_at,
            pin_state: r.pin_state,
        }
    }
}

pub struct PgExtensions {
    pub db: PgPool,
}

#[async_trait]
impl ExtensionRepository for PgExtensions {
    async fn list(&self, org: Uuid) -> Result<Vec<ExtensionRecord>, DomainError> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "{SELECT} WHERE e.org_id = $1 ORDER BY e.extension"
        ))
        .bind(org)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn get(&self, org: Uuid, id: Uuid) -> Result<Option<ExtensionRecord>, DomainError> {
        let row: Option<Row> =
            sqlx::query_as(&format!("{SELECT} WHERE e.id = $1 AND e.org_id = $2"))
                .bind(id)
                .bind(org)
                .fetch_optional(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn insert(&self, new: &NewExtension) -> Result<Inserted, DomainError> {
        let inserted = sqlx::query(
            "INSERT INTO voice_extensions
                 (id, org_id, member_id, extension, sip_username, sip_password_hash, sip_ha1, label)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(new.id)
        .bind(new.org_id)
        .bind(new.member_id)
        .bind(&new.extension)
        .bind(&new.sip_username)
        .bind(&new.password_hash)
        .bind(&new.ha1_sealed)
        .bind(&new.label)
        .execute(&self.db)
        .await;
        match inserted {
            Ok(_) => Ok(Inserted::Created),
            Err(sqlx::Error::Database(d)) if d.is_unique_violation() => match d.constraint() {
                Some("voice_extensions_sip_username_uidx") => Ok(Inserted::AccountTaken),
                Some("voice_extensions_org_ext_uidx") => Ok(Inserted::NumberTaken),
                Some("voice_extensions_org_member_uidx") => Ok(Inserted::MemberHasOne),
                _ => Err(DomainError::conflict("conflict", "ramal em conflito")),
            },
            Err(e) => Err(DomainError::internal(e)),
        }
    }

    async fn update(
        &self,
        org: Uuid,
        id: Uuid,
        label: Option<&str>,
        active: Option<bool>,
    ) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE voice_extensions
                SET label = COALESCE($3, label), active = COALESCE($4, active)
              WHERE id = $1 AND org_id = $2",
        )
        .bind(id)
        .bind(org)
        .bind(label)
        .bind(active)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    async fn replace_password(
        &self,
        org: Uuid,
        id: Uuid,
        password_hash: &str,
        ha1_sealed: &str,
    ) -> Result<(), DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        sqlx::query(
            "UPDATE voice_extensions SET sip_password_hash = $3, sip_ha1 = $4
              WHERE id = $1 AND org_id = $2",
        )
        .bind(id)
        .bind(org)
        .bind(password_hash)
        .bind(ha1_sealed)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        sqlx::query(
            "DELETE FROM voice_extension_provisioning_tickets
              WHERE extension_id = $1 AND org_id = $2",
        )
        .bind(id)
        .bind(org)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)
    }

    async fn delete(&self, org: Uuid, id: Uuid) -> Result<(), DomainError> {
        sqlx::query("DELETE FROM voice_extensions WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(org)
            .execute(&self.db)
            .await
            .map(|_| ())
            .map_err(DomainError::internal)
    }

    async fn numbers(&self, org: Uuid) -> Result<Vec<(String, Option<Uuid>)>, DomainError> {
        sqlx::query_as("SELECT extension, member_id FROM voice_extensions WHERE org_id = $1")
            .bind(org)
            .fetch_all(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn range(&self, org: Uuid) -> Result<Option<NumberRange>, DomainError> {
        let row: Option<(i32, i32, bool)> = sqlx::query_as(
            "SELECT range_start, range_end, auto_assign_on_join
               FROM voice_extension_ranges WHERE org_id = $1",
        )
        .bind(org)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(start, end, auto_assign_on_join)| NumberRange {
            start: u32::try_from(start).unwrap_or(DEFAULT_RANGE_START),
            end: u32::try_from(end).unwrap_or(DEFAULT_RANGE_END),
            auto_assign_on_join,
        }))
    }

    async fn save_range(
        &self,
        org: Uuid,
        start: u32,
        end: u32,
        auto_assign: Option<bool>,
    ) -> Result<bool, DomainError> {
        let column = |n: u32| i32::try_from(n).map_err(DomainError::internal);
        sqlx::query_scalar(
            "INSERT INTO voice_extension_ranges (org_id, range_start, range_end, auto_assign_on_join)
             VALUES ($1, $2, $3, COALESCE($4, FALSE))
             ON CONFLICT (org_id) DO UPDATE
                SET range_start = EXCLUDED.range_start, range_end = EXCLUDED.range_end,
                    auto_assign_on_join = COALESCE($4, voice_extension_ranges.auto_assign_on_join),
                    updated_at = now()
             RETURNING auto_assign_on_join",
        )
        .bind(org)
        .bind(column(start)?)
        .bind(column(end)?)
        .bind(auto_assign)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}
