//! Casos de uso dos convites de uma reunião.

use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::{own_account, validation::normalize_email};
use delonix_meet_domain::scheduling::{
    invitation::{self as rules, Answer},
    meeting_reading::{ensure_host, MeetingReader},
};
use delonix_meet_facade::meeting_invitation::{
    ExternalInviteeResp, MeetingInvitations, RespondReq,
};
use delonix_meet_facade::meeting_reading::InviteeResponse;
use uuid::Uuid;

use crate::meeting_reading::invitee;

pub struct MeetingInvitationService<M, R, N> {
    pub reader: M,
    pub repository: R,
    pub notices: N,
}

impl<M: MeetingReader, R, N> MeetingInvitationService<M, R, N> {
    async fn require_host(&self, meeting_id: Uuid, user_id: Uuid) -> Result<(), DomainError> {
        let standing = self.reader.standing(meeting_id, user_id).await?;
        ensure_host(standing, "só o anfitrião convida de fora")
    }
}

impl<M, R, N> MeetingInvitations for MeetingInvitationService<M, R, N>
where
    M: MeetingReader,
    R: rules::InvitationRepository,
    N: rules::InvitationNotices,
{
    async fn respond(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        request: RespondReq,
    ) -> Result<InviteeResponse, DomainError> {
        let answer = Answer::parse(&request.status, &request.reason)?;
        if !self.repository.answer(meeting_id, user_id, &answer).await? {
            return Err(own_account::not_found());
        }
        if answer.is_refusal() {
            self.notices
                .refused(meeting_id, user_id, &answer.reason)
                .await?;
        }
        let mine = self.reader.invitees(meeting_id, Some(user_id)).await?.pop();
        mine.map(invitee).ok_or_else(own_account::not_found)
    }

    async fn invite_external(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        email: &str,
    ) -> Result<ExternalInviteeResp, DomainError> {
        self.require_host(meeting_id, user_id).await?;
        let email = rules::external_email(email)?;
        rules::ensure_room_for_one_more(self.repository.external_count(meeting_id).await?)?;
        self.repository
            .add_external(meeting_id, &email, user_id)
            .await?;
        let channel = self.notices.invite_external(meeting_id, &email).await?;
        Ok(ExternalInviteeResp {
            email,
            delivery_channel: channel.to_string(),
        })
    }

    async fn remove_external(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        email: &str,
    ) -> Result<(), DomainError> {
        self.require_host(meeting_id, user_id).await?;
        self.repository
            .remove_external(meeting_id, &normalize_email(email))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting_reading::tests::{World, HOST, INVITEE, MEETING, STRANGER};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Book {
        full: bool,
        log: Mutex<Vec<String>>,
    }

    impl Book {
        fn note(&self, line: String) {
            self.log.lock().unwrap().push(line);
        }
    }

    #[async_trait::async_trait]
    impl rules::InvitationRepository for &Book {
        async fn answer(&self, _: Uuid, user: Uuid, a: &Answer) -> Result<bool, DomainError> {
            self.note(format!("resposta {}", a.status));
            Ok(user == INVITEE)
        }
        async fn external_count(&self, _: Uuid) -> Result<i64, DomainError> {
            Ok(if self.full { 50 } else { 0 })
        }
        async fn add_external(&self, _: Uuid, email: &str, _: Uuid) -> Result<(), DomainError> {
            self.note(format!("junta {email}"));
            Ok(())
        }
        async fn remove_external(&self, _: Uuid, email: &str) -> Result<(), DomainError> {
            self.note(format!("tira {email}"));
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl rules::InvitationNotices for &Book {
        async fn refused(&self, _: Uuid, _: Uuid, reason: &str) -> Result<(), DomainError> {
            self.note(format!("avisa {reason}"));
            Ok(())
        }
        async fn invite_external(&self, _: Uuid, email: &str) -> Result<&'static str, DomainError> {
            self.note(format!("convida {email}"));
            Ok("email")
        }
    }

    fn service(book: &Book) -> MeetingInvitationService<World, &Book, &Book> {
        MeetingInvitationService {
            reader: World,
            repository: book,
            notices: book,
        }
    }

    fn reply(status: &str, reason: &str) -> RespondReq {
        RespondReq {
            status: status.into(),
            reason: reason.into(),
        }
    }

    #[tokio::test]
    async fn only_a_refusal_is_told_to_the_host() {
        let book = Book::default();
        let s = service(&book);
        s.respond(INVITEE, MEETING, reply("accepted", ""))
            .await
            .unwrap();
        s.respond(INVITEE, MEETING, reply("declined", "férias"))
            .await
            .unwrap();
        let log = book.log.lock().unwrap().join(", ");
        assert_eq!(log, "resposta accepted, resposta declined, avisa férias");
    }

    #[tokio::test]
    async fn who_was_not_invited_cannot_answer_nor_warn_the_host() {
        let book = Book::default();
        let refused = service(&book)
            .respond(STRANGER, MEETING, reply("declined", "não"))
            .await;
        assert_eq!(refused.err().unwrap().code, "not_found");
        assert_eq!(*book.log.lock().unwrap(), ["resposta declined"]);
    }

    #[tokio::test]
    async fn only_the_host_changes_who_comes_from_outside() {
        let book = Book::default();
        let s = service(&book);
        for (who, code) in [(INVITEE, "meeting.not_host"), (STRANGER, "not_found")] {
            let added = s.invite_external(who, MEETING, "eva@fora.pt").await;
            let removed = s.remove_external(who, MEETING, "eva@fora.pt").await;
            assert_eq!(added.err().unwrap().code, code);
            assert_eq!(removed.err().unwrap().code, code);
        }
        assert!(book.log.lock().unwrap().is_empty());
        let sent = s.invite_external(HOST, MEETING, " Eva@Fora.pt").await;
        assert_eq!(sent.unwrap().delivery_channel, "email");
        s.remove_external(HOST, MEETING, "EVA@fora.pt")
            .await
            .unwrap();
        let log = book.log.lock().unwrap().join(", ");
        assert_eq!(
            log,
            "junta eva@fora.pt, convida eva@fora.pt, tira eva@fora.pt"
        );
    }

    #[tokio::test]
    async fn a_full_list_invites_nobody_else() {
        let book = Book {
            full: true,
            ..Default::default()
        };
        let service = service(&book);
        let refused = service.invite_external(HOST, MEETING, "eva@fora.pt");
        let code = refused.await.err().unwrap().code;
        assert_eq!(code, "meeting.too_many_external_invitees");
        assert!(book.log.lock().unwrap().is_empty());
    }
}
