//! Casos de uso dos SMS de reunião. As mesmas regras do envio a contacto,
//! chamadas — não copiadas.

use crate::sms_sending::{Origin, SmsSendingService};
use chrono::{DateTime, Utc};
use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::telephony::{
    sms_contacts::SmsSettingsRepository,
    sms_meetings::{
        meeting_text, Delivery, MeetingToTell, SkippedRecipient, SmsHosts, SmsMeetingRepository,
        Template,
    },
    sms_messages::SmsMessageRepository,
    sms_sending::{
        may_send, recipient_phone, Purpose, SendQuota, SmsDirectory, SmsRecipient,
        SmsSendingRepository, Target,
    },
};
use seiva_core::ports::{AuditEntry, AuditSink};
use std::collections::HashMap;
use uuid::Uuid;

pub struct MeetingSmsService<M, S, D, Q, A, R, H> {
    pub sending: SmsSendingService<M, S, D, Q, A>,
    pub meetings: R,
    pub hosts: H,
}

fn forbidden() -> DomainError {
    DomainError::forbidden("permission_denied").with_message("forbidden")
}

impl<M, S, D, Q, A, R, H> MeetingSmsService<M, S, D, Q, A, R, H>
where
    M: SmsMessageRepository + SmsSendingRepository,
    S: SmsSettingsRepository,
    D: SmsDirectory,
    Q: SendQuota,
    A: AuditSink,
    R: SmsMeetingRepository,
    H: SmsHosts,
{
    /// A org em nome da qual o anfitrião manda SMS, se ele puder. Corre ANTES de
    /// a reunião existir: pedir SMS sem permissão recusa o agendamento inteiro,
    /// em vez de ignorar em silêncio a opção que a pessoa marcou.
    pub async fn authorize(&self, host: Uuid) -> Result<Uuid, DomainError> {
        let org = self.hosts.host_org(host).await?.ok_or_else(|| {
            DomainError::precondition(
                "failed_precondition",
                "sms.no_org: SMS de reunião só para quem pertence a uma organização",
            )
        })?;
        let role = self.hosts.role(org, host).await?.ok_or_else(forbidden)?;
        let policy = self.sending.settings.send_policy(org).await?;
        if !may_send(&Target::Contact(host), role, policy) {
            return Err(forbidden());
        }
        Ok(org)
    }

    /// Só com domínio há link; não o conseguir ler não impede o aviso.
    async fn link(&self, org: Uuid) -> Option<String> {
        let domain = self.meetings.org_domain(org).await.unwrap_or_default();
        (!domain.is_empty()).then(|| format!("https://{domain}/#/calendar"))
    }

    /// Põe um SMS na fila, ou diz porque é que esta pessoa não recebe.
    async fn tell(
        &self,
        org: Uuid,
        meeting: &MeetingToTell,
        recipient: Option<&SmsRecipient>,
        text: &str,
        purpose: Purpose,
    ) -> Result<Result<(), &'static str>, DomainError> {
        let Some(recipient) = recipient else {
            return Ok(Err("sms.recipient_not_member"));
        };
        let phone = match recipient_phone(recipient, purpose) {
            Ok(phone) => phone,
            Err(refusal) => return Ok(Err(refusal.code())),
        };
        let planned = match self.sending.plan(org, phone, text, "auto").await {
            Ok(planned) => planned,
            Err(e) if e.message.starts_with("sem rota") => return Ok(Err("sms.no_route")),
            Err(e)
                if matches!(
                    e.kind,
                    ErrorKind::FailedPrecondition | ErrorKind::InvalidArgument
                ) =>
            {
                return Ok(Err("sms.invalid_body"))
            }
            Err(e) => return Err(e),
        };
        let origin = Origin {
            org_id: org,
            created_by: meeting.owner_id,
            purpose,
            recipient_user_id: Some(recipient.user_id),
            meeting_id: Some(meeting.id),
            idempotency_key: Some(meeting.key(purpose, recipient.user_id)),
        };
        // `None` = já estava na fila (repetição): conta como enfileirada.
        self.sending.enqueue(origin, planned).await?;
        Ok(Ok(()))
    }

    /// Enfileira um SMS por convidado elegível. Nunca falha por um convidado:
    /// cada recusa sai em `skipped` com o código.
    pub async fn queue(
        &self,
        org: Uuid,
        meeting: &MeetingToTell,
        invitees: &[Uuid],
        purpose: Purpose,
    ) -> Result<Delivery, DomainError> {
        let (ids, over) = meeting.recipients(invitees);
        let mut delivery = Delivery::default();
        let too_many = |user_id| SkippedRecipient {
            user_id,
            reason: "sms.too_many_recipients",
        };
        delivery.skipped.extend(over.into_iter().map(too_many));
        let found = self.sending.directory.recipients(org, &ids).await?;
        let found: HashMap<Uuid, SmsRecipient> =
            found.into_iter().map(|r| (r.user_id, r)).collect();
        let template = match purpose {
            Purpose::MeetingReminder => Template::Reminder,
            _ => Template::Invite,
        };
        let link = self.link(org).await;
        let text = meeting_text(template, &meeting.title, meeting.starts_at, link.as_deref());
        for user_id in ids {
            let recipient = found.get(&user_id);
            match self.tell(org, meeting, recipient, &text, purpose).await? {
                Ok(()) => delivery.queued += 1,
                Err(reason) => delivery.skipped.push(SkippedRecipient { user_id, reason }),
            }
        }
        self.record(org, meeting, &delivery, purpose).await;
        Ok(delivery)
    }

    /// Sem números na trilha: a reunião, e os totais.
    async fn record(&self, org: Uuid, m: &MeetingToTell, delivery: &Delivery, purpose: Purpose) {
        let operation = match purpose {
            Purpose::MeetingReminder => "sms.meeting_reminder_queued",
            _ => "sms.meeting_invite_queued",
        };
        let summary = format!(
            "{} queued={} skipped={}",
            m.id,
            delivery.queued,
            delivery.skipped.len()
        );
        let entry = AuditEntry::new(m.owner_id.to_string(), operation, org.to_string())
            .in_tenant(Some(org.to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.sending.audit.record(&entry).await;
    }

    /// Um lembrete já reivindicado. Fora de horas não se manda: depois da hora
    /// é ruído pago.
    async fn remind(&self, m: &MeetingToTell, now: DateTime<Utc>) -> Result<usize, DomainError> {
        if m.starts_at <= now {
            tracing::info!(meeting = %m.id, "SMS: lembrete fora de horas — não enviado");
            return Ok(0);
        }
        // A permissão volta a ver-se: entre agendar e lembrar, o anfitrião pode
        // ter saído da org ou a política pode ter fechado.
        let org = match self.authorize(m.owner_id).await {
            Ok(org) => org,
            Err(e) => {
                tracing::info!(meeting = %m.id, error = %e, "SMS: lembrete recusado — o anfitrião já não pode enviar");
                return Ok(0);
            }
        };
        let invitees = self.meetings.expected(m.id).await?;
        let purpose = Purpose::MeetingReminder;
        let d = self.queue(org, m, &invitees, purpose).await?;
        tracing::info!(meeting = %m.id, queued = d.queued, skipped = d.skipped.len(), "SMS: lembrete de reunião");
        Ok(d.queued)
    }

    /// Uma volta da fila dos lembretes. A falha de um não leva os outros: já
    /// estão marcados, e ninguém os voltava a lembrar.
    pub async fn remind_due(&self, now: DateTime<Utc>) -> Result<usize, DomainError> {
        let mut queued = 0;
        let mut failure = None;
        for meeting in self.meetings.claim_due().await? {
            match self.remind(&meeting, now).await {
                Ok(n) => queued += n,
                Err(e) => {
                    tracing::error!(meeting = %meeting.id, error = %e, "SMS: lembrete perdido");
                    failure = failure.or(Some(e));
                }
            }
        }
        match failure {
            Some(e) => Err(e),
            None => Ok(queued),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sms_sending::desk::{desk, service, Desk, ORG, RUI};
    use delonix_meet_domain::telephony::{sms_contacts::SendPolicy, sms_sending::Role};
    use seiva_core::testing::RecordingAuditSink;

    const HOST: Uuid = Uuid::from_u128(7);
    const STRANGER: Uuid = Uuid::from_u128(66);
    const BROKEN: Uuid = Uuid::from_u128(0xdead);

    /// Um anfitrião que é membro, e as reuniões por lembrar.
    #[derive(Default)]
    struct Agenda {
        homeless: bool,
        due: Vec<MeetingToTell>,
    }

    #[async_trait::async_trait]
    impl SmsHosts for &Agenda {
        async fn host_org(&self, _: Uuid) -> Result<Option<Uuid>, DomainError> {
            Ok((!self.homeless).then_some(ORG))
        }
        async fn role(&self, _: Uuid, _: Uuid) -> Result<Option<Role>, DomainError> {
            Ok(Some(Role::Member))
        }
    }

    #[async_trait::async_trait]
    impl SmsMeetingRepository for &Agenda {
        async fn org_domain(&self, _: Uuid) -> Result<String, DomainError> {
            Ok("meet.alfa.ao".into())
        }
        async fn claim_due(&self) -> Result<Vec<MeetingToTell>, DomainError> {
            Ok(self.due.clone())
        }
        async fn expected(&self, meeting: Uuid) -> Result<Vec<Uuid>, DomainError> {
            if meeting == BROKEN {
                return Err(DomainError::internal("base em baixo"));
            }
            Ok(vec![RUI])
        }
    }

    type Service<'a> = MeetingSmsService<
        &'a Desk,
        &'a Desk,
        &'a Desk,
        &'a Desk,
        RecordingAuditSink,
        &'a Agenda,
        &'a Agenda,
    >;

    fn telling<'a>(desk: &'a Desk, agenda: &'a Agenda) -> Service<'a> {
        MeetingSmsService {
            sending: service(desk),
            meetings: agenda,
            hosts: agenda,
        }
    }

    fn noon() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }

    fn meeting(id: Uuid, minutes: i64) -> MeetingToTell {
        MeetingToTell {
            id,
            owner_id: HOST,
            title: "Diario".into(),
            starts_at: noon() + chrono::Duration::minutes(minutes),
        }
    }

    #[tokio::test]
    async fn inviting_twice_queues_once_and_says_who_was_left_out() {
        let desk = desk(SendPolicy::Members, 0);
        let agenda = Agenda::default();
        let svc = telling(&desk, &agenda);
        let m = meeting(Uuid::from_u128(5), 60);
        for _ in 0..2 {
            let sent = svc.queue(ORG, &m, &[HOST, RUI, STRANGER], Purpose::MeetingInvite);
            let sent = sent.await.unwrap();
            assert_eq!(sent.queued, 1);
            assert_eq!(sent.skipped.len(), 1);
            assert_eq!(sent.skipped[0].user_id, STRANGER);
            assert_eq!(sent.skipped[0].reason, "sms.recipient_not_member");
        }
        let bodies = desk.bodies();
        assert_eq!(bodies.len(), 1);
        assert!(bodies[0].ends_with("https://meet.alfa.ao/#/calendar"));
        let trail = format!("{:?}", svc.sending.audit.entries());
        assert!(trail.contains("queued=1 skipped=1") && !trail.contains("923111222"));
    }

    #[tokio::test]
    async fn who_may_not_send_does_not_schedule_with_sms() {
        let closed = desk(SendPolicy::Admins, 0);
        let agenda = Agenda::default();
        let refused = telling(&closed, &agenda).authorize(HOST).await;
        assert_eq!(refused.unwrap_err().kind, ErrorKind::PermissionDenied);
        let open = desk(SendPolicy::Members, 0);
        assert_eq!(telling(&open, &agenda).authorize(HOST).await.unwrap(), ORG);
        let homeless = Agenda {
            homeless: true,
            ..Agenda::default()
        };
        let refused = telling(&open, &homeless).authorize(HOST).await;
        assert!(refused.unwrap_err().message.starts_with("sms.no_org"));
    }

    #[tokio::test]
    async fn one_lost_reminder_does_not_take_the_others() {
        let desk = desk(SendPolicy::Members, 0);
        let agenda = Agenda {
            due: vec![
                meeting(BROKEN, 10),
                meeting(Uuid::from_u128(1), -1),
                meeting(Uuid::from_u128(2), 10),
            ],
            ..Agenda::default()
        };
        assert!(telling(&desk, &agenda).remind_due(noon()).await.is_err());
        assert_eq!(desk.bodies().len(), 1, "o que já começou não se lembra");
    }
}
