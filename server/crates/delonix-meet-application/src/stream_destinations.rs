//! Casos de uso dos destinos de emissão de uma organização.

use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::{
    content::stream_destination::{
        self as rules, Change, Cursor, Destination, DestinationRepository, DestinationVault, Kind,
        NewDestination, SealedKey,
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::{
    stream_destinations::{
        CreateStreamDestinationReq, RotateKeyReq, StreamDestination, StreamDestinationPage,
        StreamDestinationWithKey, StreamDestinations, UpdateStreamDestinationReq,
    },
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink, IdGenerator};
use uuid::Uuid;

pub struct StreamDestinationsService<R, V, I, A> {
    pub destinations: R,
    pub vault: V,
    pub ids: I,
    pub audit: A,
}

fn to_dto(d: Destination) -> StreamDestination {
    StreamDestination {
        id: d.id,
        org_id: d.org_id,
        kind: d.kind,
        label: d.label,
        url: d.url,
        key_prefix: d.key_prefix,
        has_key: d.has_key,
        state: d.state,
        created_by: d.created_by,
        created_at: d.created_at,
        updated_at: d.updated_at,
    }
}

impl<R, V: DestinationVault, I, A: AuditSink> StreamDestinationsService<R, V, I, A> {
    fn seal(&self, id: Uuid, key: &str) -> Result<SealedKey, DomainError> {
        rules::validate_key(key)?;
        Ok(SealedKey {
            sealed: self.vault.seal(id, key)?,
            prefix: rules::key_prefix(key),
        })
    }

    async fn checked_url(&self, url: &str) -> Result<String, DomainError> {
        let url = rules::validate_url(url)?;
        self.vault.ensure_reachable(&url).await?;
        Ok(url)
    }

    async fn record(&self, caller: &Caller, operation: &str, summary: String) {
        let entry = AuditEntry::new(caller.user_id().to_string(), operation, "ok")
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R, V, I, A> StreamDestinations for StreamDestinationsService<R, V, I, A>
where
    R: DestinationRepository,
    V: DestinationVault,
    I: IdGenerator,
    A: AuditSink,
{
    async fn list(
        &self,
        caller: &Caller,
        page: PageRequest,
    ) -> Result<StreamDestinationPage, DomainError> {
        let size = page.size();
        let after: Option<Cursor> = page.cursor()?;
        let limit = i64::from(size) + 1;
        let rows = self
            .destinations
            .list(caller.org_id(), after.as_ref(), limit);
        let page = Page::from_overfetch(rows.await?, size, |d: &Destination| Cursor {
            at: d.created_at,
            id: d.id,
        });
        Ok(StreamDestinationPage {
            items: page.items.into_iter().map(to_dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn one(&self, caller: &Caller, id: Uuid) -> Result<StreamDestination, DomainError> {
        let found = self.destinations.find(caller.org_id(), id).await?;
        found.map(to_dto).ok_or_else(not_found)
    }

    async fn create(
        &self,
        caller: &Caller,
        request: CreateStreamDestinationReq,
    ) -> Result<StreamDestinationWithKey, DomainError> {
        let kind = Kind::parse(&request.kind)?;
        let label = rules::validate_label(&request.label)?;
        let url = self.checked_url(&request.url).await?;
        let stream_key = request.stream_key.filter(|k| !k.is_empty());
        let id = Uuid::from_bytes(self.ids.new_id().0);
        let key = match &stream_key {
            Some(key) => self.seal(id, key)?,
            None => SealedKey::default(),
        };
        let new = NewDestination {
            id,
            org_id: caller.org_id(),
            kind,
            label,
            url,
            key,
            created_by: caller.user_id(),
        };
        let made = self.destinations.insert(&new).await?;
        self.record(caller, "stream_destination.created", new.label)
            .await;
        Ok(StreamDestinationWithKey {
            destination: to_dto(made),
            stream_key,
        })
    }

    async fn change(
        &self,
        caller: &Caller,
        id: Uuid,
        change: UpdateStreamDestinationReq,
    ) -> Result<StreamDestination, DomainError> {
        let label = change.label.as_deref().map(rules::validate_label);
        let label = label.transpose()?;
        let url = match &change.url {
            Some(url) => Some(self.checked_url(url).await?),
            None => None,
        };
        if let Some(state) = &change.state {
            rules::validate_state(state)?;
        }
        let change = Change {
            label,
            url,
            state: change.state,
        };
        let changed = self.destinations.change(caller.org_id(), id, &change);
        let changed = changed.await?.ok_or_else(not_found)?;
        self.record(caller, "stream_destination.updated", id.to_string())
            .await;
        Ok(to_dto(changed))
    }

    async fn rotate_key(
        &self,
        caller: &Caller,
        id: Uuid,
        request: RotateKeyReq,
    ) -> Result<StreamDestinationWithKey, DomainError> {
        if request.stream_key.is_empty() {
            return Err(DomainError::invalid(
                "stream_destination.invalid_key",
                "a chave nova não pode ser vazia",
            )
            .with_field("stream_key", "obrigatória"));
        }
        let key = self.seal(id, &request.stream_key)?;
        let rotated = self.destinations.replace_key(caller.org_id(), id, &key);
        let rotated = rotated.await?.ok_or_else(not_found)?;
        self.record(caller, "stream_destination.key_rotated", id.to_string())
            .await;
        Ok(StreamDestinationWithKey {
            destination: to_dto(rotated),
            stream_key: Some(request.stream_key),
        })
    }

    async fn delete(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError> {
        if !self.destinations.delete(caller.org_id(), id).await? {
            return Err(not_found());
        }
        self.record(caller, "stream_destination.deleted", id.to_string())
            .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::content::stream_destination::Ready;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(7);
    const NEW: Uuid = Uuid::from_u128(9);

    struct OneId;
    impl IdGenerator for OneId {
        fn new_id(&self) -> seiva_core::ports::Id {
            seiva_core::ports::Id(*NEW.as_bytes())
        }
    }

    /// Guarda no máximo um destino; `cipher` diz se há chaves de cifra.
    struct Shelf {
        cipher: bool,
        saved: Mutex<Option<NewDestination>>,
    }

    fn view(n: &NewDestination) -> Destination {
        Destination {
            id: n.id,
            org_id: n.org_id,
            kind: n.kind.as_str().into(),
            label: n.label.clone(),
            url: n.url.clone(),
            key_prefix: n.key.prefix.clone(),
            has_key: !n.key.sealed.is_empty(),
            state: "ready".into(),
            created_by: n.created_by,
            created_at: Default::default(),
            updated_at: Default::default(),
        }
    }

    impl Shelf {
        fn mine(&self, org: Uuid, id: Uuid) -> Option<Destination> {
            let saved = self.saved.lock().unwrap();
            let mine = saved.as_ref().filter(|n| n.org_id == org && n.id == id);
            mine.map(view)
        }
    }

    #[async_trait::async_trait]
    impl DestinationRepository for &Shelf {
        async fn list(
            &self,
            _: Uuid,
            _: Option<&Cursor>,
            _: i64,
        ) -> Result<Vec<Destination>, DomainError> {
            Ok(self.saved.lock().unwrap().iter().map(view).collect())
        }
        async fn find(&self, org: Uuid, id: Uuid) -> Result<Option<Destination>, DomainError> {
            Ok(self.mine(org, id))
        }
        async fn insert(&self, new: &NewDestination) -> Result<Destination, DomainError> {
            *self.saved.lock().unwrap() = Some(new.clone());
            Ok(view(new))
        }
        async fn change(
            &self,
            org: Uuid,
            id: Uuid,
            _: &Change,
        ) -> Result<Option<Destination>, DomainError> {
            Ok(self.mine(org, id))
        }
        async fn replace_key(
            &self,
            org: Uuid,
            id: Uuid,
            _: &SealedKey,
        ) -> Result<Option<Destination>, DomainError> {
            Ok(self.mine(org, id))
        }
        async fn delete(&self, org: Uuid, id: Uuid) -> Result<bool, DomainError> {
            Ok(self.mine(org, id).is_some())
        }
        async fn ready(&self, _: Uuid, _: &[Uuid]) -> Result<Vec<Ready>, DomainError> {
            Ok(vec![])
        }
    }

    #[async_trait::async_trait]
    impl DestinationVault for &Shelf {
        async fn ensure_reachable(&self, url: &str) -> Result<(), DomainError> {
            match url.contains("10.0.0.") {
                true => Err(DomainError::invalid("net.blocked", "interno")),
                false => Ok(()),
            }
        }
        fn seal(&self, id: Uuid, key: &str) -> Result<String, DomainError> {
            match self.cipher {
                true => Ok(format!("{id}|{}", key.len())),
                false => Err(DomainError::precondition("no_cipher", "")),
            }
        }
    }

    fn shelf(cipher: bool) -> Shelf {
        Shelf {
            cipher,
            saved: Mutex::default(),
        }
    }

    fn service(s: &Shelf) -> StreamDestinationsService<&Shelf, &Shelf, OneId, RecordingAuditSink> {
        StreamDestinationsService {
            destinations: s,
            vault: s,
            ids: OneId,
            audit: RecordingAuditSink::default(),
        }
    }

    fn request(url: &str, key: Option<&str>) -> CreateStreamDestinationReq {
        CreateStreamDestinationReq {
            kind: "rtmp".into(),
            label: "Canal".into(),
            url: url.into(),
            stream_key: key.map(Into::into),
        }
    }

    fn admin(org: Uuid) -> Caller {
        Caller::verified(Uuid::from_u128(1), org)
    }

    #[tokio::test]
    async fn a_key_is_stored_sealed_to_its_destination_or_not_at_all() {
        let url = "rtmp://live.example/app";
        let s = shelf(true);
        let made = service(&s)
            .create(&admin(ORG), request(url, Some("live-123")))
            .await;
        assert_eq!(made.unwrap().stream_key.as_deref(), Some("live-123"));
        let sealed = s.saved.lock().unwrap().clone().unwrap().key.sealed;
        assert_eq!(sealed, format!("{NEW}|8"));

        let s = shelf(false);
        let refused = service(&s)
            .create(&admin(ORG), request(url, Some("live-123")))
            .await;
        assert_eq!(refused.err().unwrap().code, "no_cipher");
        assert!(s.saved.lock().unwrap().is_none());
        let keyless = service(&s)
            .create(&admin(ORG), request(url, Some("")))
            .await;
        assert!(!keyless.unwrap().destination.has_key);
    }

    #[tokio::test]
    async fn an_internal_address_is_refused_when_creating_and_when_changing() {
        let s = shelf(true);
        let svc = service(&s);
        let inside = "rtmp://10.0.0.5/live";
        let made = svc.create(&admin(ORG), request(inside, None)).await;
        assert_eq!(made.err().unwrap().code, "net.blocked");
        let change = UpdateStreamDestinationReq {
            url: Some(inside.into()),
            ..Default::default()
        };
        let changed = svc.change(&admin(ORG), NEW, change).await;
        assert_eq!(changed.unwrap_err().code, "net.blocked");
        assert!(svc.audit.entries().is_empty());
    }

    #[tokio::test]
    async fn another_org_finds_nothing_and_leaves_no_trace() {
        let s = shelf(true);
        let made = request("rtmp://live.example/a", None);
        service(&s).create(&admin(ORG), made).await.unwrap();
        let svc = service(&s);
        let other = admin(Uuid::from_u128(8));
        let key = RotateKeyReq {
            stream_key: "roubada".into(),
        };
        assert_eq!(svc.one(&other, NEW).await.unwrap_err().code, "not_found");
        assert!(svc.rotate_key(&other, NEW, key).await.is_err());
        assert!(svc.delete(&other, NEW).await.is_err());
        assert!(svc.audit.entries().is_empty());
        svc.delete(&admin(ORG), NEW).await.unwrap();
        assert_eq!(svc.audit.entries()[0].tenant, Some(ORG.to_string()));
    }
}
