//! Adaptador Postgres da sala em curso.

use super::rooms::PgRooms;
use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::{
    live_room::{LiveRooms, PollResult},
    room::Room,
};
use sqlx::{types::Json, PgPool};
use uuid::Uuid;

pub struct PgLiveRooms {
    pub db: PgPool,
}

#[async_trait]
impl LiveRooms for PgLiveRooms {
    async fn room(&self, id: Uuid) -> Result<Option<Room>, DomainError> {
        PgRooms::find(&self.db, id).await
    }

    async fn participant_limit(&self, org: Uuid) -> Result<Option<i32>, DomainError> {
        let limit: Option<Option<i32>> = sqlx::query_scalar(
            "SELECT max_concurrent_participants FROM organizations WHERE id = $1",
        )
        .bind(org)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(limit.flatten())
    }

    async fn allows_web_speech(&self, org: Uuid) -> Result<Option<bool>, DomainError> {
        sqlx::query_scalar("SELECT allow_web_speech FROM organizations WHERE id = $1")
            .bind(org)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)
    }

    async fn keep_poll(&self, room_code: &str, poll: &PollResult) -> Result<(), DomainError> {
        sqlx::query("UPDATE meetings SET polls = polls || $1::jsonb WHERE room_code = $2")
            .bind(Json([poll]))
            .bind(room_code)
            .execute(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }
}
