//! Remarcar e cancelar uma reunião.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// O que se precisa de saber da reunião ANTES de a remarcar.
#[derive(Debug, Clone)]
pub struct Schedule {
    /// A hora que SAI da agenda: vai no aviso, ao lado da nova.
    pub starts_at: DateTime<Utc>,
    pub started: bool,
    /// O pai de uma série ou uma das suas instâncias.
    pub recurring: bool,
}

pub fn ensure_duration(minutes: i32) -> Result<(), DomainError> {
    if !(5..=1440).contains(&minutes) {
        return Err(DomainError::invalid(
            "invalid_argument",
            "duration must be 5-1440 min",
        ));
    }
    Ok(())
}

pub fn ensure_can_move(
    current: &Schedule,
    to: DateTime<Utc>,
    duration_min: Option<i32>,
    now: DateTime<Utc>,
) -> Result<(), DomainError> {
    if current.recurring {
        return Err(DomainError::conflict(
            "meeting.recurring_unsupported",
            "remarcar uma reunião recorrente ainda não existe: cancele a série e marque outra",
        ));
    }
    if current.started {
        return Err(DomainError::conflict(
            "meeting.already_started",
            "a reunião já começou: a hora de início deixou de ser uma marcação",
        ));
    }
    if to <= now {
        return Err(DomainError::invalid(
            "invalid_argument",
            "meeting.starts_in_past: a hora nova tem de estar no futuro",
        ));
    }
    duration_min.map_or(Ok(()), ensure_duration)
}

#[async_trait]
pub trait MeetingChangeRepository: Send + Sync {
    async fn schedule(&self, meeting_id: Uuid) -> Result<Option<Schedule>, DomainError>;
    /// Muda a hora, sobe a revisão do calendário e repõe o lembrete por SMS: o
    /// que já saiu para a hora antiga tem de sair outra vez. Sem duração, fica
    /// a que estava.
    async fn move_to(
        &self,
        meeting_id: Uuid,
        starts_at: DateTime<Utc>,
        duration_min: Option<i32>,
    ) -> Result<(), DomainError>;
    /// `false` = não existe ou não é de `host_id`.
    async fn delete(&self, meeting_id: Uuid, host_id: Uuid) -> Result<bool, DomainError>;
}

/// Os avisos a quem ia à reunião. Nunca falham para quem chama.
#[async_trait]
pub trait MeetingChangeNotices: Send + Sync {
    /// Tudo o que o cancelamento precisa de dizer.
    type Farewell: Send;

    async fn moved(&self, meeting_id: Uuid, host_id: Uuid, was_at: DateTime<Utc>);
    /// Lê-se ANTES de apagar: depois não há sala, nem revisão, nem endereços.
    async fn before_cancel(&self, meeting_id: Uuid, host_id: Uuid) -> Self::Farewell;
    async fn cancelled(&self, farewell: Self::Farewell);
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn only_a_single_meeting_still_to_come_moves_to_the_future() {
        let now = Utc::now();
        let (later, before) = (now + Duration::hours(1), now - Duration::hours(1));
        let plain = Schedule {
            starts_at: now,
            started: false,
            recurring: false,
        };
        let code = |s: &Schedule, to, d| ensure_can_move(s, to, d, now).err().map(|e| e.code);
        assert_eq!(code(&plain, later, None), None);
        assert_eq!(code(&plain, later, Some(1440)), None);
        assert_eq!(code(&plain, later, Some(4)), Some("invalid_argument"));
        assert_eq!(code(&plain, before, None), Some("invalid_argument"));
        assert_eq!(code(&plain, now, None), Some("invalid_argument"));
        let started = Schedule {
            started: true,
            ..plain.clone()
        };
        let already = Some("meeting.already_started");
        assert_eq!(code(&started, later, None), already);
        let series = Schedule {
            recurring: true,
            ..started
        };
        let unsupported = Some("meeting.recurring_unsupported");
        assert_eq!(code(&series, later, None), unsupported);
    }
}
