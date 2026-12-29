//! Casos de uso da consulta de mensagens de SMS.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::sms_messages::{page_size, SmsMessage, SmsMessageRepository},
};
use delonix_meet_facade::{
    sms_messages::{Message, MessagePage, PageQuery, SmsMessages},
    Caller,
};
use uuid::Uuid;

pub struct SmsMessageService<M> {
    pub messages: M,
}

#[must_use]
pub fn message_dto(m: SmsMessage) -> Message {
    Message {
        id: m.id,
        to: m.to,
        body: m.body,
        encoding: m.encoding,
        segments: m.segments,
        route: m.route,
        operator: m.operator,
        device_id: m.device_id,
        status: m.status,
        error: m.error,
        provider_ref: m.provider_ref,
        created_at: m.created_at,
        sent_at: m.sent_at,
        purpose: m.purpose,
        recipient_user_id: m.recipient_user_id,
        meeting_id: m.meeting_id,
        created_by: m.created_by,
    }
}

fn page_dto(items: impl Iterator<Item = SmsMessage>) -> MessagePage {
    MessagePage {
        items: items.map(message_dto).collect(),
        next_page_token: None,
    }
}

impl<M: SmsMessageRepository> SmsMessages for SmsMessageService<M> {
    async fn all(&self, caller: &Caller, page: PageQuery) -> Result<MessagePage, DomainError> {
        let limit = page_size(page.page_size)?;
        let found = self.messages.recent(caller.org_id(), None, limit).await?;
        Ok(page_dto(found.into_iter()))
    }

    async fn any(&self, caller: &Caller, id: Uuid) -> Result<Message, DomainError> {
        let found = self.messages.find(caller.org_id(), id, None).await?;
        found.map(message_dto).ok_or_else(not_found)
    }

    async fn mine(&self, caller: &Caller, page: PageQuery) -> Result<MessagePage, DomainError> {
        let limit = page_size(page.page_size)?;
        let (org, me) = (caller.org_id(), Some(caller.user_id()));
        let found = self.messages.recent(org, me, limit).await?;
        Ok(page_dto(found.into_iter().map(SmsMessage::for_member)))
    }

    async fn one_of_mine(&self, caller: &Caller, id: Uuid) -> Result<Message, DomainError> {
        let me = Some(caller.user_id());
        let found = self.messages.find(caller.org_id(), id, me).await?;
        let found = found.ok_or_else(not_found)?;
        Ok(message_dto(found.for_member()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;
    use delonix_meet_domain::telephony::sms_messages::NewSms;

    const ORG: Uuid = Uuid::from_u128(1);
    const ANA: Uuid = Uuid::from_u128(7);
    const RUI: Uuid = Uuid::from_u128(8);

    /// Uma mensagem de cada pessoa, com o id de quem a mandou.
    struct Outbox;

    fn sent_by(user: Uuid) -> SmsMessage {
        SmsMessage {
            id: user,
            to: "+244923111222".into(),
            body: "olá".into(),
            encoding: "gsm7".into(),
            segments: 1,
            route: "usb".into(),
            operator: None,
            device_id: None,
            status: "queued".into(),
            error: None,
            provider_ref: None,
            created_at: DateTime::UNIX_EPOCH,
            sent_at: None,
            purpose: "contact".into(),
            recipient_user_id: None,
            meeting_id: None,
            created_by: Some(user),
        }
    }

    #[async_trait::async_trait]
    impl SmsMessageRepository for Outbox {
        async fn recent(
            &self,
            org: Uuid,
            sender: Option<Uuid>,
            limit: i64,
        ) -> Result<Vec<SmsMessage>, DomainError> {
            let all = [ANA, RUI].into_iter().filter(|_| org == ORG);
            let seen = all.filter(|u| sender.is_none_or(|s| s == *u)).map(sent_by);
            Ok(seen.take(limit as usize).collect())
        }
        async fn find(
            &self,
            org: Uuid,
            id: Uuid,
            sender: Option<Uuid>,
        ) -> Result<Option<SmsMessage>, DomainError> {
            let seen = self.recent(org, sender, 100).await?;
            Ok(seen.into_iter().find(|m| m.id == id))
        }
        async fn by_idempotency_key(
            &self,
            _: Uuid,
            _: &str,
        ) -> Result<Option<SmsMessage>, DomainError> {
            Ok(None)
        }
        async fn enqueue(&self, _: &NewSms) -> Result<Option<SmsMessage>, DomainError> {
            Ok(None)
        }
    }

    const SVC: SmsMessageService<Outbox> = SmsMessageService { messages: Outbox };

    fn page(page_size: Option<i64>) -> PageQuery {
        PageQuery { page_size }
    }

    #[tokio::test]
    async fn a_member_sees_only_their_own_with_the_number_masked() {
        let ana = Caller::verified(ANA, ORG);
        let mine = SVC.mine(&ana, page(None)).await.ok().unwrap().items;
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].to, "+244*******22");
        let one = SVC.one_of_mine(&ana, ANA).await.ok().unwrap();
        assert_eq!(one.to, "+244*******22");
        assert!(SVC.one_of_mine(&ana, RUI).await.is_err());
    }

    #[tokio::test]
    async fn an_administrator_sees_every_message_of_this_org_only() {
        let admin = Caller::verified(ANA, ORG);
        let all = SVC.all(&admin, page(None)).await.ok().unwrap().items;
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].to, "+244923111222");
        assert!(SVC.any(&admin, RUI).await.is_ok());
        let elsewhere = Caller::verified(ANA, Uuid::from_u128(66));
        assert!(SVC.any(&elsewhere, RUI).await.is_err());
    }

    #[tokio::test]
    async fn an_oversized_page_is_refused() {
        let ana = Caller::verified(ANA, ORG);
        assert!(SVC.mine(&ana, page(Some(101))).await.is_err());
        assert!(SVC.all(&ana, page(Some(0))).await.is_err());
    }
}
