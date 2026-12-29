//! A sala: quem é dona, como nasce, quando abre, e quando não se apaga.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const NAME_MAX_CHARS: usize = 100;

#[derive(Debug, Clone, PartialEq)]
pub struct Room {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub owner_id: Uuid,
    pub topology: String,
    pub waiting_room: bool,
    pub e2ee: bool,
    pub format: String,
    pub allow_guests: bool,
    pub created_at: DateTime<Utc>,
}

impl Room {
    /// O código é a credencial: quem o conhece já lê os metadados, e esconder a
    /// existência aqui não escondia nada. Por isso `403` e não `404`.
    pub fn ensure_owner(&self, user_id: Uuid) -> Result<(), DomainError> {
        match self.owner_id == user_id {
            true => Ok(()),
            false => Err(DomainError::forbidden("permission_denied").with_message("forbidden")),
        }
    }
}

/// Uma sala por criar. O código sorteia-se ao gravar.
#[derive(Debug, Clone)]
pub struct NewRoom {
    pub owner_id: Uuid,
    pub name: String,
    pub topology: String,
    pub waiting_room: bool,
    pub e2ee: bool,
    pub format: String,
}

fn invalid(message: &'static str) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

impl NewRoom {
    /// Limpa o nome e recusa o que não serve.
    pub fn checked(self) -> Result<Self, DomainError> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > NAME_MAX_CHARS {
            return Err(invalid("room name must be 1-100 chars"));
        }
        if !matches!(self.topology.as_str(), "mesh" | "sfu") {
            return Err(invalid("topology must be 'mesh' or 'sfu'"));
        }
        if !matches!(
            self.format.as_str(),
            "normal" | "training" | "broadcast" | "hybrid"
        ) {
            return Err(invalid(
                "format must be 'normal', 'training', 'broadcast' or 'hybrid'",
            ));
        }
        Ok(Self {
            name: name.into(),
            ..self
        })
    }
}

/// O que se perdia, ou ficava a apontar para nada, se a sala desaparecesse.
#[derive(Debug, Clone, Copy, Default)]
pub struct Attached {
    pub personal: bool,
    pub recordings: bool,
    pub upcoming_meeting: bool,
    pub studio: bool,
}

impl Attached {
    /// A sala é a raiz de oito `ON DELETE CASCADE`: apagar RECUSA em vez de
    /// arrastar.
    pub fn ensure_nothing(self) -> Result<(), DomainError> {
        let (code, message) = match self {
            Self { personal: true, .. } => (
                "room.personal_cannot_be_deleted",
                "a sala pessoal é do sistema e não se apaga",
            ),
            Self {
                recordings: true, ..
            } => (
                "room.has_recordings",
                "a sala tem gravações: apaga-as primeiro, ou o ficheiro fica sem dono",
            ),
            Self {
                upcoming_meeting: true,
                ..
            } => (
                "room.has_scheduled_meeting",
                "a sala está marcada numa reunião que ainda não aconteceu",
            ),
            Self { studio: true, .. } => (
                "room.has_studio",
                "a sala é de um estúdio: apaga o estúdio primeiro — apagá-la levaria as câmaras emparelhadas",
            ),
            _ => return Ok(()),
        };
        Err(DomainError::conflict(code, message))
    }
}

/// A reunião que ainda não acabou nesta sala.
#[derive(Debug, Clone, Copy)]
pub struct Booking {
    pub starts_at: DateTime<Utc>,
    pub duration_min: i32,
    pub started: bool,
}

impl Booking {
    /// Já se pode entrar: o anfitrião arrancou, ou chegou a hora.
    #[must_use]
    pub fn is_open(&self, now: DateTime<Utc>) -> bool {
        self.started || now >= self.starts_at
    }
}

/// Descendente por `(created_at, id)`: o `id` desempata salas do mesmo instante.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cursor {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

#[async_trait]
pub trait RoomRepository: Send + Sync {
    /// O código não distingue maiúsculas.
    async fn by_code(&self, code: &str) -> Result<Option<Room>, DomainError>;
    async fn owned_by(
        &self,
        owner_id: Uuid,
        after: Option<&Cursor>,
        limit: i64,
    ) -> Result<Vec<Room>, DomainError>;
    async fn create(&self, new: &NewRoom) -> Result<Room, DomainError>;
    async fn set_allow_guests(&self, id: Uuid, allow: bool) -> Result<Room, DomainError>;
    /// Apaga a sala se não tiver nada agarrado; senão deixa-a e diz o que tem.
    /// Uma gravação que comece entretanto espera pela resposta.
    async fn delete_if_bare(&self, room: &Room) -> Result<Attached, DomainError>;
    async fn next_booking(&self, code: &str) -> Result<Option<Booking>, DomainError>;
}

#[async_trait]
pub trait RoomRights: Send + Sync {
    /// `sessions.create` (ADR-0008 §1).
    async fn ensure_may_create(&self, user_id: Uuid) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn a_name_is_measured_in_letters() {
        let named = |name: &str| {
            NewRoom {
                owner_id: Uuid::nil(),
                name: name.into(),
                topology: "sfu".into(),
                waiting_room: false,
                e2ee: false,
                format: "normal".into(),
            }
            .checked()
        };
        assert_eq!(named("  Direcção ").unwrap().name, "Direcção");
        assert!(named(&"ã".repeat(100)).is_ok());
        assert!(named(&"ã".repeat(101)).is_err());
        assert!(named("  ").is_err());
    }

    #[test]
    fn nothing_is_dragged_along() {
        assert!(Attached::default().ensure_nothing().is_ok());
        let all = Attached {
            personal: false,
            recordings: true,
            upcoming_meeting: true,
            studio: true,
        };
        assert_eq!(
            all.ensure_nothing().unwrap_err().code,
            "room.has_recordings"
        );
    }

    #[test]
    fn the_door_opens_on_time_or_when_the_host_starts() {
        let now = Utc::now();
        let tomorrow = Booking {
            starts_at: now + Duration::days(1),
            duration_min: 30,
            started: false,
        };
        assert!(!tomorrow.is_open(now));
        assert!(tomorrow.is_open(tomorrow.starts_at));
        let early = Booking {
            started: true,
            ..tomorrow
        };
        assert!(early.is_open(now));
    }
}
