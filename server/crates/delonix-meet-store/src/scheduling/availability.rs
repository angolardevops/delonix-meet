//! Adaptador Postgres das sobreposições de agenda e de sala física.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::availability::{AvailabilityReader, Busy, Overlap, Slot};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct BusyRow {
    user_id: Uuid,
    username: String,
    meeting_id: Uuid,
    meeting_title: String,
    starts_at: DateTime<Utc>,
}

pub struct PgAvailability {
    db: PgPool,
}

impl PgAvailability {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl AvailabilityReader for PgAvailability {
    async fn busy(&self, slot: &Slot) -> Result<Vec<Busy>, DomainError> {
        let rows: Vec<BusyRow> = sqlx::query_as(
            "SELECT DISTINCT part.user_id, u.username,
                    m.id AS meeting_id, m.title AS meeting_title, m.starts_at
             FROM meetings m
             JOIN LATERAL (
                 SELECT m.owner_id AS user_id
                 UNION
                 SELECT i.user_id FROM meeting_invitees i
                 WHERE i.meeting_id = m.id AND i.status <> 'declined'
             ) part ON part.user_id = ANY($3)
             JOIN users u ON u.id = part.user_id
             WHERE m.starts_at < $2
               AND (m.starts_at + make_interval(mins => m.duration_min)) > $1
             ORDER BY m.starts_at",
        )
        .bind(slot.starts_at)
        .bind(slot.ends_at())
        .bind(&slot.user_ids)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let busy = |r: BusyRow| Busy {
            user_id: r.user_id,
            username: r.username,
            overlap: Overlap {
                meeting_id: r.meeting_id,
                meeting_title: r.meeting_title,
                starts_at: r.starts_at,
            },
        };
        Ok(rows.into_iter().map(busy).collect())
    }

    async fn room_overlaps(&self, slot: &Slot) -> Result<Vec<Overlap>, DomainError> {
        let Some(room) = slot.room_ref else {
            return Ok(vec![]);
        };
        let rows: Vec<(Uuid, String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT m.id, m.title, m.starts_at
             FROM meetings m
             WHERE m.room_ref = $1
               AND m.starts_at < $3
               AND (m.starts_at + make_interval(mins => m.duration_min)) > $2
             ORDER BY m.starts_at",
        )
        .bind(room)
        .bind(slot.starts_at)
        .bind(slot.ends_at())
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let overlap = |(meeting_id, meeting_title, starts_at)| Overlap {
            meeting_id,
            meeting_title,
            starts_at,
        };
        Ok(rows.into_iter().map(overlap).collect())
    }
}
