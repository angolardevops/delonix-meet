//! Adaptador Postgres das séries de reuniões.

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::recurrence::{Series, SeriesRepository};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct SeriesRow {
    id: Uuid,
    starts_at: DateTime<Utc>,
    recurrence_freq: String,
    recurrence_interval: i16,
    recurrence_until: Option<NaiveDate>,
    recurrence_count: Option<i16>,
    recurrence_byday: Option<String>,
    children: i64,
}

impl From<SeriesRow> for Series {
    fn from(r: SeriesRow) -> Self {
        Self {
            id: r.id,
            starts_at: r.starts_at,
            freq: r.recurrence_freq,
            interval: r.recurrence_interval,
            until: r.recurrence_until,
            count: r.recurrence_count,
            byday: r.recurrence_byday,
            children: r.children,
        }
    }
}

/// Só as mães: uma ocorrência leva a recorrência da mãe, mas não gera outras.
const SERIES: &str = "SELECT p.id, p.starts_at, p.recurrence_freq, p.recurrence_interval,
        p.recurrence_until, p.recurrence_count, p.recurrence_byday,
        (SELECT COUNT(*) FROM meetings c WHERE c.recurrence_parent_id = p.id) AS children
   FROM meetings p
  WHERE p.recurrence_freq IS NOT NULL AND p.recurrence_parent_id IS NULL";

pub struct PgSeries {
    db: PgPool,
}

impl PgSeries {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl SeriesRepository for PgSeries {
    async fn find(&self, meeting_id: Uuid) -> Result<Option<Series>, DomainError> {
        let row: Option<SeriesRow> = sqlx::query_as(&format!("{SERIES} AND p.id = $1"))
            .bind(meeting_id)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    async fn active(&self) -> Result<Vec<Series>, DomainError> {
        let rows: Vec<SeriesRow> = sqlx::query_as(&format!(
            "{SERIES} AND (p.recurrence_until IS NULL OR p.recurrence_until > now()::date)"
        ))
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn append(
        &self,
        parent_id: Uuid,
        occurrences: &[DateTime<Utc>],
    ) -> Result<(), DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        // A mãe fica trancada: duas réplicas a arrancar ao mesmo tempo geravam
        // a série duas vezes. Nada na base impede duas instâncias à mesma hora.
        sqlx::query("SELECT 1 FROM meetings WHERE id = $1 FOR UPDATE")
            .bind(parent_id)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        // Só o que vem DEPOIS da última que já existe: gerar tudo outra vez
        // duplicava a série em cada passagem, e trazia de volta a ocorrência
        // que o anfitrião cancelou.
        //
        // A organização é a da mãe, nunca uma inferida de novo (migração 0104).
        // E a SALA também: uma série semanal tem UM link, como no Zoom e no
        // Teams. Quem desempata a ocorrência que acabou é o `started_at`.
        let created: Vec<Uuid> = sqlx::query_scalar(
            "INSERT INTO meetings (owner_id, title, description, kind, starts_at, duration_min,
                                   room_ref, recurrence_freq, recurrence_interval, recurrence_until,
                                   recurrence_count, recurrence_byday, recurrence_parent_id,
                                   org_id, room_code)
             SELECT p.owner_id, p.title, p.description, p.kind, t.starts_at, p.duration_min,
                    p.room_ref, p.recurrence_freq, p.recurrence_interval, p.recurrence_until,
                    p.recurrence_count, p.recurrence_byday, p.id, p.org_id, p.room_code
               FROM meetings p CROSS JOIN unnest($2::timestamptz[]) AS t(starts_at)
              WHERE p.id = $1
                AND t.starts_at > COALESCE(
                        (SELECT max(c.starts_at) FROM meetings c WHERE c.recurrence_parent_id = $1),
                        '-infinity')
             RETURNING id",
        )
        .bind(parent_id)
        .bind(occurrences)
        .fetch_all(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        sqlx::query(
            "INSERT INTO meeting_invitees (meeting_id, user_id)
             SELECT child, i.user_id FROM meeting_invitees i CROSS JOIN unnest($2::uuid[]) child
              WHERE i.meeting_id = $1
             ON CONFLICT DO NOTHING",
        )
        .bind(parent_id)
        .bind(&created)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        sqlx::query(
            "UPDATE meetings c SET format = p.format, waiting_room = p.waiting_room,
                    auto_record = p.auto_record, record_quality = p.record_quality
               FROM meetings p
              WHERE p.id = $1 AND c.recurrence_parent_id = p.id",
        )
        .bind(parent_id)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)
    }
}
