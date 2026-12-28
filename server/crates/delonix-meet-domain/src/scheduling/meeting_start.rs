//! Arrancar uma reunião agendada.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::{meeting_reading::Standing, session_options::Options};

#[derive(Debug, Clone)]
pub struct Scheduled {
    pub id: Uuid,
    pub title: String,
    /// `video` | `voice`.
    pub kind: String,
    pub starts_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    /// Só se a sala ainda existe.
    pub room_code: Option<String>,
}

/// A sala nasce com a reunião. Só as agendadas antes disso chegam sem ela, e
/// essas só o anfitrião as pode abrir.
pub fn ensure_may_open_room(standing: Standing) -> Result<(), DomainError> {
    match standing {
        Standing::Host => Ok(()),
        Standing::Invitee => Err(DomainError::invalid(
            "invalid_argument",
            "a reunião ainda não foi iniciada pelo anfitrião",
        )),
    }
}

/// O convidado não entra antes da hora numa reunião que ninguém arrancou: a
/// sala existe, mas estaria vazia. O cliente lê este código e mostra a espera.
pub fn ensure_may_enter(
    standing: Standing,
    meeting: &Scheduled,
    now: DateTime<Utc>,
) -> Result<(), DomainError> {
    let early = meeting.started_at.is_none() && now < meeting.starts_at;
    if standing == Standing::Invitee && early {
        return Err(DomainError::precondition(
            "meeting.not_started_yet",
            "a reunião ainda não começou",
        ));
    }
    Ok(())
}

#[async_trait]
pub trait ScheduledMeetings: Send + Sync {
    async fn find(&self, meeting_id: Uuid) -> Result<Option<Scheduled>, DomainError>;
    async fn attach_room(&self, meeting_id: Uuid, room_code: &str) -> Result<(), DomainError>;
}

#[async_trait]
pub trait MeetingRooms: Send + Sync {
    /// Uma sala nova com as opções agendadas. Devolve o código.
    async fn open(&self, host: Uuid, title: &str, options: &Options)
        -> Result<String, DomainError>;
}

#[async_trait]
pub trait StartSignal: Send + Sync {
    /// Marca o início, regista o `meeting.started` na mesma transacção e toca
    /// aos convidados. Acontece UMA vez: com dois separadores do anfitrião ao
    /// mesmo tempo, só um escreve, e só esse avisa.
    async fn begin(&self, host: Uuid, meeting_id: Uuid, room_code: &str)
        -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn an_invitee_waits_for_the_hour_or_for_the_host() {
        let now = Utc::now();
        let meeting = |starts_in: i64, started: bool| Scheduled {
            id: Uuid::nil(),
            title: String::new(),
            kind: "video".into(),
            starts_at: now + Duration::minutes(starts_in),
            started_at: started.then_some(now),
            room_code: None,
        };
        let early = ensure_may_enter(Standing::Invitee, &meeting(5, false), now);
        assert_eq!(early.unwrap_err().code, "meeting.not_started_yet");
        assert!(ensure_may_enter(Standing::Invitee, &meeting(5, true), now).is_ok());
        assert!(ensure_may_enter(Standing::Invitee, &meeting(0, false), now).is_ok());
        assert!(ensure_may_enter(Standing::Host, &meeting(5, false), now).is_ok());
    }
}
