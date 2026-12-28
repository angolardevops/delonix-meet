//! Casos de uso das reuniões geridas por um sistema externo.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    scheduling::{
        integration_meetings::{
            ensure_invitee_count, usable_email, Change, IntegrationMeetingRepository, Meeting,
            OrgPeople, Resolved, RoomLinks,
        },
        session_options::SessionOptionsRepository,
    },
};
use delonix_meet_facade::integration_meetings::{
    DeleteMeetingResp, IntegrationMeetings, InviteeReq, InviteeResp, MeetingResp, PatchMeetingReq,
    SkippedInvitee,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

use crate::meeting_options::{apply, load, validate_patch};

pub struct IntegrationMeetingsService<R, O, P, L, A> {
    pub meetings: R,
    pub options: O,
    pub people: P,
    pub links: L,
    pub audit: A,
}

impl<R, O, P, L, A> IntegrationMeetingsService<R, O, P, L, A>
where
    R: IntegrationMeetingRepository,
    O: SessionOptionsRepository,
    P: OrgPeople,
    L: RoomLinks,
    A: AuditSink,
{
    /// De outra organização responde como se não existisse.
    pub async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Meeting, DomainError> {
        self.meetings.find(org_id, id).await?.ok_or_else(not_found)
    }

    /// Junta os convidados que se resolvem e diz porque ficaram os outros de
    /// fora: um convidado nunca faz falhar o pedido.
    pub async fn invite(
        &self,
        org_id: Uuid,
        meeting: &Meeting,
        wanted: &[InviteeReq],
    ) -> Result<Vec<SkippedInvitee>, DomainError> {
        let mut skipped = Vec::new();
        for person in wanted {
            let name = person.name.as_deref();
            let found = self.people.resolve(org_id, &person.email, name).await?;
            if let Some(reason) = found.refusal() {
                skipped.push(SkippedInvitee {
                    email: person.email.trim().to_lowercase(),
                    reason: reason.into(),
                });
            }
            // O anfitrião não é convidado de si próprio.
            if let Resolved::User(id) = found {
                if id != meeting.owner_id {
                    self.meetings.invite(meeting.id, id).await?;
                }
            }
        }
        Ok(skipped)
    }

    /// A reunião como sai na API. `existing` = reencontrada, não criada.
    pub async fn answer(
        &self,
        org_id: Uuid,
        meeting: Meeting,
        skipped: Vec<SkippedInvitee>,
        existing: bool,
    ) -> Result<MeetingResp, DomainError> {
        // Só uma reunião anterior à migração 0114 não tem sala: leva o link
        // vazio, que é verdade, em vez de um que não abre.
        let room_code = meeting.room_code.unwrap_or_default();
        let join_url = match room_code.is_empty() {
            true => String::new(),
            false => self.links.link(org_id, &room_code).await,
        };
        let host = self.meetings.email_of(meeting.owner_id).await;
        let external_ref = self.meetings.external_ref(meeting.id).await;
        let invitees = self.meetings.invitees(meeting.id).await?;
        Ok(MeetingResp {
            id: meeting.id,
            external_ref: external_ref.ok().flatten(),
            title: meeting.title,
            starts_at: meeting.starts_at,
            duration_min: meeting.duration_min,
            kind: meeting.kind,
            options: load(&self.options, meeting.id).await?,
            join_url,
            room_code,
            host_email: host.ok().flatten().unwrap_or_default(),
            invitees: invitees
                .into_iter()
                .map(|(email, user_id)| InviteeResp { email, user_id })
                .collect(),
            skipped,
            existing,
        })
    }

    /// Junta os pedidos e tira quem saiu da lista — pelos emails PEDIDOS, não
    /// pelos que se resolveram: quem ficou de fora (`skipped`) foi listado, e
    /// apagá-lo desmentia a resposta. Com a lista toda por resolver,
    /// desapareciam todos.
    async fn replace_invitees(
        &self,
        org_id: Uuid,
        meeting: &Meeting,
        wanted: &[InviteeReq],
    ) -> Result<Vec<SkippedInvitee>, DomainError> {
        let skipped = self.invite(org_id, meeting, wanted).await?;
        let emails = wanted.iter().filter_map(|i| usable_email(&i.email));
        let emails: Vec<String> = emails.collect();
        self.meetings.keep_only(meeting.id, &emails).await?;
        Ok(skipped)
    }
}

impl<R, O, P, L, A> IntegrationMeetings for IntegrationMeetingsService<R, O, P, L, A>
where
    R: IntegrationMeetingRepository,
    O: SessionOptionsRepository,
    P: OrgPeople,
    L: RoomLinks,
    A: AuditSink,
{
    async fn one(&self, org_id: Uuid, id: Uuid) -> Result<MeetingResp, DomainError> {
        let meeting = self.find(org_id, id).await?;
        self.answer(org_id, meeting, vec![], false).await
    }

    async fn change(
        &self,
        org_id: Uuid,
        id: Uuid,
        change: PatchMeetingReq,
    ) -> Result<MeetingResp, DomainError> {
        let current = self.find(org_id, id).await?;
        // Validar tudo antes de escrever o que quer que seja: um `400` não
        // deixa a reunião meio alterada.
        let next = Change {
            title: change.title,
            description: change.description,
            starts_at: change.starts_at,
            duration_min: change.duration_min,
        };
        let next = next.checked()?;
        ensure_invitee_count(change.invitees.as_ref().map_or(0, Vec::len))?;
        validate_patch(&change.options)?;
        apply(&self.options, id, &change.options).await?;
        let meeting = self.meetings.change(id, &next).await?;

        // O nome da sala segue o título: é o que vê quem entra.
        if let (Some(title), Some(code)) = (&next.title, &current.room_code) {
            let _ = self.meetings.rename_room(code, title).await;
        }
        let skipped = match &change.invitees {
            Some(wanted) => self.replace_invitees(org_id, &meeting, wanted).await?,
            None => vec![],
        };
        self.answer(org_id, meeting, skipped, false).await
    }

    async fn cancel(&self, org_id: Uuid, id: Uuid) -> Result<DeleteMeetingResp, DomainError> {
        let meeting = self.find(org_id, id).await?;
        self.meetings.delete(id).await?;
        let room_deleted = match &meeting.room_code {
            Some(code) => self.meetings.delete_room_without_recordings(code).await?,
            None => false,
        };
        let host = meeting.owner_id.to_string();
        let entry = AuditEntry::new(host, "meeting.deleted_via_api", "ok")
            .in_tenant(Some(org_id.to_string()))
            .with_detail("summary", meeting.title)
            .redacted();
        let _ = self.audit.record(&entry).await;
        Ok(DeleteMeetingResp {
            ok: true,
            room_deleted,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::scheduling::session_options::Options;
    use delonix_meet_facade::meeting_options::SessionOptionsPatch;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const OTHER_ORG: Uuid = Uuid::from_u128(2);
    const HOST: Uuid = Uuid::from_u128(3);
    const ANA: Uuid = Uuid::from_u128(4);
    const MEETING: Uuid = Uuid::from_u128(9);

    /// Uma reunião de `ORG`, com sala; o que se escreveu, por ordem.
    #[derive(Default)]
    struct Desk(Mutex<Vec<String>>);

    impl Desk {
        fn add(&self, what: impl Into<String>) {
            self.0.lock().unwrap().push(what.into());
        }
    }

    fn meeting() -> Meeting {
        Meeting {
            id: MEETING,
            owner_id: HOST,
            title: "antes".into(),
            starts_at: Utc::now(),
            duration_min: 30,
            kind: "video".into(),
            room_code: Some("abc".into()),
        }
    }

    #[async_trait::async_trait]
    impl IntegrationMeetingRepository for Desk {
        async fn find(&self, org: Uuid, id: Uuid) -> Result<Option<Meeting>, DomainError> {
            Ok((org == ORG && id == MEETING).then(meeting))
        }
        async fn external_ref(&self, _: Uuid) -> Result<Option<String>, DomainError> {
            Err(DomainError::internal("fora"))
        }
        async fn email_of(&self, _: Uuid) -> Result<Option<String>, DomainError> {
            Ok(Some("dono@x.ao".into()))
        }
        async fn invitees(&self, _: Uuid) -> Result<Vec<(String, Uuid)>, DomainError> {
            Ok(vec![])
        }
        async fn change(&self, _: Uuid, change: &Change) -> Result<Meeting, DomainError> {
            self.add("change");
            Ok(Meeting {
                title: change.title.clone().unwrap_or_default(),
                ..meeting()
            })
        }
        async fn rename_room(&self, _: &str, name: &str) -> Result<(), DomainError> {
            self.add(format!("room {name}"));
            Ok(())
        }
        async fn invite(&self, _: Uuid, user: Uuid) -> Result<(), DomainError> {
            assert_ne!(user, HOST);
            self.add("invite");
            Ok(())
        }
        async fn keep_only(&self, _: Uuid, emails: &[String]) -> Result<(), DomainError> {
            self.add(format!("keep {}", emails.join(" ")));
            Ok(())
        }
        async fn delete(&self, _: Uuid) -> Result<(), DomainError> {
            self.add("delete");
            Ok(())
        }
        async fn delete_room_without_recordings(&self, _: &str) -> Result<bool, DomainError> {
            Ok(false)
        }
    }

    #[async_trait::async_trait]
    impl SessionOptionsRepository for Desk {
        async fn load(&self, _: Uuid) -> Result<Option<Options>, DomainError> {
            Ok(Some(Options {
                format: "meeting".into(),
                waiting_room: false,
                auto_record: false,
                record_quality: "1080p".into(),
            }))
        }
        async fn room_is_e2ee(&self, _: Uuid) -> Result<bool, DomainError> {
            Ok(false)
        }
        async fn save(&self, _: Uuid, _: &Options) -> Result<(), DomainError> {
            Ok(())
        }
    }

    struct People;

    #[async_trait::async_trait]
    impl OrgPeople for People {
        async fn resolve(
            &self,
            _: Uuid,
            email: &str,
            _: Option<&str>,
        ) -> Result<Resolved, DomainError> {
            Ok(match email {
                "ana@x.ao" => Resolved::User(ANA),
                "dono@x.ao" => Resolved::User(HOST),
                _ => Resolved::ForeignOrg,
            })
        }
    }

    struct Links;

    #[async_trait::async_trait]
    impl RoomLinks for Links {
        async fn link(&self, _: Uuid, code: &str) -> String {
            format!("https://x.ao/{code}")
        }
    }

    type Service = IntegrationMeetingsService<Desk, Desk, People, Links, RecordingAuditSink>;

    fn service() -> Service {
        IntegrationMeetingsService {
            meetings: Desk::default(),
            options: Desk::default(),
            people: People,
            links: Links,
            audit: RecordingAuditSink::default(),
        }
    }

    fn patch(title: Option<&str>, invitees: Option<&[&str]>) -> PatchMeetingReq {
        PatchMeetingReq {
            title: title.map(Into::into),
            description: None,
            starts_at: None,
            duration_min: None,
            invitees: invitees.map(|list| {
                let person = |e: &&str| InviteeReq {
                    email: e.to_string(),
                    name: None,
                };
                list.iter().map(person).collect()
            }),
            options: SessionOptionsPatch::default(),
        }
    }

    #[tokio::test]
    async fn a_key_only_reaches_the_meetings_of_its_organisation() {
        let s = service();
        assert_eq!(
            s.one(ORG, MEETING).await.unwrap().join_url,
            "https://x.ao/abc"
        );
        let refused = [
            s.one(OTHER_ORG, MEETING).await.err(),
            s.change(OTHER_ORG, MEETING, patch(Some("x"), None))
                .await
                .err(),
            s.cancel(OTHER_ORG, MEETING).await.err(),
        ];
        for e in refused {
            assert_eq!(e.unwrap().code, "not_found");
        }
        assert!(s.meetings.0.lock().unwrap().is_empty());
        assert!(!s.cancel(ORG, MEETING).await.unwrap().room_deleted);
        assert_eq!(s.audit.entries()[0].tenant, Some(ORG.to_string()));
    }

    #[tokio::test]
    async fn a_refused_change_writes_nothing() {
        let s = service();
        let mut bad = patch(Some("novo"), None);
        bad.options.format = Some("inventado".into());
        let mut long = patch(None, None);
        long.duration_min = Some(1441);
        let crowd = patch(None, Some(&["a@x.ao"; 201]));
        for refused in [patch(Some("  "), None), bad, long, crowd] {
            assert!(s.change(ORG, MEETING, refused).await.is_err());
        }
        assert!(s.meetings.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn who_was_listed_but_not_added_is_skipped_and_not_removed() {
        let s = service();
        let list = ["ana@x.ao", "dono@x.ao", "Rui@Fora.ao"];
        let changed = s.change(ORG, MEETING, patch(Some(" novo "), Some(&list)));
        let changed = changed.await.unwrap();
        assert_eq!(changed.title, "novo");
        assert_eq!(changed.skipped[0].email, "rui@fora.ao");
        assert_eq!(changed.skipped.len(), 1);
        let kept = "keep ana@x.ao dono@x.ao rui@fora.ao";
        let written = s.meetings.0.lock().unwrap();
        assert_eq!(*written, ["change", "room novo", "invite", kept]);
    }
}
