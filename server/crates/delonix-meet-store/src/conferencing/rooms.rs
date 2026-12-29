//! Adaptador Postgres das salas.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    conferencing::{
        personal_room::{PersonalRooms, DEFAULT_TOPOLOGY, DEFAULT_WAITING_ROOM},
        room::{Attached, Booking, Cursor, NewRoom, Room, RoomRepository},
    },
    identity::own_account::not_found,
};
use sqlx::{postgres::PgArguments, query::QueryAs, PgPool, Postgres};
use uuid::Uuid;

/// Todos os campos de [`RoomRow`]: o `FromRow` falha em execução, e não a
/// compilar, se faltar uma coluna.
const COLUMNS: &str =
    "id, code, name, owner_id, topology, waiting_room, e2ee, format, allow_guests, created_at";

/// Quantas vezes se tenta um código novo quando o sorteado já existe.
const CODE_ATTEMPTS: usize = 5;

#[derive(sqlx::FromRow)]
struct RoomRow {
    id: Uuid,
    code: String,
    name: String,
    owner_id: Uuid,
    topology: String,
    waiting_room: bool,
    e2ee: bool,
    format: String,
    allow_guests: bool,
    created_at: DateTime<Utc>,
}

impl From<RoomRow> for Room {
    fn from(r: RoomRow) -> Self {
        Self {
            id: r.id,
            code: r.code,
            name: r.name,
            owner_id: r.owner_id,
            topology: r.topology,
            waiting_room: r.waiting_room,
            e2ee: r.e2ee,
            format: r.format,
            allow_guests: r.allow_guests,
            created_at: r.created_at,
        }
    }
}

type RoomQuery<'q> = QueryAs<'q, Postgres, RoomRow, PgArguments>;

/// `new_code` sorteia um código; quem grava é que sabe se já existia.
#[derive(Clone)]
pub struct PgRooms {
    pub db: PgPool,
    pub new_code: fn() -> String,
}

#[derive(sqlx::FromRow)]
struct AttachedRow {
    personal: bool,
    recordings: bool,
    upcoming_meeting: bool,
    studio: bool,
}

impl PgRooms {
    async fn one(&self, query: RoomQuery<'_>) -> Result<Option<Room>, sqlx::Error> {
        Ok(query.fetch_optional(&self.db).await?.map(Into::into))
    }

    /// Repete enquanto o código sorteado colidir com um que já existe.
    async fn with_new_code<'q>(
        &self,
        query: impl Fn(String) -> RoomQuery<'q>,
    ) -> Result<Option<Room>, sqlx::Error> {
        let mut attempt = 1;
        loop {
            match self.one(query((self.new_code)())).await {
                Err(sqlx::Error::Database(e))
                    if e.is_unique_violation() && attempt < CODE_ATTEMPTS =>
                {
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    pub async fn by_id(&self, id: Uuid) -> Result<Option<Room>, sqlx::Error> {
        let sql = format!("SELECT {COLUMNS} FROM rooms WHERE id = $1");
        self.one(sqlx::query_as(&sql).bind(id)).await
    }

    /// A sala com este id, para os outros adaptadores do contexto.
    pub(super) async fn find(db: &PgPool, id: Uuid) -> Result<Option<Room>, DomainError> {
        let sql = format!("SELECT {COLUMNS} FROM rooms WHERE id = $1");
        let row: Option<RoomRow> = sqlx::query_as(&sql)
            .bind(id)
            .fetch_optional(db)
            .await
            .map_err(DomainError::internal)?;
        Ok(row.map(Into::into))
    }

    pub async fn insert(&self, new: &NewRoom) -> Result<Room, sqlx::Error> {
        let sql = format!(
            "INSERT INTO rooms (code, name, owner_id, topology, waiting_room, e2ee, format)
             VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING {COLUMNS}"
        );
        let made = self.with_new_code(|code| {
            sqlx::query_as(&sql)
                .bind(code)
                .bind(&new.name)
                .bind(new.owner_id)
                .bind(&new.topology)
                .bind(new.waiting_room)
                .bind(new.e2ee)
                .bind(&new.format)
        });
        made.await?.ok_or(sqlx::Error::RowNotFound)
    }

    async fn personal(&self, owner_id: Uuid) -> Result<Option<Room>, sqlx::Error> {
        let sql = format!("SELECT {COLUMNS} FROM rooms WHERE owner_id = $1 AND is_personal");
        self.one(sqlx::query_as(&sql).bind(owner_id)).await
    }

    /// A sala pessoal, criada na primeira chamada. O árbitro entre pedidos
    /// simultâneos é o índice único parcial `rooms_personal_owner_uidx`
    /// (migração 0047): um ganha, e o outro não insere nada e lê a do vencedor.
    async fn ensure_personal(
        &self,
        owner_id: Uuid,
        default_name: &str,
    ) -> Result<Room, sqlx::Error> {
        if let Some(room) = self.personal(owner_id).await? {
            return Ok(room);
        }
        let sql = format!(
            "INSERT INTO rooms (code, name, owner_id, topology, waiting_room, e2ee, format, is_personal)
             VALUES ($1, $2, $3, $4, $5, false, 'normal', true)
             ON CONFLICT (owner_id) WHERE is_personal DO NOTHING RETURNING {COLUMNS}"
        );
        let made = self.with_new_code(|code| {
            sqlx::query_as(&sql)
                .bind(code)
                .bind(default_name)
                .bind(owner_id)
                .bind(DEFAULT_TOPOLOGY)
                .bind(DEFAULT_WAITING_ROOM)
        });
        match made.await? {
            Some(room) => Ok(room),
            None => {
                let winner = self.personal(owner_id).await?;
                winner.ok_or(sqlx::Error::RowNotFound)
            }
        }
    }

    async fn delete(&self, room: &Room) -> Result<Attached, sqlx::Error> {
        let mut tx = self.db.begin().await?;
        // A tranca faz esperar quem esteja a agarrar uma gravação ou um estúdio
        // à sala. Numa consulta à parte: a pergunta tem de ver o que essa outra
        // transacção gravou.
        sqlx::query("SELECT 1 FROM rooms WHERE id = $1 FOR UPDATE")
            .bind(room.id)
            .execute(&mut *tx)
            .await?;
        let found: Option<AttachedRow> = sqlx::query_as(
            "SELECT r.is_personal AS personal,
                    EXISTS (SELECT 1 FROM recordings WHERE room_id = r.id) AS recordings,
                    EXISTS (SELECT 1 FROM meetings
                             WHERE room_code = r.code AND starts_at > now()) AS upcoming_meeting,
                    EXISTS (SELECT 1 FROM studios WHERE room_id = r.id) AS studio
               FROM rooms r WHERE r.id = $1",
        )
        .bind(room.id)
        .fetch_optional(&mut *tx)
        .await?;
        let attached = found.map_or_else(Attached::default, |a| Attached {
            personal: a.personal,
            recordings: a.recordings,
            upcoming_meeting: a.upcoming_meeting,
            studio: a.studio,
        });
        if attached.ensure_nothing().is_ok() {
            sqlx::query("DELETE FROM rooms WHERE id = $1")
                .bind(room.id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(attached)
    }
}

#[async_trait]
impl RoomRepository for PgRooms {
    async fn by_code(&self, code: &str) -> Result<Option<Room>, DomainError> {
        let sql = format!("SELECT {COLUMNS} FROM rooms WHERE code = $1");
        let found = self.one(sqlx::query_as(&sql).bind(code.to_lowercase()));
        found.await.map_err(DomainError::internal)
    }

    async fn owned_by(
        &self,
        owner_id: Uuid,
        after: Option<&Cursor>,
        limit: i64,
    ) -> Result<Vec<Room>, DomainError> {
        let rows: Vec<RoomRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM rooms
              WHERE owner_id = $1
                AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3))
              ORDER BY created_at DESC, id DESC
              LIMIT $4"
        ))
        .bind(owner_id)
        .bind(after.map(|c| c.at))
        .bind(after.map(|c| c.id).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn create(&self, new: &NewRoom) -> Result<Room, DomainError> {
        self.insert(new).await.map_err(DomainError::internal)
    }

    async fn set_allow_guests(&self, id: Uuid, allow: bool) -> Result<Room, DomainError> {
        let sql = format!("UPDATE rooms SET allow_guests = $1 WHERE id = $2 RETURNING {COLUMNS}");
        let changed = self.one(sqlx::query_as(&sql).bind(allow).bind(id)).await;
        let changed = changed.map_err(DomainError::internal)?;
        changed.ok_or_else(not_found)
    }

    async fn delete_if_bare(&self, room: &Room) -> Result<Attached, DomainError> {
        self.delete(room)
            .await
            .map_err(crate::legal_hold::delete_error)
    }

    /// Numa série, as ocorrências partilham o código: interessa a próxima.
    async fn next_booking(&self, code: &str) -> Result<Option<Booking>, DomainError> {
        let row: Option<(DateTime<Utc>, i32, bool)> = sqlx::query_as(
            "SELECT starts_at, duration_min, started_at IS NOT NULL FROM meetings
              WHERE room_code = $1
                AND starts_at + make_interval(mins => duration_min) > now()
              ORDER BY starts_at ASC LIMIT 1",
        )
        .bind(code)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(starts_at, duration_min, started)| Booking {
            starts_at,
            duration_min,
            started,
        }))
    }
}

#[async_trait]
impl PersonalRooms for PgRooms {
    async fn owner_name(&self, owner: Uuid) -> Result<String, DomainError> {
        let name = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
            .bind(owner)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)?;
        name.ok_or_else(not_found)
    }

    async fn ensure(&self, owner: Uuid, default_name: &str) -> Result<Room, DomainError> {
        let room = self.ensure_personal(owner, default_name).await;
        room.map_err(DomainError::internal)
    }

    async fn change(
        &self,
        owner: Uuid,
        name: Option<&str>,
        waiting_room: Option<bool>,
    ) -> Result<Room, DomainError> {
        let sql = format!(
            "UPDATE rooms SET name = COALESCE($2, name), waiting_room = COALESCE($3, waiting_room)
              WHERE owner_id = $1 AND is_personal RETURNING {COLUMNS}"
        );
        let query = sqlx::query_as(&sql).bind(owner).bind(name);
        let changed = self.one(query.bind(waiting_room)).await;
        changed
            .map_err(DomainError::internal)?
            .ok_or_else(not_found)
    }

    async fn rotate_code(&self, owner: Uuid) -> Result<Room, DomainError> {
        let sql = format!(
            "UPDATE rooms SET code = $2 WHERE owner_id = $1 AND is_personal RETURNING {COLUMNS}"
        );
        let rotated = self.with_new_code(|code| sqlx::query_as(&sql).bind(owner).bind(code));
        let rotated = rotated.await.map_err(DomainError::internal)?;
        rotated.ok_or_else(not_found)
    }
}
