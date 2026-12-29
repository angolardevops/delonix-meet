//! A conversa de uma sala, como se volta a ler.

use super::room::Room;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Quantas mensagens voltam: as ÚLTIMAS, da mais antiga para a mais recente.
pub const HISTORY: i64 = 200;

#[derive(Debug, Clone)]
pub struct Message {
    pub id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub message: String,
    pub created_at: DateTime<Utc>,
    pub parent_id: Option<Uuid>,
    /// Quantas reacções por emoji.
    pub reactions: serde_json::Value,
    pub to_user_id: Option<Uuid>,
    pub to_username: Option<String>,
}

#[async_trait]
pub trait ChatHistory: Send + Sync {
    /// Uma conversa directa só volta a quem a enviou e a quem a recebeu.
    async fn seen_by(&self, room: Uuid, reader: Uuid) -> Result<Vec<Message>, DomainError>;
}

/// Quem pede pode estar nesta sala? A regra é a mesma de entrar nela.
#[async_trait]
pub trait RoomDoor: Send + Sync {
    async fn ensure_open(&self, room: &Room) -> Result<(), DomainError>;
}
