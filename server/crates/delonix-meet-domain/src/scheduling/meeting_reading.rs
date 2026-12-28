//! Quem lê o quê de uma reunião.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// O lugar de uma pessoa numa reunião.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Host,
    Invitee,
}

fn not_found() -> DomainError {
    DomainError::not_found("not_found").with_message("not found")
}

/// Uma reunião que não existe e uma a que não se pertence respondem o mesmo.
pub fn ensure_participant(standing: Option<Standing>) -> Result<(), DomainError> {
    standing.map(|_| ()).ok_or_else(not_found)
}

/// O convidado já sabe que a reunião existe, por isso recebe a razão.
pub fn ensure_host(standing: Option<Standing>, refusal: &str) -> Result<(), DomainError> {
    match standing {
        Some(Standing::Host) => Ok(()),
        Some(Standing::Invitee) => {
            Err(DomainError::forbidden("meeting.not_host").with_message(refusal))
        }
        None => Err(not_found()),
    }
}

/// Só quem esteve na sala lhe lê a acta.
pub fn ensure_was_there(participated: bool) -> Result<(), DomainError> {
    participated.then_some(()).ok_or_else(not_found)
}

#[derive(Debug, Clone, Default)]
pub struct Minutes {
    pub title: String,
    pub minutes: String,
    pub transcript: String,
    pub minutes_ai_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct Invitee {
    pub user_id: Uuid,
    pub username: String,
    pub status: String,
    pub decline_reason: String,
    pub responded_at: Option<DateTime<Utc>>,
}

#[async_trait]
pub trait MeetingReader: Send + Sync {
    /// `None` = a reunião não existe, ou a pessoa não lhe pertence.
    async fn standing(
        &self,
        meeting_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<Standing>, DomainError>;
    async fn minutes(&self, meeting_id: Uuid) -> Result<Option<Minutes>, DomainError>;
    async fn was_in_room(&self, room_code: &str, user_id: Uuid) -> Result<bool, DomainError>;
    /// A da reunião que arrancou por último: numa série, não é a mais distante
    /// no calendário.
    async fn room_minutes(&self, room_code: &str) -> Result<Option<Minutes>, DomainError>;
    /// Com `only`, só essa pessoa.
    async fn invitees(
        &self,
        meeting_id: Uuid,
        only: Option<Uuid>,
    ) -> Result<Vec<Invitee>, DomainError>;
    /// Endereço e quando foi convidado.
    async fn external_invitees(
        &self,
        meeting_id: Uuid,
    ) -> Result<Vec<(String, DateTime<Utc>)>, DomainError>;
}
