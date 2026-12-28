//! Casos de uso da leitura da acta e dos convidados de uma reunião.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{identity::own_account, scheduling::meeting_reading as rules};
use delonix_meet_facade::meeting_reading::{
    ExternalInvitee, InviteeResponse, MeetingMinutes, MeetingReading, RoomNotes,
};
use uuid::Uuid;

pub struct MeetingReadingService<R> {
    pub reader: R,
}

#[must_use]
pub fn invitee(i: rules::Invitee) -> InviteeResponse {
    InviteeResponse {
        user_id: i.user_id,
        username: i.username,
        status: i.status,
        decline_reason: i.decline_reason,
        responded_at: i.responded_at,
    }
}

impl<R: rules::MeetingReader> MeetingReading for MeetingReadingService<R> {
    async fn minutes(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
    ) -> Result<MeetingMinutes, DomainError> {
        rules::ensure_participant(self.reader.standing(meeting_id, user_id).await?)?;
        let found = self.reader.minutes(meeting_id).await?;
        let found = found.ok_or_else(own_account::not_found)?;
        Ok(MeetingMinutes {
            id: meeting_id,
            title: found.title,
            minutes: found.minutes,
            transcript: found.transcript,
            minutes_ai_at: found.minutes_ai_at,
        })
    }

    async fn room_notes(&self, user_id: Uuid, room_code: &str) -> Result<RoomNotes, DomainError> {
        rules::ensure_was_there(self.reader.was_in_room(room_code, user_id).await?)?;
        let found = self.reader.room_minutes(room_code).await?;
        let found = found.unwrap_or_default();
        Ok(RoomNotes {
            title: found.title,
            minutes: found.minutes,
            transcript: found.transcript,
        })
    }

    async fn invitees(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
    ) -> Result<Vec<InviteeResponse>, DomainError> {
        let standing = self.reader.standing(meeting_id, user_id).await?;
        rules::ensure_host(standing, "só o anfitrião vê as respostas dos convidados")?;
        let found = self.reader.invitees(meeting_id, None).await?;
        Ok(found.into_iter().map(invitee).collect())
    }

    async fn external_invitees(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
    ) -> Result<Vec<ExternalInvitee>, DomainError> {
        let standing = self.reader.standing(meeting_id, user_id).await?;
        rules::ensure_host(standing, "só o anfitrião convida de fora")?;
        let found = self.reader.external_invitees(meeting_id).await?;
        Ok(found
            .into_iter()
            .map(|(email, created_at)| ExternalInvitee { email, created_at })
            .collect())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use rules::Standing;

    pub(crate) const HOST: Uuid = Uuid::from_u128(1);
    pub(crate) const INVITEE: Uuid = Uuid::from_u128(2);
    pub(crate) const STRANGER: Uuid = Uuid::from_u128(3);
    pub(crate) const MEETING: Uuid = Uuid::from_u128(9);

    pub(crate) struct World;

    #[async_trait::async_trait]
    impl rules::MeetingReader for World {
        async fn standing(&self, _: Uuid, user: Uuid) -> Result<Option<Standing>, DomainError> {
            Ok(match user {
                HOST => Some(Standing::Host),
                INVITEE => Some(Standing::Invitee),
                _ => None,
            })
        }
        async fn minutes(&self, _: Uuid) -> Result<Option<rules::Minutes>, DomainError> {
            Ok(Some(rules::Minutes {
                minutes: "acta".into(),
                ..Default::default()
            }))
        }
        async fn was_in_room(&self, _: &str, user: Uuid) -> Result<bool, DomainError> {
            Ok(user != STRANGER)
        }
        async fn room_minutes(&self, _: &str) -> Result<Option<rules::Minutes>, DomainError> {
            Ok(None)
        }
        async fn invitees(
            &self,
            _: Uuid,
            _: Option<Uuid>,
        ) -> Result<Vec<rules::Invitee>, DomainError> {
            Ok(vec![rules::Invitee {
                user_id: INVITEE,
                username: "rui".into(),
                status: "pending".into(),
                decline_reason: String::new(),
                responded_at: None,
            }])
        }
        async fn external_invitees(
            &self,
            _: Uuid,
        ) -> Result<Vec<(String, DateTime<Utc>)>, DomainError> {
            Ok(vec![("eva@fora.pt".into(), Utc::now())])
        }
    }

    #[tokio::test]
    async fn host_and_invitee_read_the_minutes_and_a_stranger_finds_nothing() {
        let s = MeetingReadingService { reader: World };
        for who in [HOST, INVITEE] {
            assert_eq!(s.minutes(who, MEETING).await.unwrap().minutes, "acta");
        }
        let hidden = s.minutes(STRANGER, MEETING).await;
        assert_eq!(hidden.err().unwrap().code, "not_found");
    }

    #[tokio::test]
    async fn only_the_host_sees_who_was_invited() {
        let s = MeetingReadingService { reader: World };
        assert!(s.invitees(HOST, MEETING).await.is_ok());
        let outside = s.external_invitees(HOST, MEETING).await.unwrap();
        assert_eq!(outside[0].email, "eva@fora.pt");
        for (who, code) in [(INVITEE, "meeting.not_host"), (STRANGER, "not_found")] {
            let answers = s.invitees(who, MEETING).await.err().unwrap();
            let outside = s.external_invitees(who, MEETING).await.err().unwrap();
            assert_eq!((answers.code, outside.code), (code, code));
        }
    }

    #[tokio::test]
    async fn room_notes_are_for_who_was_there_and_empty_without_a_meeting() {
        let s = MeetingReadingService { reader: World };
        assert_eq!(s.room_notes(INVITEE, "abc").await.unwrap().minutes, "");
        let hidden = s.room_notes(STRANGER, "abc").await;
        assert_eq!(hidden.err().unwrap().code, "not_found");
    }
}
