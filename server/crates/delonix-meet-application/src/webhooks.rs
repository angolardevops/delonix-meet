//! Casos de uso dos webhooks de uma organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::{
    identity::own_account::not_found,
    integration::{
        webhook_delivery::DeliveryStatus,
        webhooks::{
            self as rules, Attempt, Closing, DeliveryDispatcher, DeliveryFilter, DeliveryLog,
            Destination, DestinationGuard, SecretSealer, WebhookRepository,
        },
    },
};
use delonix_meet_facade::{
    webhooks::{
        DeliveryListQuery, Webhook, WebhookDelivery, WebhookDeliveryDetail, WebhookDeliveryPage,
        WebhookReq, Webhooks,
    },
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub struct WebhookService<R, G, S, D, A> {
    pub webhooks: R,
    pub guard: G,
    pub secrets: S,
    pub sender: D,
    pub audit: A,
}

/// O envio, fora do pedido de quem o causou.
pub struct DeliverySender<L, H> {
    pub log: L,
    pub destination: H,
}

impl<L: DeliveryLog, H: Destination> DeliverySender<L, H> {
    /// Envia uma tentativa já gravada e regista como correu. Se o registo
    /// falhar, ela fica `pending` e o varredor volta a agendá-la.
    pub async fn send(&self, attempt: &Attempt) -> Result<(), DomainError> {
        let started = std::time::Instant::now();
        let outcome = self.destination.post(attempt).await;
        let elapsed = i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
        let closing = Closing::of(&outcome, elapsed, attempt.number);
        self.log.close(attempt.delivery_id, &closing).await
    }

    /// Repete o que já venceu. O envio vem depois de reclamar, para não segurar
    /// linhas da base durante HTTP. Devolve quantas enviou e os erros de registo.
    pub async fn retry_due(&self) -> Result<(usize, Vec<DomainError>), DomainError> {
        let due = self.log.claim_due().await?;
        let sent = futures_util::future::join_all(due.iter().map(|a| self.send(a))).await;
        let errors = sent.into_iter().filter_map(Result::err).collect();
        Ok((due.len(), errors))
    }
}

#[derive(Serialize, Deserialize)]
struct DeliveryCursor {
    at: DateTime<Utc>,
    id: Uuid,
}

fn webhook_dto(w: rules::Webhook) -> Webhook {
    Webhook {
        id: w.id,
        org_id: w.org_id,
        kind: w.kind,
        url: w.url,
        events: w.events,
        active: w.active,
    }
}

fn delivery_dto(d: rules::Delivery) -> WebhookDelivery {
    WebhookDelivery {
        id: d.id,
        org_id: d.org_id,
        webhook_id: d.webhook_id,
        event: d.event,
        event_id: d.event_id,
        attempt: d.attempt,
        status: d.status,
        response_status: d.response_status,
        response_ms: d.response_ms,
        error: d.error,
        created_at: d.created_at,
        delivered_at: d.delivered_at,
        redelivery_of: d.redelivery_of,
        next_retry_at: d.next_retry_at,
    }
}

impl<R, G, S, D, A> WebhookService<R, G, S, D, A>
where
    R: WebhookRepository,
    A: AuditSink,
{
    async fn find(&self, caller: &Caller, id: Uuid) -> Result<rules::Webhook, DomainError> {
        let found = self.webhooks.find(caller.org_id(), id).await?;
        found.ok_or_else(not_found)
    }

    async fn record(&self, caller: &Caller, action: &str, summary: String) {
        let entry = AuditEntry::new(caller.user_id().to_string(), action, "ok")
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R, G, S, D, A> Webhooks for WebhookService<R, G, S, D, A>
where
    R: WebhookRepository,
    G: DestinationGuard,
    S: SecretSealer,
    D: DeliveryDispatcher,
    A: AuditSink,
{
    async fn list(&self, caller: &Caller) -> Result<Vec<Webhook>, DomainError> {
        let all = self.webhooks.list(caller.org_id()).await?;
        Ok(all.into_iter().map(webhook_dto).collect())
    }

    async fn create(&self, caller: &Caller, req: WebhookReq) -> Result<Webhook, DomainError> {
        rules::ensure_kind(&req.kind)?;
        self.guard.check(&req.url).await?;
        let events = req.events.unwrap_or_else(|| rules::DEFAULT_EVENTS.into());
        rules::ensure_events(&events)?;
        // O id nasce aqui: o segredo cifra-se ligado a ESTA linha.
        let id = Uuid::new_v4();
        let stored_secret = match req.secret.is_empty() {
            true => String::new(),
            false => self.secrets.seal(id, &req.secret)?,
        };
        let webhook = rules::Webhook {
            id,
            org_id: caller.org_id(),
            kind: req.kind,
            url: req.url,
            stored_secret,
            events,
            active: true,
        };
        let saved = self.webhooks.add(webhook, caller.user_id()).await?;
        self.record(caller, "webhook.created", saved.url.clone())
            .await;
        Ok(webhook_dto(saved))
    }

    async fn one(&self, caller: &Caller, id: Uuid) -> Result<Webhook, DomainError> {
        self.find(caller, id).await.map(webhook_dto)
    }

    async fn delete(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError> {
        if !self.webhooks.delete(caller.org_id(), id).await? {
            return Err(not_found());
        }
        self.record(caller, "webhook.deleted", id.to_string()).await;
        Ok(())
    }

    async fn deliveries(
        &self,
        caller: &Caller,
        id: Uuid,
        query: DeliveryListQuery,
    ) -> Result<WebhookDeliveryPage, DomainError> {
        let status = query.status.as_deref().map(DeliveryStatus::parse);
        let status = status.transpose()?;
        let page = PageRequest {
            page_size: query.page_size,
            page_token: query.page_token,
        };
        let after: Option<DeliveryCursor> = page.cursor()?;
        let size = page.size();
        self.find(caller, id).await?;
        let filter = DeliveryFilter {
            status,
            after: after.map(|c| (c.at, c.id)),
            limit: i64::from(size) + 1,
        };
        let rows = self
            .webhooks
            .deliveries(caller.org_id(), id, &filter)
            .await?;
        let page = Page::from_overfetch(rows, size, |d| DeliveryCursor {
            at: d.created_at,
            id: d.id,
        });
        Ok(WebhookDeliveryPage {
            items: page.items.into_iter().map(delivery_dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn delivery(
        &self,
        caller: &Caller,
        id: Uuid,
        delivery_id: Uuid,
    ) -> Result<WebhookDeliveryDetail, DomainError> {
        let found = self.webhooks.delivery(caller.org_id(), id, delivery_id);
        let (delivery, payload) = found.await?.ok_or_else(not_found)?;
        Ok(WebhookDeliveryDetail {
            delivery: delivery_dto(delivery),
            payload,
        })
    }

    async fn redeliver(
        &self,
        caller: &Caller,
        id: Uuid,
        delivery_id: Uuid,
    ) -> Result<WebhookDelivery, DomainError> {
        let webhook = self.find(caller, id).await?;
        let found = self.webhooks.delivery(caller.org_id(), id, delivery_id);
        let (original, payload) = found.await?.ok_or_else(not_found)?;
        webhook.ensure_active()?;
        // O URL de AGORA tem de passar a guarda. O envio volta a validá-lo,
        // contra DNS-rebinding.
        self.guard.check(&webhook.url).await?;
        let next = self.webhooks.requeue(&original).await?;
        self.record(caller, "webhook.redelivered", delivery_id.to_string())
            .await;
        self.sender.dispatch(rules::Attempt {
            webhook,
            event: next.event.clone(),
            payload,
            delivery_id: next.id,
            event_id: next.event_id,
            number: next.attempt,
        });
        Ok(delivery_dto(next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const OTHER_ORG: Uuid = Uuid::from_u128(2);
    const ADMIN: Uuid = Uuid::from_u128(3);
    const HOOK: Uuid = Uuid::from_u128(4);
    const SENT: Uuid = Uuid::from_u128(5);

    fn hook() -> rules::Webhook {
        rules::Webhook {
            id: HOOK,
            org_id: ORG,
            kind: "generic".into(),
            url: "https://x.ao/hook".into(),
            stored_secret: "cifrado".into(),
            events: "meeting.created".into(),
            active: true,
        }
    }

    fn sent(id: Uuid, attempt: i32) -> rules::Delivery {
        rules::Delivery {
            id,
            org_id: ORG,
            webhook_id: HOOK,
            event: "meeting.created".into(),
            event_id: Uuid::from_u128(77),
            attempt,
            status: "failed".into(),
            response_status: Some(500),
            response_ms: None,
            error: None,
            created_at: Utc::now(),
            delivered_at: None,
            redelivery_of: None,
            next_retry_at: None,
        }
    }

    /// Um webhook de `ORG` com três entregas; o que se fez, por ordem.
    struct Desk {
        active: bool,
        log: Mutex<Vec<String>>,
    }

    impl Desk {
        fn add_line(&self, what: impl Into<String>) {
            self.log.lock().unwrap().push(what.into());
        }
    }

    #[async_trait::async_trait]
    impl WebhookRepository for &Desk {
        async fn list(&self, org: Uuid) -> Result<Vec<rules::Webhook>, DomainError> {
            Ok(self.find(org, HOOK).await?.into_iter().collect())
        }
        async fn find(&self, org: Uuid, id: Uuid) -> Result<Option<rules::Webhook>, DomainError> {
            let active = self.active;
            Ok((org == ORG && id == HOOK).then(|| rules::Webhook { active, ..hook() }))
        }
        async fn add(&self, w: rules::Webhook, _: Uuid) -> Result<rules::Webhook, DomainError> {
            self.add_line(format!("add secret={} {}", w.stored_secret, w.events));
            Ok(w)
        }
        async fn delete(&self, org: Uuid, id: Uuid) -> Result<bool, DomainError> {
            Ok(org == ORG && id == HOOK)
        }
        async fn deliveries(
            &self,
            _: Uuid,
            _: Uuid,
            filter: &DeliveryFilter,
        ) -> Result<Vec<rules::Delivery>, DomainError> {
            let all = (10..13).map(|n| sent(Uuid::from_u128(n), 1));
            Ok(all.take(filter.limit as usize).collect())
        }
        async fn delivery(
            &self,
            org: Uuid,
            _: Uuid,
            id: Uuid,
        ) -> Result<Option<(rules::Delivery, serde_json::Value)>, DomainError> {
            Ok((org == ORG && id == SENT).then(|| (sent(SENT, 2), serde_json::json!({"a": 1}))))
        }
        async fn requeue(
            &self,
            original: &rules::Delivery,
        ) -> Result<rules::Delivery, DomainError> {
            self.add_line("requeue");
            Ok(sent(Uuid::from_u128(6), original.attempt + 1))
        }
    }

    #[async_trait::async_trait]
    impl DestinationGuard for &Desk {
        async fn check(&self, url: &str) -> Result<(), DomainError> {
            match url.contains("127.0.0.1") {
                true => Err(DomainError::invalid("invalid_argument", "interno")),
                false => Ok(()),
            }
        }
    }

    impl SecretSealer for &Desk {
        fn seal(&self, id: Uuid, secret: &str) -> Result<String, DomainError> {
            assert!(!id.is_nil());
            Ok(format!("<{}>", secret.len()))
        }
    }

    impl DeliveryDispatcher for &Desk {
        fn dispatch(&self, next: rules::Attempt) {
            self.add_line(format!("send #{} {}", next.number, next.payload));
        }
    }

    fn desk(active: bool) -> Desk {
        Desk {
            active,
            log: Mutex::default(),
        }
    }

    type Service<'a> = WebhookService<&'a Desk, &'a Desk, &'a Desk, &'a Desk, RecordingAuditSink>;

    fn service(d: &Desk) -> Service<'_> {
        WebhookService {
            webhooks: d,
            guard: d,
            secrets: d,
            sender: d,
            audit: RecordingAuditSink::default(),
        }
    }

    fn admin(org: Uuid) -> Caller {
        Caller::verified(ADMIN, org)
    }

    fn asked(url: &str, secret: &str, events: Option<&str>) -> WebhookReq {
        WebhookReq {
            kind: "generic".into(),
            url: url.into(),
            secret: secret.into(),
            events: events.map(Into::into),
        }
    }

    #[tokio::test]
    async fn a_secret_is_only_stored_sealed_and_never_returned() {
        let d = desk(true);
        let made = service(&d)
            .create(&admin(ORG), asked("https://x.ao/h", "segredo", None))
            .await
            .unwrap();
        assert!(!serde_json::to_string(&made).unwrap().contains("secret"));
        let line = d.log.lock().unwrap()[0].clone();
        assert!(line.starts_with("add secret=<7> ") && line.contains("meeting.mom_ready"));
    }

    #[tokio::test]
    async fn a_refused_webhook_is_not_stored() {
        let d = desk(true);
        let internal = asked("http://127.0.0.1/x", "", None);
        let typo = asked("https://x.ao/h", "", Some("meeting.stated"));
        for req in [internal, typo] {
            let e = service(&d).create(&admin(ORG), req).await.unwrap_err();
            assert_eq!(e.code, "invalid_argument");
        }
        assert!(d.log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn another_organization_finds_nothing() {
        let d = desk(true);
        let (s, other) = (service(&d), admin(OTHER_ORG));
        assert!(s.list(&other).await.unwrap().is_empty());
        let query = DeliveryListQuery {
            page_size: None,
            page_token: None,
            status: None,
        };
        let refused = [
            s.one(&other, HOOK).await.err(),
            s.delete(&other, HOOK).await.err(),
            s.deliveries(&other, HOOK, query).await.err(),
            s.delivery(&other, HOOK, SENT).await.err(),
            s.redeliver(&other, HOOK, SENT).await.err(),
        ];
        for e in refused {
            assert_eq!(e.unwrap().code, "not_found");
        }
        assert!(d.log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_redelivery_is_recorded_before_it_is_sent() {
        let d = desk(true);
        let next = service(&d)
            .redeliver(&admin(ORG), HOOK, SENT)
            .await
            .unwrap();
        assert_eq!(next.attempt, 3);
        assert_eq!(*d.log.lock().unwrap(), ["requeue", "send #3 {\"a\":1}"]);
    }

    #[tokio::test]
    async fn a_disabled_webhook_receives_no_redelivery() {
        let d = desk(false);
        let e = service(&d).redeliver(&admin(ORG), HOOK, SENT).await;
        assert_eq!(e.err().unwrap().code, "webhook.inactive");
        assert!(d.log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_full_page_says_there_is_more() {
        let d = desk(true);
        let mut query = DeliveryListQuery {
            page_size: Some(2),
            page_token: None,
            status: None,
        };
        let page = service(&d).deliveries(&admin(ORG), HOOK, query).await;
        let page = page.unwrap();
        assert_eq!(page.items.len(), 2);
        assert!(page.next_page_token.is_some());
        query = DeliveryListQuery {
            page_size: None,
            page_token: None,
            status: Some("perdida".into()),
        };
        let page = service(&d).deliveries(&admin(ORG), HOOK, query).await;
        assert!(page.is_err());
    }

    struct Queue(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl DeliveryLog for &Queue {
        async fn close(&self, id: Uuid, closing: &Closing) -> Result<(), DomainError> {
            let line = format!("{} {}", id.as_u128(), closing.status.as_str());
            self.0.lock().unwrap().push(line);
            Ok(())
        }
        async fn claim_due(&self) -> Result<Vec<Attempt>, DomainError> {
            Ok([1, 2]
                .map(|n| Attempt {
                    webhook: hook(),
                    event: "meeting.created".into(),
                    payload: serde_json::json!({}),
                    delivery_id: Uuid::from_u128(n),
                    event_id: Uuid::from_u128(77),
                    number: 2,
                })
                .into())
        }
    }

    /// O segundo destino está em baixo.
    #[async_trait::async_trait]
    impl Destination for &Queue {
        async fn post(&self, attempt: &Attempt) -> rules::Outcome {
            match attempt.delivery_id.as_u128() {
                1 => rules::Outcome::Http(200),
                _ => rules::Outcome::Transport("recusada".into()),
            }
        }
    }

    #[tokio::test]
    async fn one_dead_destination_does_not_stop_the_others() {
        let q = Queue(Mutex::default());
        let sender = DeliverySender {
            log: &q,
            destination: &q,
        };
        let (sent, errors) = sender.retry_due().await.unwrap();
        assert_eq!((sent, errors.len()), (2, 0));
        let mut lines = q.0.lock().unwrap().clone();
        lines.sort();
        assert_eq!(lines, ["1 succeeded", "2 failed"]);
    }
}
