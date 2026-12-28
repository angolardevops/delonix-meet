//! Casos de uso da escrita da acta e do pedido do resumo.

use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::own_account;
use delonix_meet_domain::scheduling::{
    meeting_reading::{ensure_participant, MeetingReader},
    minutes as rules,
};
use delonix_meet_facade::meeting_minutes::{MinutesReq, MinutesWriting, MomSummaryState};
use uuid::Uuid;

pub struct MinutesWritingService<M, R, D> {
    pub reader: M,
    pub repository: R,
    pub redactor: D,
}

impl<M, R, D> MinutesWriting for MinutesWritingService<M, R, D>
where
    M: MeetingReader,
    R: rules::MinutesRepository,
    D: rules::Redactor,
{
    async fn save(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        request: MinutesReq,
    ) -> Result<(), DomainError> {
        ensure_participant(self.reader.standing(meeting_id, user_id).await?)?;
        // DLP À ENTRADA (R231): censurar aqui protege de uma vez todos os
        // leitores a jusante (base, prompt do resumo, webhook).
        let clean = |text: &str| rules::clip(&self.redactor.redact(text.trim()));
        let (minutes, transcript) = (clean(&request.minutes), clean(&request.transcript));
        self.repository
            .save(meeting_id, &minutes, &transcript)
            .await
    }

    async fn save_for_room(
        &self,
        user_id: Uuid,
        room_code: &str,
        request: MinutesReq,
    ) -> Result<(), DomainError> {
        let meeting = self.repository.meeting_in_room(room_code, user_id).await?;
        let meeting = meeting.ok_or_else(own_account::not_found)?;
        self.save(user_id, meeting, request).await
    }

    async fn request_summary(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
    ) -> Result<MomSummaryState, DomainError> {
        ensure_participant(self.reader.standing(meeting_id, user_id).await?)?;
        let current = self.reader.minutes(meeting_id).await?;
        let current = current.ok_or_else(own_account::not_found)?;
        rules::ensure_worth_summarising(&current.transcript)?;
        let state = self.repository.queue_summary(meeting_id).await?;
        Ok(MomSummaryState {
            queued_at: state.queued_at,
            attempts: state.attempts,
            next_attempt_at: state.next_attempt_at,
            summarized_at: state.summarized_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting_reading::tests::{World, HOST, INVITEE, MEETING, STRANGER};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Shelf(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl rules::MinutesRepository for &Shelf {
        async fn save(&self, _: Uuid, minutes: &str, heard: &str) -> Result<(), DomainError> {
            self.0.lock().unwrap().push(format!("{minutes}|{heard}"));
            Ok(())
        }
        async fn meeting_in_room(&self, _: &str, user: Uuid) -> Result<Option<Uuid>, DomainError> {
            Ok((user != STRANGER).then_some(MEETING))
        }
        async fn queue_summary(&self, _: Uuid) -> Result<rules::SummaryState, DomainError> {
            self.0.lock().unwrap().push("fila".into());
            Ok(rules::SummaryState::default())
        }
    }

    struct Hide;

    impl rules::Redactor for Hide {
        fn redact(&self, text: &str) -> String {
            text.replace("4111", "****")
        }
    }

    fn service(shelf: &Shelf) -> MinutesWritingService<World, &Shelf, Hide> {
        MinutesWritingService {
            reader: World,
            repository: shelf,
            redactor: Hide,
        }
    }

    fn request() -> MinutesReq {
        MinutesReq {
            minutes: " cartão 4111 ".into(),
            transcript: "disse 4111".into(),
            room_code: None,
        }
    }

    #[tokio::test]
    async fn what_is_saved_was_redacted_by_id_and_by_room() {
        let shelf = Shelf::default();
        let s = service(&shelf);
        s.save(HOST, MEETING, request()).await.unwrap();
        s.save_for_room(INVITEE, "abc", request()).await.unwrap();
        let saved = shelf.0.lock().unwrap().clone();
        assert_eq!(saved, ["cartão ****|disse ****"; 2]);
    }

    #[tokio::test]
    async fn a_stranger_writes_nothing_and_learns_nothing() {
        let shelf = Shelf::default();
        let s = service(&shelf);
        let codes = [
            s.save(STRANGER, MEETING, request()).await.err(),
            s.save_for_room(STRANGER, "abc", request()).await.err(),
            s.request_summary(STRANGER, MEETING).await.err(),
        ]
        .map(|e| e.unwrap().code);
        assert_eq!(codes, ["not_found"; 3]);
        assert!(shelf.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn without_a_transcript_nothing_is_queued() {
        let shelf = Shelf::default();
        let s = service(&shelf);
        let refused = s.request_summary(HOST, MEETING).await;
        assert_eq!(refused.err().unwrap().code, "mom.no_transcript");
        assert!(shelf.0.lock().unwrap().is_empty());
    }
}
