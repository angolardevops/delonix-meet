//! Adaptador Postgres dos troncos, do plano de marcação e dos preços.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    cost::PricePoint,
    dial_plan::{DialRule, DialRuleInput},
    money::{Currency, Money},
    routing::{GatewayDirectory, GatewayRecord, RoutingRepository, SavedPlan, Trunk},
    trunk::MAX_TRUNKS_PER_ORG,
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone)]
pub struct PgRouting {
    pub db: PgPool,
}

#[derive(sqlx::FromRow)]
struct TrunkRow {
    id: Uuid,
    name: String,
    short_code: String,
    max_channels: i32,
    enabled: bool,
}

#[derive(sqlx::FromRow)]
struct RuleRow {
    pattern: String,
    description: String,
    action: String,
    trunk_id: Option<Uuid>,
    fallback_trunk_id: Option<Uuid>,
    record: bool,
    emergency: bool,
}

impl PgRouting {
    async fn replace(&self, org: Uuid, by: Uuid, rules: &[DialRule]) -> Result<(), sqlx::Error> {
        let mut tx = self.db.begin().await?;
        sqlx::query(
            "INSERT INTO telephony_dial_plans (org_id, version, updated_by, updated_at)
             VALUES ($1, 1, $2, now())
             ON CONFLICT (org_id) DO UPDATE
                SET version = telephony_dial_plans.version + 1, updated_by = $2, updated_at = now()",
        )
        .bind(org)
        .bind(by)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM telephony_dial_rules WHERE org_id = $1")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        for (position, r) in (0_i32..).zip(rules) {
            sqlx::query(
                "INSERT INTO telephony_dial_rules
                    (org_id, position, pattern, description, action, trunk_id, fallback_trunk_id, record, emergency)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
            )
            .bind(org)
            .bind(position)
            .bind(r.pattern.as_str())
            .bind(&r.description)
            .bind(r.action.as_str())
            .bind(r.trunk_id)
            .bind(r.fallback_trunk_id)
            .bind(r.record)
            .bind(r.emergency)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }
}

#[async_trait]
impl RoutingRepository for PgRouting {
    async fn trunks(&self, org: Uuid) -> Result<Vec<Trunk>, DomainError> {
        let rows: Vec<TrunkRow> = sqlx::query_as(
            "SELECT id, name, short_code, max_channels, enabled
               FROM telephony_trunks WHERE org_id = $1 ORDER BY position, id",
        )
        .bind(org)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let trunks = rows.into_iter().map(|t| Trunk {
            id: t.id,
            name: t.name,
            short_code: t.short_code,
            max_channels: t.max_channels,
            enabled: t.enabled,
        });
        Ok(trunks.collect())
    }

    async fn plan(&self, org: Uuid) -> Result<SavedPlan, DomainError> {
        let saved: Option<(i64, DateTime<Utc>)> = sqlx::query_as(
            "SELECT version, updated_at FROM telephony_dial_plans WHERE org_id = $1",
        )
        .bind(org)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let rows: Vec<RuleRow> = sqlx::query_as(
            "SELECT pattern, description, action, trunk_id, fallback_trunk_id, record, emergency
               FROM telephony_dial_rules WHERE org_id = $1 ORDER BY position",
        )
        .bind(org)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let rules = rows.into_iter().map(|r| DialRuleInput {
            pattern: r.pattern,
            description: r.description,
            action: r.action,
            trunk_id: r.trunk_id,
            fallback_trunk_id: r.fallback_trunk_id,
            record: r.record,
            emergency: r.emergency,
        });
        Ok(SavedPlan {
            rules: rules.collect(),
            version: saved.map_or(0, |(version, _)| version),
            updated_at: saved.map(|(_, at)| at),
        })
    }

    async fn replace_plan(
        &self,
        org: Uuid,
        by: Uuid,
        rules: &[DialRule],
    ) -> Result<(), DomainError> {
        let replaced = self.replace(org, by, rules).await;
        replaced.map_err(DomainError::internal)
    }

    async fn trunk_prices(&self, trunk: Uuid) -> Result<Vec<PricePoint>, DomainError> {
        let rows: Vec<(Uuid, DateTime<Utc>, i64, String)> = sqlx::query_as(
            "SELECT id, valid_from, price_per_min_e4, currency
               FROM telephony_trunk_prices WHERE trunk_id = $1",
        )
        .bind(trunk)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let points = rows.into_iter().map(|(id, valid_from, amount, currency)| {
            Ok(PricePoint {
                id,
                valid_from,
                price_per_min: Money::new(amount, Currency::parse(&currency)?),
            })
        });
        points.collect()
    }
}

#[derive(sqlx::FromRow)]
struct GatewayRow {
    id: Uuid,
    org_id: Uuid,
    host: String,
    port: i32,
    transport: String,
    srtp: String,
    register: bool,
    username: String,
    password_sealed: String,
}

#[async_trait]
impl GatewayDirectory for PgRouting {
    async fn gateways(&self) -> Result<Vec<GatewayRecord>, DomainError> {
        // Os troncos de TODAS as organizações vão num só documento, e o
        // mod_xml_curl deita fora a resposta inteira acima do seu limite: o
        // tecto por organização vale também aqui, para as linhas que já lá
        // estavam antes de ele existir.
        let rows: Vec<GatewayRow> = sqlx::query_as(
            "SELECT id, org_id, host, port, transport, srtp, register, username, password_sealed
               FROM (SELECT t.*, row_number() OVER (PARTITION BY org_id ORDER BY position, id) AS n
                       FROM telephony_trunks t WHERE enabled) t
              WHERE n <= $1 ORDER BY org_id, position, id",
        )
        .bind(MAX_TRUNKS_PER_ORG)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let record = |r: GatewayRow| GatewayRecord {
            id: r.id,
            org_id: r.org_id,
            host: r.host,
            port: r.port,
            transport: r.transport,
            srtp: r.srtp,
            register: r.register,
            username: r.username,
            password_sealed: r.password_sealed,
        };
        Ok(rows.into_iter().map(record).collect())
    }
}
