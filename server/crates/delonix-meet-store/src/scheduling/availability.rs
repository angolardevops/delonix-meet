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
    meeting_title: Option<String>,
    starts_at: DateTime<Utc>,
}

/// O título, só para quem participa. `$4` é quem pergunta.
const TITLE: &str = "CASE WHEN m.owner_id = $4 OR EXISTS (
                          SELECT 1 FROM meeting_invitees mine
                           WHERE mine.meeting_id = m.id AND mine.user_id = $4)
                     THEN m.title END";

/// As regras de pertença, de quem as tem. Cada uma recebe uma expressão SQL e
/// lê quem pergunta de `viewer.id`.
#[derive(Clone, Copy)]
pub struct Membership {
    /// Quem pergunta e esta pessoa são membros activos da mesma organização.
    pub colleague: fn(&'static str) -> String,
    /// Quem pergunta é membro activo desta organização.
    pub in_org: fn(&'static str) -> String,
}

pub struct PgAvailability {
    db: PgPool,
    membership: Membership,
}

impl PgAvailability {
    #[must_use]
    pub fn new(db: PgPool, membership: Membership) -> Self {
        Self { db, membership }
    }
}

#[async_trait]
impl AvailabilityReader for PgAvailability {
    async fn busy(&self, slot: &Slot) -> Result<Vec<Busy>, DomainError> {
        let colleague = (self.membership.colleague)("part.user_id");
        let rows: Vec<BusyRow> = sqlx::query_as(&format!(
            "SELECT DISTINCT part.user_id, u.username,
                    m.id AS meeting_id, {TITLE} AS meeting_title, m.starts_at
             FROM meetings m
             CROSS JOIN (SELECT $4::uuid AS id) viewer
             JOIN LATERAL (
                 SELECT m.owner_id AS user_id
                 UNION
                 SELECT i.user_id FROM meeting_invitees i
                 WHERE i.meeting_id = m.id AND i.status <> 'declined'
             ) part ON part.user_id = ANY($3)
             JOIN users u ON u.id = part.user_id
             WHERE m.starts_at < $2
               AND (m.starts_at + make_interval(mins => m.duration_min)) > $1
               AND (part.user_id = viewer.id OR {colleague})
             ORDER BY m.starts_at"
        ))
        .bind(slot.starts_at)
        .bind(slot.ends_at())
        .bind(&slot.user_ids)
        .bind(slot.host)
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
        let rows: Vec<(Uuid, Option<String>, DateTime<Utc>)> = sqlx::query_as(&format!(
            "SELECT m.id, {TITLE}, m.starts_at
             FROM meetings m
             WHERE m.room_ref = $1
               AND m.starts_at < $3
               AND (m.starts_at + make_interval(mins => m.duration_min)) > $2
             ORDER BY m.starts_at"
        ))
        .bind(room)
        .bind(slot.starts_at)
        .bind(slot.ends_at())
        .bind(slot.host)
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

    async fn room_is_shared(&self, room: Uuid, user: Uuid) -> Result<bool, DomainError> {
        let in_org = (self.membership.in_org)("mr.org_id");
        sqlx::query_scalar(&format!(
            "SELECT EXISTS (
                 SELECT 1 FROM meeting_rooms mr CROSS JOIN (SELECT $2::uuid AS id) viewer
                  WHERE mr.id = $1 AND {in_org})"
        ))
        .bind(room)
        .bind(user)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}
