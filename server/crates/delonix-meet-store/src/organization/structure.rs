//! Adaptador Postgres das filiais, dos grupos e das salas físicas.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::organization::structure::{
    ensure_quota, Branch, Group, MeetingRoom, StructureRepository,
};
use sqlx::PgPool;
use uuid::Uuid;

use crate::tenant_tx::tenant_tx;

const BRANCH_COLUMNS: &str = "id, org_id, name, location, created_at";
const MEETING_ROOM_COLUMNS: &str = "id, org_id, name, location, capacity";
const GROUP_COLUMNS: &str = "g.id, g.org_id, g.name, \
     (SELECT COUNT(*) FROM group_members gm WHERE gm.group_id = g.id) AS member_count";

#[derive(sqlx::FromRow)]
struct BranchRow {
    id: Uuid,
    org_id: Uuid,
    name: String,
    location: String,
    created_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct GroupRow {
    id: Uuid,
    org_id: Uuid,
    name: String,
    member_count: i64,
}

#[derive(sqlx::FromRow)]
struct MeetingRoomRow {
    id: Uuid,
    org_id: Uuid,
    name: String,
    location: String,
    capacity: i32,
}

fn branch(r: BranchRow) -> Branch {
    Branch {
        id: r.id,
        org_id: r.org_id,
        name: r.name,
        location: r.location,
        created_at: r.created_at,
    }
}

fn group(r: GroupRow) -> Group {
    Group {
        id: r.id,
        org_id: r.org_id,
        name: r.name,
        member_count: r.member_count,
    }
}

fn meeting_room(r: MeetingRoomRow) -> MeetingRoom {
    MeetingRoom {
        id: r.id,
        org_id: r.org_id,
        name: r.name,
        location: r.location,
        capacity: r.capacity,
    }
}

fn boom(e: sqlx::Error) -> DomainError {
    DomainError::internal(e)
}

pub struct PgStructure {
    db: PgPool,
}

impl PgStructure {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }

    async fn groups_tx(&self, org_id: Uuid, viewer: Uuid) -> sqlx::Result<Vec<GroupRow>> {
        let mut tx = tenant_tx(&self.db, viewer).await?;
        let rows = sqlx::query_as(&format!(
            "SELECT {GROUP_COLUMNS} FROM employee_groups g WHERE g.org_id = $1 ORDER BY g.name"
        ))
        .bind(org_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

#[async_trait]
impl StructureRepository for PgStructure {
    async fn branches(&self, org_id: Uuid) -> Result<Vec<Branch>, DomainError> {
        let rows: Vec<BranchRow> = sqlx::query_as(&format!(
            "SELECT {BRANCH_COLUMNS} FROM branches WHERE org_id = $1 ORDER BY name"
        ))
        .bind(org_id)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        Ok(rows.into_iter().map(branch).collect())
    }

    async fn insert_branch(
        &self,
        org_id: Uuid,
        name: &str,
        location: &str,
    ) -> Result<Branch, DomainError> {
        sqlx::query_as(&format!(
            "INSERT INTO branches (org_id, name, location) VALUES ($1, $2, $3)
             RETURNING {BRANCH_COLUMNS}"
        ))
        .bind(org_id)
        .bind(name)
        .bind(location)
        .fetch_one(&self.db)
        .await
        .map(branch)
        .map_err(boom)
    }

    async fn groups(&self, org_id: Uuid, viewer: Uuid) -> Result<Vec<Group>, DomainError> {
        let rows = self.groups_tx(org_id, viewer).await.map_err(boom)?;
        Ok(rows.into_iter().map(group).collect())
    }

    async fn insert_group(
        &self,
        org_id: Uuid,
        creator: Uuid,
        name: &str,
        members: &[Uuid],
    ) -> Result<Group, DomainError> {
        let mut tx = tenant_tx(&self.db, creator).await.map_err(boom)?;
        // A contagem corre na mesma transacção: fora dela a RLS dava zero.
        let (limit, used): (Option<i32>, i64) = sqlx::query_as(
            "SELECT max_groups, (SELECT COUNT(*) FROM employee_groups WHERE org_id = $1)
               FROM organizations WHERE id = $1",
        )
        .bind(org_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(boom)?;
        ensure_quota(used, limit)?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO employee_groups (org_id, name, created_by) VALUES ($1, $2, $3) RETURNING id",
        )
        .bind(org_id)
        .bind(name)
        .bind(creator)
        .fetch_one(&mut *tx)
        .await
        .map_err(boom)?;
        sqlx::query("INSERT INTO group_members (group_id, user_id) SELECT $1, unnest($2::uuid[])")
            .bind(id)
            .bind(members)
            .execute(&mut *tx)
            .await
            .map_err(boom)?;
        let row: GroupRow = sqlx::query_as(&format!(
            "SELECT {GROUP_COLUMNS} FROM employee_groups g WHERE g.id = $1"
        ))
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(boom)?;
        tx.commit().await.map_err(boom)?;
        Ok(group(row))
    }

    async fn meeting_rooms(&self, org_id: Uuid) -> Result<Vec<MeetingRoom>, DomainError> {
        let rows: Vec<MeetingRoomRow> = sqlx::query_as(&format!(
            "SELECT {MEETING_ROOM_COLUMNS} FROM meeting_rooms WHERE org_id = $1 ORDER BY name"
        ))
        .bind(org_id)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        Ok(rows.into_iter().map(meeting_room).collect())
    }

    async fn insert_meeting_room(
        &self,
        org_id: Uuid,
        name: &str,
        location: &str,
        capacity: i32,
    ) -> Result<MeetingRoom, DomainError> {
        let (limit, used): (Option<i32>, i64) = sqlx::query_as(
            "SELECT max_rooms, (SELECT COUNT(*) FROM meeting_rooms WHERE org_id = $1)
               FROM organizations WHERE id = $1",
        )
        .bind(org_id)
        .fetch_one(&self.db)
        .await
        .map_err(boom)?;
        ensure_quota(used, limit)?;
        sqlx::query_as(&format!(
            "INSERT INTO meeting_rooms (org_id, name, location, capacity) VALUES ($1, $2, $3, $4)
             RETURNING {MEETING_ROOM_COLUMNS}"
        ))
        .bind(org_id)
        .bind(name)
        .bind(location)
        .bind(capacity)
        .fetch_one(&self.db)
        .await
        .map(meeting_room)
        .map_err(boom)
    }
}
