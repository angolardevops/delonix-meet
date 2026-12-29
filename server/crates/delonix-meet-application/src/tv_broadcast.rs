//! Casos de uso das emissões de um canal de TV.

use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::{
    content::tv_broadcast::{Broadcast, BroadcastRepository, ChannelRef, Cursor},
    identity::own_account::not_found,
};
use delonix_meet_facade::{
    tv_broadcast::{TvBroadcast, TvBroadcastPage, TvBroadcasts},
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink, IdGenerator};
use uuid::Uuid;

pub struct TvBroadcastService<R, I, A> {
    pub broadcasts: R,
    pub ids: I,
    pub audit: A,
}

fn to_dto(b: Broadcast) -> TvBroadcast {
    TvBroadcast {
        id: b.id,
        org_id: b.org_id,
        channel_id: b.channel_id,
        desired_state: b.desired_state,
        state: b.state,
        failure_reason: b.failure_reason,
        requested_by: b.requested_by,
        requested_at: b.requested_at,
        started_at: b.started_at,
        ended_at: b.ended_at,
    }
}

fn channel_of(caller: &Caller, id: Uuid) -> ChannelRef {
    ChannelRef {
        org_id: caller.org_id(),
        id,
    }
}

impl<R: BroadcastRepository, I: IdGenerator, A: AuditSink> TvBroadcastService<R, I, A> {
    /// O canal desta organização; o de outra responde como se não existisse.
    async fn channel(&self, caller: &Caller, id: Uuid) -> Result<ChannelRef, DomainError> {
        let channel = channel_of(caller, id);
        match self.broadcasts.channel_exists(channel).await? {
            true => Ok(channel),
            false => Err(not_found()),
        }
    }

    async fn record(&self, caller: &Caller, operation: &str, b: &Broadcast) {
        let summary = format!("{} (canal {})", b.id, b.channel_id);
        let entry = AuditEntry::new(caller.user_id().to_string(), operation, b.id.to_string())
            .in_tenant(Some(b.org_id.to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R, I, A> TvBroadcasts for TvBroadcastService<R, I, A>
where
    R: BroadcastRepository,
    I: IdGenerator,
    A: AuditSink,
{
    async fn request_live(
        &self,
        caller: &Caller,
        channel_id: Uuid,
    ) -> Result<TvBroadcast, DomainError> {
        let channel = self.channel(caller, channel_id).await?;
        let id = Uuid::from_bytes(self.ids.new_id().0);
        let requested = self.broadcasts.request(channel, id, caller.user_id());
        let requested = requested.await?.ok_or_else(|| {
            DomainError::conflict(
                "tv.broadcast.already_active",
                "este canal já tem uma emissão por terminar — pare-a antes de pedir outra",
            )
        })?;
        self.record(caller, "tv.broadcast.requested", &requested)
            .await;
        Ok(to_dto(requested))
    }

    async fn list(
        &self,
        caller: &Caller,
        channel_id: Uuid,
        page: PageRequest,
    ) -> Result<TvBroadcastPage, DomainError> {
        let channel = self.channel(caller, channel_id).await?;
        let size = page.size();
        let after: Option<Cursor> = page.cursor()?;
        let limit = i64::from(size) + 1;
        let rows = self.broadcasts.list(channel, after.as_ref(), limit).await?;
        let page = Page::from_overfetch(rows, size, |b: &Broadcast| Cursor {
            at: b.requested_at,
            id: b.id,
        });
        Ok(TvBroadcastPage {
            items: page.items.into_iter().map(to_dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn get(
        &self,
        caller: &Caller,
        channel_id: Uuid,
        id: Uuid,
    ) -> Result<TvBroadcast, DomainError> {
        let found = self.broadcasts.get(channel_of(caller, channel_id), id);
        found.await?.map(to_dto).ok_or_else(not_found)
    }

    async fn request_stop(
        &self,
        caller: &Caller,
        channel_id: Uuid,
        id: Uuid,
    ) -> Result<TvBroadcast, DomainError> {
        let stopped = self.broadcasts.stop(channel_of(caller, channel_id), id);
        let Some(stopped) = stopped.await? else {
            return self.get(caller, channel_id, id).await;
        };
        self.record(caller, "tv.broadcast.stop_requested", &stopped)
            .await;
        Ok(to_dto(stopped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use seiva_core::{ports::Id, testing::RecordingAuditSink};
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const CHANNEL: Uuid = Uuid::from_u128(2);

    #[derive(Default)]
    struct Air(Mutex<Vec<Broadcast>>);

    impl Air {
        fn find(&self, channel: ChannelRef, id: Uuid) -> Option<Broadcast> {
            let all = self.0.lock().unwrap();
            let mut mine = all.iter().filter(|b| b.org_id == channel.org_id);
            mine.find(|b| b.id == id).cloned()
        }
    }

    #[async_trait::async_trait]
    impl BroadcastRepository for &Air {
        async fn channel_exists(&self, channel: ChannelRef) -> Result<bool, DomainError> {
            Ok(channel
                == ChannelRef {
                    org_id: ORG,
                    id: CHANNEL,
                })
        }
        async fn request(
            &self,
            channel: ChannelRef,
            id: Uuid,
            requested_by: Uuid,
        ) -> Result<Option<Broadcast>, DomainError> {
            let mut all = self.0.lock().unwrap();
            if all.iter().any(|b| b.ended_at.is_none()) {
                return Ok(None);
            }
            all.push(Broadcast {
                id,
                org_id: channel.org_id,
                channel_id: channel.id,
                desired_state: "live".into(),
                state: "requested".into(),
                failure_reason: None,
                requested_by,
                requested_at: Utc::now(),
                started_at: None,
                ended_at: None,
            });
            Ok(all.last().cloned())
        }
        async fn list(
            &self,
            _: ChannelRef,
            _: Option<&Cursor>,
            _: i64,
        ) -> Result<Vec<Broadcast>, DomainError> {
            Ok(self.0.lock().unwrap().clone())
        }
        async fn get(&self, c: ChannelRef, id: Uuid) -> Result<Option<Broadcast>, DomainError> {
            Ok(self.find(c, id))
        }
        async fn stop(&self, c: ChannelRef, id: Uuid) -> Result<Option<Broadcast>, DomainError> {
            let live = self.find(c, id).filter(|b| b.ended_at.is_none());
            if live.is_some() {
                let mut all = self.0.lock().unwrap();
                all.iter_mut().for_each(|b| b.ended_at = Some(Utc::now()));
            }
            Ok(live)
        }
    }

    struct Ids;

    impl IdGenerator for Ids {
        fn new_id(&self) -> Id {
            Id([9; 16])
        }
    }

    fn service(air: &Air) -> TvBroadcastService<&Air, Ids, RecordingAuditSink> {
        TvBroadcastService {
            broadcasts: air,
            ids: Ids,
            audit: RecordingAuditSink::default(),
        }
    }

    fn from(org: Uuid) -> Caller {
        Caller::verified(Uuid::from_u128(7), org)
    }

    #[tokio::test]
    async fn one_broadcast_at_a_time_and_stopping_twice_is_harmless() {
        let air = Air::default();
        let svc = service(&air);
        let made = svc.request_live(&from(ORG), CHANNEL).await.unwrap();
        assert_eq!(made.state, "requested");
        let second = svc.request_live(&from(ORG), CHANNEL).await.unwrap_err();
        assert_eq!(second.code, "tv.broadcast.already_active");
        for _ in 0..2 {
            let stop = svc.request_stop(&from(ORG), CHANNEL, made.id).await;
            assert_eq!(stop.unwrap().id, made.id);
        }
        let trail: Vec<_> = svc.audit.entries();
        let trail: Vec<_> = trail.iter().map(|e| e.operation.as_str()).collect();
        assert_eq!(
            trail,
            ["tv.broadcast.requested", "tv.broadcast.stop_requested"]
        );
    }

    #[tokio::test]
    async fn another_org_finds_nothing() {
        let air = Air::default();
        let svc = service(&air);
        let made = svc.request_live(&from(ORG), CHANNEL).await.unwrap();
        let stranger = from(Uuid::from_u128(66));
        assert!(svc.request_live(&stranger, CHANNEL).await.is_err());
        let page = PageRequest::default();
        assert!(svc.list(&stranger, CHANNEL, page).await.is_err());
        assert!(svc.get(&stranger, CHANNEL, made.id).await.is_err());
        let stop = svc.request_stop(&stranger, CHANNEL, made.id).await;
        assert!(stop.is_err());
        assert!(svc.get(&from(ORG), CHANNEL, made.id).await.is_ok());
    }
}
