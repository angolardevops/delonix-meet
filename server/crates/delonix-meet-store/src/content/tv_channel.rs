//! Camada `infrastructure` dos canais de TV: o adaptador Postgres dos portos
//! que `delonix_meet_domain::content::tv_channel` declara.
//!
//! Só SQL e tradução. Nenhuma regra: se uma decisão aparecer aqui (que estado
//! devolver, que mensagem dar), está no sítio errado — pertence ao caso de uso.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_domain::content::tv_channel as rules;
use sqlx::PgPool;
use uuid::Uuid;

/// As colunas, por nome e pela ordem que a linha abaixo espera.
const COLUMNS: &str = "id, org_id, slug, name, description, timezone, visibility, status, \
                       recording_retention_days, version, created_by, created_at, updated_at";

/// A linha tal como a tabela a tem. Existe à parte da entidade porque o
/// `FromRow` é do sqlx e a entidade não pode conhecer o sqlx (ADR-0006 §1).
#[derive(sqlx::FromRow)]
struct TvChannelRow {
    id: Uuid,
    org_id: Uuid,
    slug: String,
    name: String,
    description: String,
    timezone: String,
    visibility: String,
    status: String,
    recording_retention_days: Option<i32>,
    version: i32,
    created_by: Uuid,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl From<TvChannelRow> for rules::TvChannel {
    fn from(r: TvChannelRow) -> Self {
        Self {
            id: r.id,
            org_id: r.org_id,
            slug: r.slug,
            name: r.name,
            description: r.description,
            // A coluna tem `CHECK (visibility IN (…))`, por isso só chega aqui
            // um valor que o domínio conhece; um valor novo na base sem o
            // domínio saber é uma avaria de migração, não um pedido mau.
            visibility: rules::Visibility::parse(&r.visibility)
                .unwrap_or(rules::Visibility::Private),
            status: r.status,
            timezone: r.timezone,
            recording_retention_days: r.recording_retention_days,
            version: r.version,
            created_by: r.created_by,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

fn erro(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

/// Os canais em Postgres.
pub struct PgTvChannels {
    db: PgPool,
}

impl PgTvChannels {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl rules::TvChannelRepository for PgTvChannels {
    async fn list(
        &self,
        org_id: Uuid,
        after: Option<rules::ChannelCursor>,
        limit: i64,
    ) -> Result<Vec<rules::TvChannel>, rules::RepositoryError> {
        let rows: Vec<TvChannelRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM tv_channels
              WHERE org_id = $1
                AND ($2::timestamptz IS NULL OR (created_at, id) > ($2, $3))
              ORDER BY created_at, id
              LIMIT $4"
        ))
        .bind(org_id)
        .bind(after.map(|c| c.at))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(erro)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn create(
        &self,
        new: &rules::NewTvChannel,
    ) -> Result<rules::TvChannel, rules::CreateError> {
        let inserted: Result<TvChannelRow, sqlx::Error> = sqlx::query_as(&format!(
            "INSERT INTO tv_channels
                (id, org_id, slug, name, description, timezone, visibility,
                 recording_retention_days, created_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING {COLUMNS}"
        ))
        .bind(new.id)
        .bind(new.org_id)
        .bind(&new.slug)
        .bind(&new.name)
        .bind(&new.description)
        .bind(&new.timezone)
        .bind(new.visibility.as_str())
        .bind(new.recording_retention_days)
        .bind(new.created_by)
        .fetch_one(&self.db)
        .await;
        match inserted {
            Ok(row) => Ok(row.into()),
            // A unicidade do endereço na organização é da base: em duas
            // criações em paralelo, é a restrição que arbitra, não um SELECT
            // antes do INSERT.
            Err(e)
                if e.as_database_error()
                    .and_then(|d| d.constraint())
                    .is_some_and(|c| c == "tv_channels_org_slug_key") =>
            {
                Err(rules::CreateError::SlugTaken)
            }
            Err(e) => Err(rules::CreateError::Repository(erro(e))),
        }
    }

    async fn get(
        &self,
        org_id: Uuid,
        id: Uuid,
    ) -> Result<Option<rules::TvChannel>, rules::RepositoryError> {
        let row: Option<TvChannelRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM tv_channels WHERE id = $1 AND org_id = $2"
        ))
        .bind(id)
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(erro)?;
        Ok(row.map(Into::into))
    }

    async fn update(
        &self,
        org_id: Uuid,
        id: Uuid,
        expected_version: i32,
        patch: &rules::TvChannelPatch,
    ) -> Result<Option<rules::TvChannel>, rules::RepositoryError> {
        let (set_retention, retention) = match patch.recording_retention_days {
            None => (false, None),
            Some(d) => (true, d),
        };
        let row: Option<TvChannelRow> = sqlx::query_as(&format!(
            "UPDATE tv_channels SET
                name = COALESCE($4, name),
                description = COALESCE($5, description),
                timezone = COALESCE($6, timezone),
                visibility = COALESCE($7, visibility),
                recording_retention_days = CASE WHEN $8 THEN $9 ELSE recording_retention_days END,
                version = version + 1, updated_at = now()
              WHERE id = $1 AND org_id = $2 AND version = $3
              RETURNING {COLUMNS}"
        ))
        .bind(id)
        .bind(org_id)
        .bind(expected_version)
        .bind(patch.name.as_deref())
        .bind(patch.description.as_deref())
        .bind(patch.timezone.as_deref())
        .bind(patch.visibility.map(rules::Visibility::as_str))
        .bind(set_retention)
        .bind(retention)
        .fetch_optional(&self.db)
        .await
        .map_err(erro)?;
        Ok(row.map(Into::into))
    }

    async fn delete_if_idle(
        &self,
        org_id: Uuid,
        id: Uuid,
    ) -> Result<rules::DeleteOutcome, rules::RepositoryError> {
        let slug: Option<String> = sqlx::query_scalar(
            "DELETE FROM tv_channels c WHERE c.id = $1 AND c.org_id = $2
                AND NOT EXISTS (SELECT 1 FROM tv_broadcast_sessions s
                                 WHERE s.channel_id = c.id AND s.ended_at IS NULL)
                AND NOT EXISTS (SELECT 1 FROM live_sessions l
                                 WHERE l.channel_id = c.id AND l.ended_at IS NULL)
              RETURNING c.slug",
        )
        .bind(id)
        .bind(org_id)
        .fetch_optional(&self.db)
        .await
        .map_err(erro)?;
        Ok(match slug {
            Some(slug) => rules::DeleteOutcome::Deleted { slug },
            None => rules::DeleteOutcome::Refused,
        })
    }
}

/// Os fusos que esta instalação reconhece: a base IANA compilada no Postgres,
/// que é a mesma que vai converter os horários da grelha (RF-14).
pub struct PgTimezones {
    db: PgPool,
}

impl PgTimezones {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl rules::TimezoneCatalog for PgTimezones {
    async fn knows(&self, name: &str) -> Result<bool, rules::RepositoryError> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_timezone_names WHERE name = $1)")
            .bind(name)
            .fetch_one(&self.db)
            .await
            .map_err(erro)
    }
}
