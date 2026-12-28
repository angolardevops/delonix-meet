//! Casos de uso de remarcar e de cancelar uma reunião.

use chrono::Utc;
use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::own_account;
use delonix_meet_domain::scheduling::{
    meeting_change as rules,
    meeting_reading::{ensure_host, MeetingReader},
};
use delonix_meet_facade::meeting_change::{MeetingChanges, RescheduleMeetingReq};
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::account_mail::record;

pub struct MeetingChangeService<M, R, N, A> {
    pub reader: M,
    pub repository: R,
    pub notices: N,
    pub audit: A,
}

impl<M, R, N, A> MeetingChanges for MeetingChangeService<M, R, N, A>
where
    M: MeetingReader,
    R: rules::MeetingChangeRepository,
    N: rules::MeetingChangeNotices,
    A: AuditSink,
{
    async fn reschedule(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        request: RescheduleMeetingReq,
    ) -> Result<(), DomainError> {
        let standing = self.reader.standing(meeting_id, user_id).await?;
        ensure_host(standing, "só o anfitrião remarca a reunião")?;
        let current = self.repository.schedule(meeting_id).await?;
        let current = current.ok_or_else(own_account::not_found)?;
        let (to, duration) = (request.starts_at, request.duration_min);
        rules::ensure_can_move(&current, to, duration, Utc::now())?;
        self.repository.move_to(meeting_id, to, duration).await?;

        let was_at = current.starts_at;
        let summary =
            serde_json::json!({"meeting_id": meeting_id, "was_at": was_at, "starts_at": to})
                .to_string();
        record(&self.audit, user_id, "meeting.rescheduled", &summary).await;
        self.notices.moved(meeting_id, user_id, was_at).await;
        Ok(())
    }

    async fn cancel(&self, user_id: Uuid, meeting_id: Uuid) -> Result<(), DomainError> {
        let farewell = self.notices.before_cancel(meeting_id, user_id).await;
        if !self.repository.delete(meeting_id, user_id).await? {
            return Err(own_account::not_found());
        }
        self.notices.cancelled(farewell).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting_reading::tests::{World, HOST, INVITEE, MEETING, STRANGER};
    use chrono::{DateTime, Duration};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Diary {
        started: bool,
        log: Mutex<Vec<&'static str>>,
    }

    impl Diary {
        fn note(&self, line: &'static str) {
            self.log.lock().unwrap().push(line);
        }
    }

    #[async_trait::async_trait]
    impl rules::MeetingChangeRepository for &Diary {
        async fn schedule(&self, _: Uuid) -> Result<Option<rules::Schedule>, DomainError> {
            Ok(Some(rules::Schedule {
                starts_at: Utc::now(),
                started: self.started,
                recurring: false,
            }))
        }
        async fn move_to(
            &self,
            _: Uuid,
            _: DateTime<Utc>,
            _: Option<i32>,
        ) -> Result<(), DomainError> {
            self.note("muda");
            Ok(())
        }
        async fn delete(&self, _: Uuid, host: Uuid) -> Result<bool, DomainError> {
            self.note("apaga");
            Ok(host == HOST)
        }
    }

    #[async_trait::async_trait]
    impl rules::MeetingChangeNotices for &Diary {
        type Farewell = ();
        async fn moved(&self, _: Uuid, _: Uuid, _: DateTime<Utc>) {
            self.note("avisa da hora nova");
        }
        async fn before_cancel(&self, _: Uuid, _: Uuid) {
            self.note("lê quem ia");
        }
        async fn cancelled(&self, (): ()) {
            self.note("avisa do cancelamento");
        }
    }

    type Service<'a> = MeetingChangeService<World, &'a Diary, &'a Diary, RecordingAuditSink>;

    fn service(diary: &Diary) -> Service<'_> {
        MeetingChangeService {
            reader: World,
            repository: diary,
            notices: diary,
            audit: RecordingAuditSink::default(),
        }
    }

    fn tomorrow() -> RescheduleMeetingReq {
        RescheduleMeetingReq {
            starts_at: Utc::now() + Duration::days(1),
            duration_min: None,
        }
    }

    #[tokio::test]
    async fn moving_is_recorded_and_told_after_it_is_written() {
        let diary = Diary::default();
        let s = service(&diary);
        s.reschedule(HOST, MEETING, tomorrow()).await.unwrap();
        assert_eq!(*diary.log.lock().unwrap(), ["muda", "avisa da hora nova"]);
        assert_eq!(s.audit.entries().len(), 1);
    }

    #[tokio::test]
    async fn only_the_host_moves_it_and_never_once_started() {
        let diary = Diary {
            started: true,
            ..Default::default()
        };
        let s = service(&diary);
        for (who, code) in [
            (INVITEE, "meeting.not_host"),
            (STRANGER, "not_found"),
            (HOST, "meeting.already_started"),
        ] {
            let refused = s.reschedule(who, MEETING, tomorrow()).await;
            assert_eq!(refused.err().unwrap().code, code);
        }
        assert!(diary.log.lock().unwrap().is_empty());
        assert!(s.audit.entries().is_empty());
    }

    #[tokio::test]
    async fn cancelling_reads_who_was_coming_before_erasing() {
        let diary = Diary::default();
        service(&diary).cancel(HOST, MEETING).await.unwrap();
        let log = diary.log.lock().unwrap().clone();
        assert_eq!(log, ["lê quem ia", "apaga", "avisa do cancelamento"]);
    }

    #[tokio::test]
    async fn nobody_is_told_of_a_cancellation_that_did_not_happen() {
        let diary = Diary::default();
        for who in [INVITEE, STRANGER] {
            let refused = service(&diary).cancel(who, MEETING).await;
            assert_eq!(refused.err().unwrap().code, "not_found");
        }
        let log = diary.log.lock().unwrap().clone();
        assert!(!log.contains(&"avisa do cancelamento"));
    }
}
