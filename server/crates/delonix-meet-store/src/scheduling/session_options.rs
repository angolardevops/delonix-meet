//! Adaptador Postgres das opções de sessão de uma reunião.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::session_options::{
    room_format, Options, SessionOptionsRepository,
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct OptionsRow {
    format: String,
    waiting_room: bool,
    auto_record: bool,
    record_quality: String,
}

pub struct PgSessionOptions {
    db: PgPool,
}

impl PgSessionOptions {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl SessionOptionsRepository for PgSessionOptions {
    async fn load(&self, meeting_id: Uuid) -> Result<Option<Options>, DomainError> {
        let row: Option<OptionsRow> = sqlx::query_as(
            "SELECT format, waiting_room, auto_record, record_quality FROM meetings WHERE id = $1",
        )
        .bind(meeting_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| Options {
            format: r.format,
            waiting_room: r.waiting_room,
            auto_record: r.auto_record,
            record_quality: r.record_quality,
        }))
    }

    async fn room_is_e2ee(&self, meeting_id: Uuid) -> Result<bool, DomainError> {
        let e2ee: Option<bool> = sqlx::query_scalar(
            "SELECT r.e2ee FROM meetings m JOIN rooms r ON r.code = m.room_code WHERE m.id = $1",
        )
        .bind(meeting_id)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(e2ee.unwrap_or(false))
    }

    async fn save(&self, meeting_id: Uuid, options: &Options) -> Result<(), DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        let room_code: Option<Option<String>> = sqlx::query_scalar(
            "UPDATE meetings SET format = $2, waiting_room = $3, auto_record = $4,
                                 record_quality = $5
             WHERE id = $1 RETURNING room_code",
        )
        .bind(meeting_id)
        .bind(&options.format)
        .bind(options.waiting_room)
        .bind(options.auto_record)
        .bind(&options.record_quality)
        .fetch_optional(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        if let Some(code) = room_code.flatten() {
            sqlx::query(
                "UPDATE rooms SET waiting_room = $2, format = $3, auto_record = $4,
                                  record_quality = $5
                 WHERE code = $1",
            )
            .bind(code)
            .bind(options.waiting_room)
            .bind(room_format(&options.format))
            .bind(options.auto_record)
            .bind(&options.record_quality)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
        }
        tx.commit().await.map_err(DomainError::internal)
    }
}
