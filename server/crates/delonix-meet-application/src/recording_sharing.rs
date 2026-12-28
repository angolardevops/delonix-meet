//! Casos de uso de mostrar uma gravação a outrem.

use delonix_meet_core::{crypto::random_hex, DomainError};
use delonix_meet_domain::{
    content::recording_sharing::{
        ensure_someone_else, LinkPasswords, NewLink, Person, PublicLink, SharingRepository,
        ShowingGate,
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::recording_sharing::{CreateLinkReq, ShareLink};
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::account_mail::record;

pub struct RecordingSharingService<G, R, P, A> {
    pub gate: G,
    pub repository: R,
    pub passwords: P,
    pub audit: A,
}

fn dto(l: PublicLink) -> ShareLink {
    ShareLink {
        id: l.id,
        recording_id: l.recording_id,
        token: l.token,
        expires_at: l.expires_at,
        created_at: l.created_at,
    }
}

impl<G, R, P, A> RecordingSharingService<G, R, P, A>
where
    G: ShowingGate,
    R: SharingRepository,
    P: LinkPasswords,
    A: AuditSink,
{
    pub async fn shared_with(&self, me: Uuid, recording: Uuid) -> Result<Vec<Person>, DomainError> {
        self.gate.showable(recording, me).await?;
        self.repository.shared_with(recording).await
    }

    /// A pessoa, e se a partilha é nova. O estado da gravação vê-se por último:
    /// primeiro o pedido está bem formado e o destino existe.
    pub async fn share(
        &self,
        me: Uuid,
        recording: Uuid,
        with: Uuid,
    ) -> Result<(Person, bool), DomainError> {
        let showable = self.gate.showable(recording, me).await?;
        ensure_someone_else(with, me)?;
        let person = self.repository.person(with).await?;
        let person = person.ok_or_else(not_found)?;
        showable.ensure_file()?;
        let new = self.repository.share(recording, with, me).await?;
        Ok((person, new))
    }

    pub async fn unshare(&self, me: Uuid, recording: Uuid, with: Uuid) -> Result<(), DomainError> {
        self.gate.showable(recording, me).await?;
        let removed = self.repository.unshare(recording, with).await?;
        removed.then_some(()).ok_or_else(not_found)
    }

    pub async fn link(&self, me: Uuid, recording: Uuid) -> Result<Option<ShareLink>, DomainError> {
        self.gate.showable(recording, me).await?;
        Ok(self.repository.link(recording).await?.map(dto))
    }

    pub async fn replace_link(
        &self,
        me: Uuid,
        recording: Uuid,
        request: &CreateLinkReq,
    ) -> Result<ShareLink, DomainError> {
        self.gate.showable(recording, me).await?.ensure_file()?;
        let password = request.password.as_deref().filter(|p| !p.is_empty());
        let new = NewLink {
            recording_id: recording,
            // 128 bits, em 32 caracteres: a forma dos links já emitidos.
            token: random_hex(16),
            password_hash: password.map(|p| self.passwords.hash(p)).transpose()?,
            expires_at: request.expires_at,
            created_by: me,
        };
        let link = self.repository.replace_link(&new).await?;
        self.note(me, "recording.link_created", recording).await;
        Ok(dto(link))
    }

    pub async fn revoke_link(&self, me: Uuid, recording: Uuid) -> Result<(), DomainError> {
        self.gate.showable(recording, me).await?;
        if !self.repository.revoke_link(recording).await? {
            return Err(not_found());
        }
        self.note(me, "recording.link_revoked", recording).await;
        Ok(())
    }

    async fn note(&self, me: Uuid, action: &str, recording: Uuid) {
        record(&self.audit, me, action, &recording.to_string()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::content::recording_sharing::Showable;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const OWNER: Uuid = Uuid::from_u128(1);
    const VIEWER: Uuid = Uuid::from_u128(2);
    const FRIEND: Uuid = Uuid::from_u128(3);
    const READY: Uuid = Uuid::from_u128(8);
    const COMPOSING: Uuid = Uuid::from_u128(9);

    #[derive(Default)]
    struct Shelf {
        shared: Mutex<Vec<Uuid>>,
        links: Mutex<Vec<NewLink>>,
    }

    fn person(id: Uuid) -> Person {
        Person {
            id,
            email: String::new(),
            username: "rui".into(),
            created_at: Utc::now(),
            locale: "pt".into(),
        }
    }

    fn public(l: &NewLink) -> PublicLink {
        PublicLink {
            id: Uuid::nil(),
            recording_id: l.recording_id,
            token: l.token.clone(),
            expires_at: l.expires_at,
            created_at: Utc::now(),
        }
    }

    #[async_trait::async_trait]
    impl ShowingGate for &Shelf {
        async fn showable(&self, id: Uuid, user: Uuid) -> Result<Showable, DomainError> {
            if user != OWNER {
                return Err(DomainError::forbidden("authz.missing_capability"));
            }
            let status = if id == READY { "ready" } else { "processing" };
            Ok(Showable {
                status: status.into(),
            })
        }
    }

    impl LinkPasswords for &Shelf {
        fn hash(&self, password: &str) -> Result<String, DomainError> {
            Ok(format!("hash:{password}"))
        }
    }

    #[async_trait::async_trait]
    impl SharingRepository for &Shelf {
        async fn person(&self, id: Uuid) -> Result<Option<Person>, DomainError> {
            Ok((id == FRIEND).then(|| person(id)))
        }
        async fn shared_with(&self, _: Uuid) -> Result<Vec<Person>, DomainError> {
            Ok(self
                .shared
                .lock()
                .unwrap()
                .iter()
                .copied()
                .map(person)
                .collect())
        }
        async fn share(&self, _: Uuid, with: Uuid, _: Uuid) -> Result<bool, DomainError> {
            let mut shared = self.shared.lock().unwrap();
            let new = !shared.contains(&with);
            if new {
                shared.push(with);
            }
            Ok(new)
        }
        async fn unshare(&self, _: Uuid, with: Uuid) -> Result<bool, DomainError> {
            let mut shared = self.shared.lock().unwrap();
            let before = shared.len();
            shared.retain(|u| *u != with);
            Ok(shared.len() < before)
        }
        async fn link(&self, _: Uuid) -> Result<Option<PublicLink>, DomainError> {
            Ok(self.links.lock().unwrap().last().map(public))
        }
        async fn replace_link(&self, new: &NewLink) -> Result<PublicLink, DomainError> {
            *self.links.lock().unwrap() = vec![new.clone()];
            Ok(public(new))
        }
        async fn revoke_link(&self, _: Uuid) -> Result<bool, DomainError> {
            Ok(self.links.lock().unwrap().pop().is_some())
        }
    }

    type Service<'a> = RecordingSharingService<&'a Shelf, &'a Shelf, &'a Shelf, RecordingAuditSink>;

    fn service(shelf: &Shelf) -> Service<'_> {
        RecordingSharingService {
            gate: shelf,
            repository: shelf,
            passwords: shelf,
            audit: RecordingAuditSink::default(),
        }
    }

    fn link(password: Option<&str>) -> CreateLinkReq {
        CreateLinkReq {
            password: password.map(Into::into),
            expires_at: None,
        }
    }

    #[tokio::test]
    async fn sharing_twice_is_the_same_share_and_never_with_oneself() {
        let shelf = Shelf::default();
        let s = service(&shelf);
        assert!(s.share(OWNER, READY, FRIEND).await.unwrap().1);
        assert!(!s.share(OWNER, READY, FRIEND).await.unwrap().1);
        assert_eq!(s.shared_with(OWNER, READY).await.unwrap().len(), 1);
        let code = |r: Result<(Person, bool), DomainError>| r.unwrap_err().code;
        assert_eq!(code(s.share(OWNER, READY, OWNER).await), "invalid_argument");
        let ghost = Uuid::from_u128(77);
        assert_eq!(code(s.share(OWNER, COMPOSING, ghost).await), "not_found");
        let composing = s.share(OWNER, COMPOSING, FRIEND).await;
        assert_eq!(code(composing), "recording.processing");
        s.unshare(OWNER, READY, FRIEND).await.unwrap();
        let again = s.unshare(OWNER, READY, FRIEND).await;
        assert_eq!(again.unwrap_err().code, "not_found");
    }

    #[tokio::test]
    async fn a_new_link_replaces_the_old_and_the_password_is_hashed() {
        let shelf = Shelf::default();
        let s = service(&shelf);
        let first = s.replace_link(OWNER, READY, &link(Some(""))).await.unwrap();
        assert_eq!(first.token.len(), 32);
        assert!(shelf.links.lock().unwrap()[0].password_hash.is_none());
        let second = s.replace_link(OWNER, READY, &link(Some("abc"))).await;
        assert_ne!(second.unwrap().token, first.token);
        let hash = shelf.links.lock().unwrap()[0].password_hash.clone();
        assert_eq!(hash.as_deref(), Some("hash:abc"));
        s.revoke_link(OWNER, READY).await.unwrap();
        assert_eq!(
            s.revoke_link(OWNER, READY).await.unwrap_err().code,
            "not_found"
        );
        assert_eq!(s.audit.entries().len(), 3);
    }

    #[tokio::test]
    async fn who_only_sees_it_changes_nothing() {
        let shelf = Shelf::default();
        let s = service(&shelf);
        assert!(s.share(VIEWER, READY, FRIEND).await.is_err());
        assert!(s.unshare(VIEWER, READY, FRIEND).await.is_err());
        assert!(s.shared_with(VIEWER, READY).await.is_err());
        assert!(s.link(VIEWER, READY).await.is_err());
        assert!(s.replace_link(VIEWER, READY, &link(None)).await.is_err());
        assert!(s.revoke_link(VIEWER, READY).await.is_err());
        assert!(shelf.links.lock().unwrap().is_empty() && s.audit.entries().is_empty());
        let composing = s.replace_link(OWNER, COMPOSING, &link(None)).await;
        assert_eq!(composing.err().unwrap().code, "recording.processing");
    }
}
