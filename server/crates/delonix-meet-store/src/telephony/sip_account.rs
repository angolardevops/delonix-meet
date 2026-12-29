//! Adaptador Postgres da conta SIP de uma organização.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::sip_account::{
    AccountUpdate, CallQuality, SipAccount, SipAccountRepository,
};
use sqlx::PgPool;
use uuid::Uuid;

const COLUMNS: &str =
    "org_id, domain, sbc_host, transport, srtp, codecs, username, password_sealed, updated_at";

#[derive(sqlx::FromRow)]
struct Row {
    org_id: Uuid,
    domain: String,
    sbc_host: String,
    transport: String,
    srtp: String,
    codecs: Vec<String>,
    username: String,
    password_sealed: String,
    updated_at: DateTime<Utc>,
}

impl From<Row> for SipAccount {
    fn from(r: Row) -> Self {
        Self {
            org_id: r.org_id,
            domain: r.domain,
            sbc_host: r.sbc_host,
            transport: r.transport,
            srtp: r.srtp,
            codecs: r.codecs,
            username: r.username,
            password_sealed: r.password_sealed,
            updated_at: r.updated_at,
        }
    }
}

pub struct PgSipAccounts {
    pub db: PgPool,
}

#[async_trait]
impl SipAccountRepository for PgSipAccounts {
    async fn get(&self, org: Uuid) -> Result<Option<SipAccount>, DomainError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM telephony_sip_settings WHERE org_id = $1"
        ))
        .bind(org)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn save(&self, update: &AccountUpdate) -> Result<(), DomainError> {
        let saved = sqlx::query(
            "INSERT INTO telephony_sip_settings
                (org_id, domain, sbc_host, transport, srtp, codecs, username, password_sealed, updated_by, updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,COALESCE($8, ''),$9, now())
             ON CONFLICT (org_id) DO UPDATE SET
                domain = $2, sbc_host = $3, transport = $4, srtp = $5, codecs = $6, username = $7,
                password_sealed = COALESCE($8, telephony_sip_settings.password_sealed),
                updated_by = $9, updated_at = now()",
        )
        .bind(update.org_id)
        .bind(&update.domain)
        .bind(&update.sbc_host)
        .bind(&update.transport)
        .bind(&update.srtp)
        .bind(&update.codecs)
        .bind(&update.username)
        .bind(&update.password_sealed)
        .bind(update.updated_by)
        .execute(&self.db)
        .await;
        match saved {
            Ok(_) => Ok(()),
            Err(sqlx::Error::Database(d)) if d.is_unique_violation() => Err(DomainError::conflict(
                "telephony.sip_domain_taken",
                "esse domínio SIP já está atribuído a outra organização",
            )),
            Err(e) => Err(DomainError::internal(e)),
        }
    }

    async fn by_domain(&self, domain: &str) -> Result<Option<SipAccount>, DomainError> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM telephony_sip_settings WHERE lower(domain) = lower($1)"
        ))
        .bind(domain)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn quality(&self, org: Uuid) -> Result<CallQuality, DomainError> {
        let (jitter_ms, loss_pct, mos, calls): (Option<f64>, Option<f64>, Option<f64>, i64) =
            sqlx::query_as(
                "SELECT AVG(jitter_ms), AVG(loss_pct), AVG(mos),
                        COUNT(*) FILTER (WHERE jitter_ms IS NOT NULL OR loss_pct IS NOT NULL OR mos IS NOT NULL)
                   FROM telephony_call_records
                  WHERE org_id = $1 AND started_at >= now() - interval '24 hours'",
            )
            .bind(org)
            .fetch_one(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(CallQuality {
            jitter_ms,
            loss_pct,
            mos,
            calls,
        })
    }
}
