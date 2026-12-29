//! Adaptador Postgres da conversa de uma sala.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::room_chat::{ChatHistory, Message, HISTORY};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgChatHistory {
    pub db: PgPool,
}

#[derive(sqlx::FromRow)]
struct MessageRow {
    id: Uuid,
    user_id: Uuid,
    username: String,
    message: String,
    created_at: DateTime<Utc>,
    parent_id: Option<Uuid>,
    reactions: serde_json::Value,
    to_user_id: Option<Uuid>,
    to_username: Option<String>,
}

#[async_trait]
impl ChatHistory for PgChatHistory {
    async fn seen_by(&self, room: Uuid, reader: Uuid) -> Result<Vec<Message>, DomainError> {
        let rows: Vec<MessageRow> = sqlx::query_as(
            "SELECT * FROM (
                 SELECT m.id, m.user_id, m.username, m.message, m.created_at, m.parent_id,
                        COALESCE((SELECT jsonb_object_agg(r.emoji, r.n)
                                  FROM (SELECT emoji, count(*)::int AS n
                                        FROM room_chat_reactions
                                        WHERE message_id = m.id
                                        GROUP BY emoji) r), '{}'::jsonb) AS reactions,
                        m.to_user_id, m.to_username
                 FROM room_chat_messages m
                 WHERE m.room_id = $1
                   AND (m.to_user_id IS NULL OR m.user_id = $2 OR m.to_user_id = $2)
                 ORDER BY m.created_at DESC
                 LIMIT $3
             ) latest ORDER BY created_at ASC",
        )
        .bind(room)
        .bind(reader)
        .bind(HISTORY)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let messages = rows.into_iter().map(|r| Message {
            id: r.id,
            user_id: r.user_id,
            username: r.username,
            message: r.message,
            created_at: r.created_at,
            parent_id: r.parent_id,
            reactions: r.reactions,
            to_user_id: r.to_user_id,
            to_username: r.to_username,
        });
        Ok(messages.collect())
    }
}
