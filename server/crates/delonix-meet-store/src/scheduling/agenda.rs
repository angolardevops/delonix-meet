//! Adaptador Postgres da agenda de uma pessoa.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::agenda::{source_system, AgendaItem, AgendaReader};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct AgendaRow {
    id: Uuid,
    owner_id: Uuid,
    owner_name: String,
    title: String,
    description: String,
    kind: String,
    starts_at: DateTime<Utc>,
    duration_min: i32,
    room_code: Option<String>,
    started_at: Option<DateTime<Utc>>,
    is_owner: bool,
    minutes: String,
    room_ref: Option<Uuid>,
    room_name: Option<String>,
    my_status: String,
    recurrence_freq: Option<String>,
    recurrence_interval: i16,
    recurrence_parent_id: Option<Uuid>,
    format: String,
    waiting_room: bool,
    auto_record: bool,
    record_quality: String,
    invitee_count: i64,
    external_ref: Option<String>,
}

fn item(r: AgendaRow) -> AgendaItem {
    AgendaItem {
        id: r.id,
        owner_id: r.owner_id,
        owner_name: r.owner_name,
        title: r.title,
        description: r.description,
        kind: r.kind,
        starts_at: r.starts_at,
        duration_min: r.duration_min,
        room_code: r.room_code,
        started_at: r.started_at,
        is_owner: r.is_owner,
        minutes: r.minutes,
        room_ref: r.room_ref,
        room_name: r.room_name,
        my_status: r.my_status,
        recurrence_freq: r.recurrence_freq,
        recurrence_interval: r.recurrence_interval,
        recurrence_parent_id: r.recurrence_parent_id,
        format: r.format,
        waiting_room: r.waiting_room,
        auto_record: r.auto_record,
        record_quality: r.record_quality,
        invitee_count: r.invitee_count,
        external_source: r.external_ref.as_deref().map(source_system),
    }
}

pub struct PgAgenda {
    db: PgPool,
}

impl PgAgenda {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl AgendaReader for PgAgenda {
    async fn of(
        &self,
        user_id: Uuid,
        ids: Option<&[Uuid]>,
    ) -> Result<Vec<AgendaItem>, DomainError> {
        // Parte dos dois índices (`meetings_owner_idx`, `meeting_invitees_user_idx`)
        // e só depois junta `meetings`: um `WHERE m.owner_id = $1 OR i.user_id IS
        // NOT NULL` obriga a varrer a tabela inteira. O `UNION` tira o duplicado do
        // dono que também é convidado.
        let rows: Vec<AgendaRow> = sqlx::query_as(
            r#"
            WITH mine AS (
                SELECT id FROM meetings WHERE owner_id = $1
                UNION
                SELECT meeting_id FROM meeting_invitees WHERE user_id = $1
            )
            SELECT m.id, m.owner_id, u.username AS owner_name, m.title, m.description,
                   m.kind, m.starts_at, m.duration_min, m.room_code, m.started_at,
                   (m.owner_id = $1) AS is_owner, m.minutes,
                   m.room_ref, mr.name AS room_name,
                   CASE WHEN m.owner_id = $1 THEN 'owner' ELSE COALESCE(i.status, 'pending') END AS my_status,
                   m.recurrence_freq, m.recurrence_interval, m.recurrence_parent_id,
                   m.format, m.waiting_room, m.auto_record, m.record_quality,
                   (SELECT COUNT(*) FROM meeting_invitees ic WHERE ic.meeting_id = m.id) AS invitee_count,
                   x.external_ref
            FROM mine
            JOIN meetings m ON m.id = mine.id
            JOIN users u ON u.id = m.owner_id
            LEFT JOIN meeting_invitees i ON i.meeting_id = m.id AND i.user_id = $1
            LEFT JOIN meeting_rooms mr ON mr.id = m.room_ref
            LEFT JOIN meeting_external_refs x ON x.meeting_id = m.id
            WHERE $2::uuid[] IS NULL OR m.id = ANY($2)
            ORDER BY m.starts_at ASC
            "#,
        )
        .bind(user_id)
        .bind(ids)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(item).collect())
    }
}
