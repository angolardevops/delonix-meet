//! Caso de uso de marcar uma reunião.

use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::{
    availability::{AvailabilityReader, Slot},
    invitation::external_emails,
    meeting_booking::{
        ensure_duration, ensure_kind, ensure_sms_reminder, title, HostRights, MeetingDesk,
        NewMeeting, Recurrence, DESCRIPTION_MAX_CHARS,
    },
    meeting_start::MeetingRooms,
    session_options::Options,
};
use delonix_meet_facade::{availability::Conflicts, meeting_booking::CreateMeetingReq};
use uuid::Uuid;

use crate::{availability::AvailabilityService, meeting_options};

pub struct MeetingBookingService<H, A, R, D> {
    pub rights: H,
    pub availability: AvailabilityService<A>,
    pub rooms: R,
    pub desk: D,
}

/// O que se pediu sobre SMS e o que saiu.
pub struct SmsOutcome<D> {
    pub invite: Option<D>,
    pub reminder_min: Option<i32>,
}

pub struct Booked<M, D> {
    pub meeting: M,
    pub conflicts: Conflicts,
    /// `None` = o pedido não falava de SMS.
    pub sms: Option<SmsOutcome<D>>,
}

impl<H, A, R, D> MeetingBookingService<H, A, R, D>
where
    H: HostRights,
    A: AvailabilityReader,
    R: MeetingRooms,
    D: MeetingDesk,
{
    pub async fn book(
        &self,
        host: Uuid,
        request: &CreateMeetingReq,
    ) -> Result<Booked<D::Meeting, D::SmsDelivery>, DomainError> {
        let title = title(&request.title)?;
        ensure_kind(&request.kind)?;
        ensure_duration(request.duration_min)?;
        // Os endereços externos validam-se ANTES de escrever: um mal formado no
        // meio da lista não pode deixar meia reunião criada.
        let external_emails = external_emails(&request.external_emails)?;
        self.rights.ensure_may_create(host).await?;
        meeting_options::validate(&request.options)?;
        let recurring = request.recurrence_freq.is_some();
        ensure_sms_reminder(request.sms_reminder_min, recurring)?;
        // Permissão ANTES de criar: pedir SMS sem poder enviá-los recusa o
        // pedido inteiro.
        let sms_org = match request.sms_invite || request.sms_reminder_min.is_some() {
            true => Some(self.rights.sms_org(host).await?),
            false => None,
        };
        let org_id = self.rights.home_org(host).await?;
        if let Some(org) = org_id {
            self.rights.quota(org).await?.ensure_one_more()?;
        }
        let slot = Slot::new(
            host,
            &request.invitee_ids,
            request.starts_at,
            request.duration_min,
            request.room_ref,
        );
        let conflicts = self.availability.for_booking(&slot).await?;

        let options = Options {
            format: request.options.format.clone(),
            waiting_room: request.options.waiting_room,
            auto_record: request.options.auto_record,
            record_quality: request.options.record_quality.clone(),
        };
        // A sala nasce com a reunião (migração 0114), para haver link desde que
        // se marca. Se gravar falhar a seguir, sobra uma sala vazia cujo código
        // ninguém recebeu.
        let room_code = self.rooms.open(host, title, &options).await?;
        let description = request.description.trim().chars();
        let new = NewMeeting {
            host,
            org_id,
            title: title.into(),
            description: description.take(DESCRIPTION_MAX_CHARS).collect(),
            kind: request.kind.clone(),
            starts_at: request.starts_at,
            duration_min: request.duration_min,
            room_ref: request.room_ref,
            room_code,
            recurrence: Recurrence {
                freq: request.recurrence_freq.clone(),
                interval: request.recurrence_interval,
                until: request.recurrence_until,
                count: request.recurrence_count,
                byday: request.recurrence_byday.clone(),
            },
            options,
            sms_reminder_min: request.sms_reminder_min,
            invitees: slot.user_ids.into_iter().filter(|u| *u != host).collect(),
            external_emails,
        };
        let (meeting, pending) = self.desk.book(&new).await?;
        self.desk.fill_series(&meeting).await;
        self.desk.announce(&meeting, &new, pending).await;

        let sms = match sms_org {
            None => None,
            Some(org) => {
                let invite = match request.sms_invite {
                    true => Some(
                        self.desk
                            .invite_by_sms(org, &meeting, &new.invitees)
                            .await?,
                    ),
                    false => None,
                };
                Some(SmsOutcome {
                    invite,
                    reminder_min: request.sms_reminder_min,
                })
            }
        };
        Ok(Booked {
            meeting,
            conflicts,
            sms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::scheduling::{
        availability::{Busy, Overlap},
        meeting_booking::Quota,
    };
    use delonix_meet_facade::meeting_options::SessionOptions;
    use std::sync::Mutex;

    const HOST: Uuid = Uuid::from_u128(1);
    const GUEST: Uuid = Uuid::from_u128(2);
    const ORG: Uuid = Uuid::from_u128(3);
    const TAKEN: Uuid = Uuid::from_u128(4);

    /// Uma organização com lugar para uma reunião, e o que lhe foi feito.
    #[derive(Default)]
    struct Office {
        may_not_create: bool,
        may_not_text: bool,
        used: i64,
        done: Mutex<Vec<String>>,
    }

    impl Office {
        fn note(&self, what: impl Into<String>) {
            self.done.lock().unwrap().push(what.into());
        }
    }

    #[async_trait::async_trait]
    impl HostRights for &Office {
        async fn ensure_may_create(&self, _: Uuid) -> Result<(), DomainError> {
            match self.may_not_create {
                true => Err(DomainError::forbidden("permission_denied")),
                false => Ok(()),
            }
        }
        async fn sms_org(&self, _: Uuid) -> Result<Uuid, DomainError> {
            match self.may_not_text {
                true => Err(DomainError::forbidden("permission_denied")),
                false => Ok(ORG),
            }
        }
        async fn home_org(&self, _: Uuid) -> Result<Option<Uuid>, DomainError> {
            Ok(Some(ORG))
        }
        async fn quota(&self, _: Uuid) -> Result<Quota, DomainError> {
            Ok(Quota {
                limit: Some(1),
                used: self.used,
            })
        }
    }

    #[async_trait::async_trait]
    impl AvailabilityReader for &Office {
        async fn busy(&self, _: &Slot) -> Result<Vec<Busy>, DomainError> {
            Ok(vec![])
        }
        async fn room_overlaps(&self, slot: &Slot) -> Result<Vec<Overlap>, DomainError> {
            let taken = slot.room_ref == Some(TAKEN);
            Ok(taken
                .then(|| Overlap {
                    meeting_id: Uuid::nil(),
                    meeting_title: None,
                    starts_at: slot.starts_at,
                })
                .into_iter()
                .collect())
        }
        async fn room_is_shared(&self, _: Uuid, _: Uuid) -> Result<bool, DomainError> {
            Ok(true)
        }
    }

    #[async_trait::async_trait]
    impl MeetingRooms for &Office {
        async fn open(&self, _: Uuid, _: &str, _: &Options) -> Result<String, DomainError> {
            self.note("room");
            Ok("abc".into())
        }
    }

    #[async_trait::async_trait]
    impl MeetingDesk for &Office {
        type Pending = ();
        type Meeting = NewMeeting;
        type SmsDelivery = usize;
        async fn book(&self, new: &NewMeeting) -> Result<(NewMeeting, ()), DomainError> {
            self.note("book");
            Ok((new.clone(), ()))
        }
        async fn fill_series(&self, _: &NewMeeting) {
            self.note("series");
        }
        async fn announce(&self, _: &NewMeeting, _: &NewMeeting, (): ()) {
            self.note("announce");
        }
        async fn invite_by_sms(
            &self,
            _: Uuid,
            _: &NewMeeting,
            to: &[Uuid],
        ) -> Result<usize, DomainError> {
            self.note("sms");
            Ok(to.len())
        }
    }

    fn request() -> CreateMeetingReq {
        CreateMeetingReq {
            title: " Direcção ".into(),
            description: "x".repeat(5000),
            kind: "video".into(),
            starts_at: Utc::now(),
            duration_min: 30,
            invitee_ids: vec![HOST, GUEST],
            external_emails: vec![],
            room_ref: None,
            recurrence_freq: None,
            recurrence_interval: 1,
            recurrence_until: None,
            recurrence_count: None,
            recurrence_byday: None,
            options: SessionOptions {
                format: "meeting".into(),
                waiting_room: true,
                auto_record: false,
                record_quality: "1080p".into(),
            },
            sms_invite: false,
            sms_reminder_min: None,
        }
    }

    async fn book(
        office: &Office,
        request: &CreateMeetingReq,
    ) -> Result<Booked<NewMeeting, usize>, DomainError> {
        let service = MeetingBookingService {
            rights: office,
            availability: AvailabilityService { reader: office },
            rooms: office,
            desk: office,
        };
        service.book(HOST, request).await
    }

    #[tokio::test]
    async fn a_booked_meeting_has_a_room_and_the_host_is_not_invited() {
        let office = Office::default();
        let booked = book(&office, &request()).await.unwrap();
        let new = booked.meeting;
        assert_eq!(
            (new.title.as_str(), new.room_code.as_str()),
            ("Direcção", "abc")
        );
        assert_eq!((new.org_id, new.invitees), (Some(ORG), vec![GUEST]));
        assert_eq!(new.description.len(), 4000);
        assert!(new.options.waiting_room && booked.sms.is_none());
        let done = office.done.lock().unwrap().clone();
        assert_eq!(done, ["room", "book", "series", "announce"]);
    }

    #[tokio::test]
    async fn a_refusal_writes_nothing_not_even_a_room() {
        let refused = |office: Office, request: CreateMeetingReq| async move {
            let code = book(&office, &request).await.err().unwrap().code;
            assert!(office.done.lock().unwrap().is_empty());
            code
        };
        let no_right = Office {
            may_not_create: true,
            ..Office::default()
        };
        assert_eq!(refused(no_right, request()).await, "permission_denied");
        let full = Office {
            used: 1,
            ..Office::default()
        };
        assert_eq!(refused(full, request()).await, "conflict");
        let no_sms = Office {
            may_not_text: true,
            ..Office::default()
        };
        let mut wanted = request();
        wanted.sms_invite = true;
        assert_eq!(refused(no_sms, wanted).await, "permission_denied");
        let mut wanted = request();
        wanted.room_ref = Some(TAKEN);
        assert_eq!(refused(Office::default(), wanted).await, "conflict");
        let mut wanted = request();
        wanted.external_emails = vec!["não é email".into()];
        let code = refused(Office::default(), wanted).await;
        assert_eq!(code, "meeting.invalid_external_email");
    }

    #[tokio::test]
    async fn a_reminder_alone_sends_nothing_now() {
        let office = Office::default();
        let mut wanted = request();
        wanted.sms_reminder_min = Some(15);
        let sms = book(&office, &wanted).await.unwrap().sms.unwrap();
        assert_eq!((sms.invite, sms.reminder_min), (None, Some(15)));
        wanted.sms_invite = true;
        let sms = book(&office, &wanted).await.unwrap().sms.unwrap();
        assert_eq!(sms.invite, Some(1));
    }
}
