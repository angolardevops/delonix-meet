//! Caso de uso de arrancar uma reunião agendada.

use chrono::Utc;
use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::own_account;
use delonix_meet_domain::scheduling::{
    meeting_reading::{MeetingReader, Standing},
    meeting_start::{
        ensure_may_enter, ensure_may_open_room, MeetingRooms, ScheduledMeetings, StartSignal,
    },
    session_options::SessionOptionsRepository,
};
use delonix_meet_facade::meeting_start::{MeetingStart, StartResp};
use uuid::Uuid;

pub struct MeetingStartService<M, O, S, R, G> {
    pub reader: M,
    pub options: O,
    pub meetings: S,
    pub rooms: R,
    pub signal: G,
}

impl<M, O, S, R, G> MeetingStart for MeetingStartService<M, O, S, R, G>
where
    M: MeetingReader,
    O: SessionOptionsRepository,
    S: ScheduledMeetings,
    R: MeetingRooms,
    G: StartSignal,
{
    async fn start(&self, user_id: Uuid, meeting_id: Uuid) -> Result<StartResp, DomainError> {
        // Quem recebeu o link e não está na lista entra pela porta da sala, não
        // por aqui: para essa pessoa a reunião não existe.
        let standing = self.reader.standing(meeting_id, user_id).await?;
        let standing = standing.ok_or_else(own_account::not_found)?;
        let found = self.meetings.find(meeting_id).await?;
        let meeting = found.ok_or_else(own_account::not_found)?;
        let options = self.options.load(meeting_id).await?;
        let options = options.ok_or_else(own_account::not_found)?;

        let code = match &meeting.room_code {
            Some(code) => code.clone(),
            None => {
                ensure_may_open_room(standing)?;
                let code = self.rooms.open(user_id, &meeting.title, &options).await?;
                self.meetings.attach_room(meeting_id, &code).await?;
                code
            }
        };
        ensure_may_enter(standing, &meeting, Utc::now())?;
        if standing == Standing::Host && meeting.started_at.is_none() {
            self.signal.begin(user_id, meeting_id, &code).await?;
        }
        Ok(StartResp {
            code,
            kind: meeting.kind,
            format: options.format,
            waiting_room: options.waiting_room,
            auto_record: options.auto_record,
            record_quality: options.record_quality,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting_reading::tests::{World, HOST, INVITEE, MEETING, STRANGER};
    use chrono::Duration;
    use delonix_meet_domain::scheduling::{meeting_start::Scheduled, session_options::Options};
    use std::sync::Mutex;

    /// Uma reunião daqui a uma hora, e o que lhe foi feito.
    struct Later {
        room: Option<&'static str>,
        started: bool,
        done: Mutex<Vec<String>>,
    }

    impl Later {
        fn note(&self, what: String) {
            self.done.lock().unwrap().push(what);
        }
    }

    #[async_trait::async_trait]
    impl ScheduledMeetings for &Later {
        async fn find(&self, id: Uuid) -> Result<Option<Scheduled>, DomainError> {
            Ok(Some(Scheduled {
                id,
                title: "Direcção".into(),
                kind: "voice".into(),
                starts_at: Utc::now() + Duration::hours(1),
                started_at: self.started.then(Utc::now),
                room_code: self.room.map(Into::into),
            }))
        }
        async fn attach_room(&self, _: Uuid, code: &str) -> Result<(), DomainError> {
            self.note(format!("attach {code}"));
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl MeetingRooms for &Later {
        async fn open(&self, _: Uuid, title: &str, o: &Options) -> Result<String, DomainError> {
            self.note(format!("open {title} {}", o.format));
            Ok("nova".into())
        }
    }

    #[async_trait::async_trait]
    impl StartSignal for &Later {
        async fn begin(&self, _: Uuid, _: Uuid, code: &str) -> Result<(), DomainError> {
            self.note(format!("begin {code}"));
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl SessionOptionsRepository for &Later {
        async fn load(&self, _: Uuid) -> Result<Option<Options>, DomainError> {
            Ok(Some(Options {
                format: "training".into(),
                waiting_room: true,
                auto_record: false,
                record_quality: "1080p".into(),
            }))
        }
        async fn room_is_e2ee(&self, _: Uuid) -> Result<bool, DomainError> {
            Ok(false)
        }
        async fn save(&self, _: Uuid, _: &Options) -> Result<(), DomainError> {
            unreachable!("arrancar não altera as opções")
        }
    }

    async fn start(
        who: Uuid,
        room: Option<&'static str>,
        started: bool,
    ) -> (Result<StartResp, DomainError>, Vec<String>) {
        let later = Later {
            room,
            started,
            done: Mutex::default(),
        };
        let service = MeetingStartService {
            reader: World,
            options: &later,
            meetings: &later,
            rooms: &later,
            signal: &later,
        };
        let answer = service.start(who, MEETING).await;
        let done = later.done.lock().unwrap().clone();
        (answer, done)
    }

    #[tokio::test]
    async fn the_host_begins_once_and_then_only_enters() {
        let (answer, done) = start(HOST, Some("abc"), false).await;
        let answer = answer.unwrap();
        assert_eq!(
            (answer.code.as_str(), answer.kind.as_str()),
            ("abc", "voice")
        );
        assert!(answer.waiting_room);
        assert_eq!(done, ["begin abc"]);
        let (answer, done) = start(HOST, Some("abc"), true).await;
        assert_eq!(answer.unwrap().code, "abc");
        assert!(done.is_empty());
    }

    #[tokio::test]
    async fn an_old_meeting_without_a_room_gets_one_from_the_host_only() {
        let (answer, done) = start(HOST, None, false).await;
        assert_eq!(answer.unwrap().code, "nova");
        assert_eq!(
            done,
            ["open Direcção training", "attach nova", "begin nova"]
        );
        let (answer, done) = start(INVITEE, None, false).await;
        assert_eq!(answer.err().unwrap().code, "invalid_argument");
        assert!(done.is_empty());
    }

    #[tokio::test]
    async fn an_invitee_never_begins_and_a_stranger_finds_nothing() {
        let (answer, done) = start(INVITEE, Some("abc"), false).await;
        assert_eq!(answer.err().unwrap().code, "meeting.not_started_yet");
        assert!(done.is_empty());
        let (answer, done) = start(INVITEE, Some("abc"), true).await;
        assert_eq!(answer.unwrap().code, "abc");
        assert!(done.is_empty());
        let (answer, done) = start(STRANGER, None, false).await;
        assert_eq!(answer.err().unwrap().code, "not_found");
        assert!(done.is_empty());
    }
}
