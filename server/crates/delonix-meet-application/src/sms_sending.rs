//! Casos de uso do envio de SMS: um só caminho para a fila.

use crate::sms_messages::message_dto;
use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::{
        ports::{SmsQueued, SmsSendRequest},
        sms_contacts::{normalize_msisdn, SmsSettingsRepository},
        sms_messages::{NewSms, SmsMessage, SmsMessageRepository},
        sms_sending::{
            contact_body, ensure_body, ensure_key, may_send, plan, recipient_phone, Operator,
            Planned, Purpose, Refusal, Role, SendQuota, SmsDirectory, SmsSendingRepository, Target,
        },
    },
};
use delonix_meet_facade::{
    sms_messages::{Message, SendReq, SmsSending},
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct SmsSendingService<M, S, D, Q, A> {
    pub messages: M,
    pub settings: S,
    pub directory: D,
    pub quota: Q,
    /// As operadoras a que esta instalação tem ligação.
    pub operators: Vec<Operator>,
    pub audit: A,
}

/// Quem, porquê e com que chave uma mensagem planeada entra na fila.
#[derive(Debug, Clone)]
pub struct Origin {
    pub org_id: Uuid,
    pub created_by: Uuid,
    pub purpose: Purpose,
    pub recipient_user_id: Option<Uuid>,
    pub meeting_id: Option<Uuid>,
    pub idempotency_key: Option<String>,
}

fn forbidden() -> DomainError {
    DomainError::forbidden("permission_denied").with_message("forbidden")
}

fn too_many() -> DomainError {
    DomainError::new(
        ErrorKind::ResourceExhausted,
        "rate_limited",
        "too many requests",
    )
}

fn queued(m: SmsMessage) -> SmsQueued {
    SmsQueued {
        message_id: m.id,
        status: m.status,
        route: m.route,
    }
}

impl<M, S, D, Q, A> SmsSendingService<M, S, D, Q, A>
where
    M: SmsMessageRepository + SmsSendingRepository,
    S: SmsSettingsRepository,
    D: SmsDirectory,
    Q: SendQuota,
    A: AuditSink,
{
    pub async fn plan(
        &self,
        org: Uuid,
        to_e164: &str,
        body: &str,
        route: &str,
    ) -> Result<Planned, DomainError> {
        let usb = self.messages.usb_device(org).await?;
        plan(to_e164, body, route, &self.operators, usb)
    }

    /// Põe na fila. `None` quando a chave de idempotência já existia.
    pub async fn enqueue(
        &self,
        origin: Origin,
        planned: Planned,
    ) -> Result<Option<SmsMessage>, DomainError> {
        let new = NewSms {
            org_id: origin.org_id,
            created_by: Some(origin.created_by),
            to: planned.to,
            body: planned.body,
            encoding: planned.encoding,
            segments: planned.segments,
            route: planned.route,
            operator: planned.operator.map(Operator::as_str),
            device_id: planned.device_id,
            idempotency_key: origin.idempotency_key,
            purpose: origin.purpose.as_str(),
            recipient_user_id: origin.recipient_user_id,
            meeting_id: origin.meeting_id,
        };
        self.messages.enqueue(&new).await
    }

    /// Gasta quota, põe na fila e deixa rasto. Tudo o que recusa já correu.
    async fn accept(&self, origin: Origin, planned: Planned) -> Result<SmsMessage, DomainError> {
        let (org, actor) = (origin.org_id, origin.created_by);
        if !self.quota.take(org, actor) {
            return Err(too_many());
        }
        let operation = match origin.purpose {
            Purpose::Contact => "sms.contact_queued",
            _ => "sms.queued",
        };
        let key = origin.idempotency_key.clone().unwrap_or_default();
        let message = match self.enqueue(origin, planned).await? {
            Some(m) => m,
            // Corrida entre dois pedidos com a mesma chave: ganhou o outro.
            None => {
                let won = self.messages.by_idempotency_key(org, &key).await?;
                won.ok_or_else(|| DomainError::internal("mensagem idempotente desaparecida"))?
            }
        };
        // O alvo é o id: o número é dado pessoal e a auditoria é imutável.
        let entry = AuditEntry::new(actor.to_string(), operation, org.to_string())
            .in_tenant(Some(org.to_string()))
            .with_detail("summary", message.id.to_string())
            .redacted();
        let _ = self.audit.record(&entry).await;
        Ok(message)
    }

    /// Número, corpo e destinatário de um pedido já autorizado.
    async fn address(
        &self,
        caller: &Caller,
        target: Target,
        body: &str,
    ) -> Result<(String, String, Purpose, Option<Uuid>), DomainError> {
        let user = match target {
            Target::Number(raw) => {
                let to = normalize_msisdn(&raw)?;
                return Ok((to, body.to_string(), Purpose::Direct, None));
            }
            Target::Contact(user) => user,
        };
        let found = self.directory.recipients(caller.org_id(), &[user]).await?;
        // Outra org, arquivado ou inexistente: não se confirma qual.
        let recipient = found.into_iter().next().ok_or_else(not_found)?;
        let phone = recipient_phone(&recipient, Purpose::Contact).map_err(Refusal::into_error)?;
        let sender = self.messages.sender_name(caller.user_id()).await?;
        let body = contact_body(&sender, body);
        Ok((phone.to_string(), body, Purpose::Contact, Some(user)))
    }

    /// Ordem: forma do pedido → permissão → idempotência → destinatário → corpo
    /// e rota → quota. Tudo o que recusa corre antes de gastar quota.
    async fn send(
        &self,
        caller: &Caller,
        role: Role,
        req: SendReq,
        key: Option<String>,
    ) -> Result<SmsMessage, DomainError> {
        let (org, me) = (caller.org_id(), caller.user_id());
        let target = Target::parse(req.to.as_deref(), req.user_id)?;
        ensure_body(&req.body)?;
        if !may_send(&target, role, self.settings.send_policy(org).await?) {
            return Err(forbidden());
        }
        ensure_key(key.as_deref())?;
        // Uma repetição com a mesma chave devolve a mesma mensagem. A chave é da
        // org: quem acerte na de OUTRA pessoa não lê a mensagem dela.
        if let Some(key) = key.as_deref() {
            if let Some(m) = self.messages.by_idempotency_key(org, key).await? {
                if role == Role::Member && m.created_by != Some(me) {
                    return Err(DomainError::conflict(
                        "conflict",
                        "sms.idempotency_key_in_use: a chave já foi usada por outra pessoa",
                    ));
                }
                return Ok(m);
            }
        }
        let (to, body, purpose, recipient) = self.address(caller, target, &req.body).await?;
        let planned = self.plan(org, &to, &body, &req.route).await?;
        let origin = Origin {
            org_id: org,
            created_by: me,
            purpose,
            recipient_user_id: recipient,
            meeting_id: None,
            idempotency_key: key,
        };
        self.accept(origin, planned).await
    }

    /// A mesma fila com a forma da porta `SmsGateways` da telefonia (ADR-0009).
    /// Quem chama já decidiu a autorização.
    pub async fn send_number(&self, req: &SmsSendRequest) -> Result<SmsQueued, DomainError> {
        let key = req.idempotency_key.as_deref();
        ensure_key(key)?;
        ensure_body(&req.body)?;
        if let Some(key) = key {
            if let Some(m) = self.messages.by_idempotency_key(req.org_id, key).await? {
                return Ok(queued(m));
            }
        }
        let to = normalize_msisdn(&req.to)?;
        let planned = self.plan(req.org_id, &to, &req.body, &req.route).await?;
        let origin = Origin {
            org_id: req.org_id,
            created_by: req.actor_id,
            purpose: Purpose::Direct,
            recipient_user_id: None,
            meeting_id: None,
            idempotency_key: req.idempotency_key.clone(),
        };
        Ok(queued(self.accept(origin, planned).await?))
    }
}

impl<M, S, D, Q, A> SmsSending for SmsSendingService<M, S, D, Q, A>
where
    M: SmsMessageRepository + SmsSendingRepository,
    S: SmsSettingsRepository,
    D: SmsDirectory,
    Q: SendQuota,
    A: AuditSink,
{
    async fn send_as_administrator(
        &self,
        caller: &Caller,
        req: SendReq,
        idempotency_key: Option<String>,
    ) -> Result<Message, DomainError> {
        let sent = self.send(caller, Role::Admin, req, idempotency_key).await?;
        Ok(message_dto(sent))
    }

    async fn send_as_member(
        &self,
        caller: &Caller,
        req: SendReq,
        idempotency_key: Option<String>,
    ) -> Result<Message, DomainError> {
        let sent = self
            .send(caller, Role::Member, req, idempotency_key)
            .await?;
        Ok(message_dto(sent.for_member()))
    }
}

#[cfg(test)]
pub(crate) mod desk {
    use super::*;
    use chrono::DateTime;
    use delonix_meet_domain::telephony::{
        sms_contacts::{SendPolicy, SmsConsent},
        sms_sending::SmsRecipient,
    };
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    pub(crate) const ORG: Uuid = Uuid::from_u128(1);
    pub(crate) const ANA: Uuid = Uuid::from_u128(7);
    pub(crate) const RUI: Uuid = Uuid::from_u128(8);
    const PHONE: Uuid = Uuid::from_u128(0x10);

    /// A fila, a política, os membros e a quota, em memória.
    pub(crate) struct Desk {
        pub(crate) queue: Mutex<Vec<(Option<String>, SmsMessage)>>,
        pub(crate) spent: Mutex<u32>,
        policy: SendPolicy,
        quota: u32,
    }

    pub(crate) fn desk(policy: SendPolicy, quota: u32) -> Desk {
        Desk {
            queue: Mutex::default(),
            spent: Mutex::default(),
            policy,
            quota,
        }
    }

    impl Desk {
        pub(crate) fn bodies(&self) -> Vec<String> {
            let queue = self.queue.lock().unwrap();
            queue.iter().map(|(_, m)| m.body.clone()).collect()
        }
    }

    #[async_trait::async_trait]
    impl SmsMessageRepository for &Desk {
        async fn recent(
            &self,
            _: Uuid,
            _: Option<Uuid>,
            _: i64,
        ) -> Result<Vec<SmsMessage>, DomainError> {
            Ok(Vec::new())
        }
        async fn find(
            &self,
            _: Uuid,
            _: Uuid,
            _: Option<Uuid>,
        ) -> Result<Option<SmsMessage>, DomainError> {
            Ok(None)
        }
        async fn by_idempotency_key(
            &self,
            _: Uuid,
            key: &str,
        ) -> Result<Option<SmsMessage>, DomainError> {
            let queue = self.queue.lock().unwrap();
            let found = queue.iter().find(|(k, _)| k.as_deref() == Some(key));
            Ok(found.map(|(_, m)| m.clone()))
        }
        async fn enqueue(&self, new: &NewSms) -> Result<Option<SmsMessage>, DomainError> {
            let mut queue = self.queue.lock().unwrap();
            let key = &new.idempotency_key;
            if key.is_some() && queue.iter().any(|(k, _)| k == key) {
                return Ok(None);
            }
            let message = SmsMessage {
                id: Uuid::from_u128(100 + queue.len() as u128),
                to: new.to.clone(),
                body: new.body.clone(),
                encoding: new.encoding.into(),
                segments: new.segments,
                route: new.route.into(),
                operator: new.operator.map(Into::into),
                device_id: new.device_id,
                status: "queued".into(),
                error: None,
                provider_ref: None,
                created_at: DateTime::UNIX_EPOCH,
                sent_at: None,
                purpose: new.purpose.into(),
                recipient_user_id: new.recipient_user_id,
                meeting_id: new.meeting_id,
                created_by: new.created_by,
            };
            queue.push((new.idempotency_key.clone(), message.clone()));
            Ok(Some(message))
        }
    }

    #[async_trait::async_trait]
    impl SmsSendingRepository for &Desk {
        async fn usb_device(&self, _: Uuid) -> Result<Option<Uuid>, DomainError> {
            Ok(Some(PHONE))
        }
        async fn sender_name(&self, _: Uuid) -> Result<String, DomainError> {
            Ok("ana".into())
        }
    }

    #[async_trait::async_trait]
    impl SmsSettingsRepository for &Desk {
        async fn send_policy(&self, _: Uuid) -> Result<SendPolicy, DomainError> {
            Ok(self.policy)
        }
        async fn set_send_policy(&self, _: Uuid, _: SendPolicy) -> Result<(), DomainError> {
            Ok(())
        }
        async fn consent(&self, _: Uuid) -> Result<SmsConsent, DomainError> {
            Ok(SmsConsent::default())
        }
        async fn change_consent(
            &self,
            _: Uuid,
            _: Option<bool>,
            _: Option<bool>,
        ) -> Result<(), DomainError> {
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl SmsDirectory for &Desk {
        async fn recipients(
            &self,
            _: Uuid,
            users: &[Uuid],
        ) -> Result<Vec<SmsRecipient>, DomainError> {
            let rui = users.iter().filter(|u| **u == RUI);
            Ok(rui
                .map(|u| SmsRecipient {
                    user_id: *u,
                    phone_e164: Some("+244923111222".into()),
                    sms_contact_opt_out: false,
                    sms_meeting_opt_out: false,
                })
                .collect())
        }
    }

    impl SendQuota for &Desk {
        fn take(&self, _: Uuid, _: Uuid) -> bool {
            let mut spent = self.spent.lock().unwrap();
            *spent += 1;
            *spent <= self.quota
        }
    }

    pub(crate) type Service<'a> =
        SmsSendingService<&'a Desk, &'a Desk, &'a Desk, &'a Desk, RecordingAuditSink>;

    pub(crate) fn service(desk: &Desk) -> Service<'_> {
        SmsSendingService {
            messages: desk,
            settings: desk,
            directory: desk,
            quota: desk,
            operators: vec![Operator::Unitel],
            audit: RecordingAuditSink::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::desk::{desk, service, ANA, ORG, RUI};
    use super::*;
    use delonix_meet_domain::telephony::sms_contacts::SendPolicy;

    fn to(number: Option<&str>, user_id: Option<Uuid>) -> SendReq {
        SendReq {
            to: number.map(Into::into),
            user_id,
            body: "ola".into(),
            route: "auto".into(),
        }
    }

    #[tokio::test]
    async fn a_member_reaches_a_colleague_without_learning_the_number() {
        let desk = desk(SendPolicy::Members, 5);
        let svc = service(&desk);
        let ana = Caller::verified(ANA, ORG);
        let sent = svc.send_as_member(&ana, to(None, Some(RUI)), None).await;
        let sent = sent.ok().unwrap();
        assert_eq!(sent.to, "+244*******22");
        assert_eq!(sent.body, "ana (Delonix Meet): ola");
        assert_eq!(sent.route, "operator");
        let trail = format!("{:?}", svc.audit.entries());
        assert!(trail.contains("sms.contact_queued") && !trail.contains("923111222"));
    }

    #[tokio::test]
    async fn a_refusal_spends_nothing_and_queues_nothing() {
        let desk = desk(SendPolicy::Admins, 5);
        let svc = service(&desk);
        let ana = Caller::verified(ANA, ORG);
        let number = || to(Some("923000111"), None);
        for refused in [
            svc.send_as_member(&ana, number(), None).await,
            svc.send_as_member(&ana, to(None, Some(RUI)), None).await,
            svc.send_as_administrator(&ana, to(None, Some(ANA)), None)
                .await,
            svc.send_as_administrator(&ana, to(Some("+351912345678"), None), None)
                .await,
        ] {
            assert!(refused.is_err());
        }
        assert_eq!(*desk.spent.lock().unwrap(), 0);
        assert!(desk.queue.lock().unwrap().is_empty());
        assert!(svc.audit.entries().is_empty());
    }

    #[tokio::test]
    async fn the_same_key_is_the_same_message_and_only_its_owner_reads_it() {
        let desk = desk(SendPolicy::Members, 1);
        let svc = service(&desk);
        let (ana, rui) = (Caller::verified(ANA, ORG), Caller::verified(RUI, ORG));
        let key = || Some("k".to_string());
        let number = || to(Some("923000111"), None);
        let first = svc.send_as_administrator(&ana, number(), key()).await;
        let again = svc.send_as_administrator(&ana, number(), key()).await;
        assert_eq!(first.ok().unwrap().id, again.ok().unwrap().id);
        let theirs = svc.send_as_member(&rui, to(None, Some(RUI)), key()).await;
        assert!(theirs
            .err()
            .unwrap()
            .message
            .starts_with("sms.idempotency_key_in_use"));
        let spent = svc.send_as_administrator(&ana, number(), None).await;
        assert_eq!(spent.err().unwrap().kind, ErrorKind::ResourceExhausted);
        assert_eq!(desk.queue.lock().unwrap().len(), 1);
    }
}
