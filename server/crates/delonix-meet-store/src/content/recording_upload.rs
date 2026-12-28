//! Adaptador Postgres do envio de gravações.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::recording_upload::{NewRecording, Room, UploadRooms};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Na transacção de quem chama: o registo dos ficheiros entra na mesma.
pub async fn insert(
    conn: &mut PgConnection,
    new: &NewRecording,
) -> Result<DateTime<Utc>, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO recordings (id, room_id, uploader_id, filename, size_bytes, kind)
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING created_at",
    )
    .bind(new.id)
    .bind(new.room_id)
    .bind(new.uploader_id)
    .bind(&new.filename)
    .bind(new.size_bytes)
    .bind(new.kind)
    .fetch_one(conn)
    .await
}

/// O registo dos ficheiros sobrevive à linha: é por ele que se recolhe o que
/// tiver ficado escrito a meio.
pub async fn discard(db: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
    let sql = "DELETE FROM recordings WHERE id = $1";
    sqlx::query(sql).bind(id).execute(db).await.map(|_| ())
}

pub struct PgUploadRooms {
    db: PgPool,
}

impl PgUploadRooms {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl UploadRooms for PgUploadRooms {
    async fn by_code(&self, code: &str) -> Result<Option<Room>, DomainError> {
        let row: Option<(Uuid, String, String)> =
            sqlx::query_as("SELECT id, code, format FROM rooms WHERE code = $1")
                .bind(code.to_lowercase())
                .fetch_optional(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(row.map(|(id, code, format)| Room { id, code, format }))
    }

    async fn took_part(&self, room_id: Uuid, user_id: Uuid) -> Result<bool, DomainError> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_participants WHERE room_id = $1 AND user_id = $2)",
        )
        .bind(room_id)
        .bind(user_id)
        .fetch_one(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}
