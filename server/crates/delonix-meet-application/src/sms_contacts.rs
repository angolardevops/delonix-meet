//! Casos de uso do telefone de um membro, da política e do consentimento de SMS.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::sms_contacts::{self, MemberPhones, PhoneWrite, SendPolicy, SmsSettingsRepository},
};
use delonix_meet_facade::{
    sms_contacts::{
        MemberPhone, PhoneReq, PhoneResp, PolicyBody, SmsContacts, SmsPreferences,
        SmsPreferencesReq,
    },
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct SmsContactService<S, P, A> {
    pub settings: S,
    pub phones: P,
    pub audit: A,
}

fn phone_dto(p: sms_contacts::MemberPhone) -> MemberPhone {
    MemberPhone {
        org_id: p.org_id,
        org_name: p.org_name,
        phone: p.phone,
        phone_source: p.phone_source,
    }
}

fn policy_dto(policy: SendPolicy) -> PolicyBody {
    PolicyBody {
        send_policy: policy.as_str().into(),
    }
}

impl<S, P: MemberPhones, A: AuditSink> SmsContactService<S, P, A> {
    async fn record(&self, caller: &Caller, operation: &str, summary: String) {
        let org = caller.org_id().to_string();
        let entry = AuditEntry::new(caller.user_id().to_string(), operation, org.clone())
            .in_tenant(Some(org))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }

    async fn write_phone(
        &self,
        caller: &Caller,
        member: Uuid,
        req: PhoneReq,
    ) -> Result<PhoneResp, DomainError> {
        let write = PhoneWrite::from_request(req.phone.as_deref(), req.follow_directory)?;
        let (phone, phone_source) = write.clone().into_parts();
        if !self.phones.write(caller.org_id(), member, write).await? {
            return Err(not_found());
        }
        // Sem o número: a trilha é imutável e o número é dado pessoal.
        let summary = member.to_string();
        self.record(caller, "member.phone_updated", summary).await;
        Ok(PhoneResp {
            user_id: member,
            phone,
            phone_source,
        })
    }
}

impl<S, P, A> SmsContacts for SmsContactService<S, P, A>
where
    S: SmsSettingsRepository,
    P: MemberPhones,
    A: AuditSink,
{
    async fn policy(&self, caller: &Caller) -> Result<PolicyBody, DomainError> {
        let policy = self.settings.send_policy(caller.org_id()).await?;
        Ok(policy_dto(policy))
    }

    async fn set_policy(
        &self,
        caller: &Caller,
        req: PolicyBody,
    ) -> Result<PolicyBody, DomainError> {
        let policy = SendPolicy::chosen(&req.send_policy)?;
        let org = caller.org_id();
        self.settings.set_send_policy(org, policy).await?;
        let summary = policy.as_str().to_string();
        self.record(caller, "sms.policy_updated", summary).await;
        Ok(policy_dto(policy))
    }

    async fn set_own_phone(
        &self,
        caller: &Caller,
        req: PhoneReq,
    ) -> Result<PhoneResp, DomainError> {
        self.write_phone(caller, caller.user_id(), req).await
    }

    async fn set_member_phone(
        &self,
        caller: &Caller,
        member: Uuid,
        req: PhoneReq,
    ) -> Result<PhoneResp, DomainError> {
        self.write_phone(caller, member, req).await
    }

    async fn preferences(&self, owner: Uuid) -> Result<SmsPreferences, DomainError> {
        let consent = self.settings.consent(owner).await?;
        let phones = self.phones.of_user(owner).await?;
        Ok(SmsPreferences {
            contact_opt_out: consent.contact_opt_out,
            meeting_opt_out: consent.meeting_opt_out,
            phones: phones.into_iter().map(phone_dto).collect(),
        })
    }

    async fn change_preferences(
        &self,
        owner: Uuid,
        req: SmsPreferencesReq,
    ) -> Result<SmsPreferences, DomainError> {
        self.settings
            .change_consent(owner, req.contact_opt_out, req.meeting_opt_out)
            .await?;
        self.preferences(owner).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::telephony::sms_contacts::SmsConsent;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const ANA: Uuid = Uuid::from_u128(7);
    const GONE: Uuid = Uuid::from_u128(8);

    #[derive(Default)]
    struct Desk {
        policy: Mutex<Option<SendPolicy>>,
        consent: Mutex<SmsConsent>,
        written: Mutex<Vec<(Uuid, PhoneWrite)>>,
    }

    #[async_trait::async_trait]
    impl SmsSettingsRepository for &Desk {
        async fn send_policy(&self, _: Uuid) -> Result<SendPolicy, DomainError> {
            Ok(self.policy.lock().unwrap().unwrap_or(SendPolicy::Admins))
        }
        async fn set_send_policy(&self, _: Uuid, policy: SendPolicy) -> Result<(), DomainError> {
            *self.policy.lock().unwrap() = Some(policy);
            Ok(())
        }
        async fn consent(&self, _: Uuid) -> Result<SmsConsent, DomainError> {
            Ok(*self.consent.lock().unwrap())
        }
        async fn change_consent(
            &self,
            _: Uuid,
            contact: Option<bool>,
            meeting: Option<bool>,
        ) -> Result<(), DomainError> {
            let mut kept = self.consent.lock().unwrap();
            kept.contact_opt_out = contact.unwrap_or(kept.contact_opt_out);
            kept.meeting_opt_out = meeting.unwrap_or(kept.meeting_opt_out);
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl MemberPhones for &Desk {
        async fn write(&self, _: Uuid, user: Uuid, write: PhoneWrite) -> Result<bool, DomainError> {
            if user == GONE {
                return Ok(false);
            }
            self.written.lock().unwrap().push((user, write));
            Ok(true)
        }
        async fn of_user(&self, _: Uuid) -> Result<Vec<sms_contacts::MemberPhone>, DomainError> {
            Ok(Vec::new())
        }
    }

    fn service(desk: &Desk) -> SmsContactService<&Desk, &Desk, RecordingAuditSink> {
        SmsContactService {
            settings: desk,
            phones: desk,
            audit: RecordingAuditSink::default(),
        }
    }

    fn ana() -> Caller {
        Caller::verified(ANA, ORG)
    }

    fn number(phone: &str) -> PhoneReq {
        PhoneReq {
            phone: Some(phone.into()),
            follow_directory: false,
        }
    }

    #[tokio::test]
    async fn a_phone_is_normalized_and_never_reaches_the_audit() {
        let desk = Desk::default();
        let svc = service(&desk);
        let kept = svc.set_own_phone(&ana(), number("923 000 111")).await;
        assert_eq!(kept.ok().unwrap().phone.unwrap(), "+244923000111");
        assert_eq!(desk.written.lock().unwrap()[0].0, ANA);
        let trail = format!("{:?}", svc.audit.entries());
        assert!(trail.contains("member.phone_updated"));
        assert!(!trail.contains("923000111"));
    }

    #[tokio::test]
    async fn a_former_member_or_a_foreign_number_changes_nothing() {
        let desk = Desk::default();
        let svc = service(&desk);
        let ana = ana();
        let gone = svc.set_member_phone(&ana, GONE, number("923000111"));
        assert!(gone.await.is_err());
        let foreign = svc.set_own_phone(&ana, number("+351912345678"));
        assert!(foreign.await.is_err());
        assert!(desk.written.lock().unwrap().is_empty());
        assert!(svc.audit.entries().is_empty());
    }

    #[tokio::test]
    async fn an_unknown_policy_leaves_the_old_one() {
        let desk = Desk::default();
        let svc = service(&desk);
        let choose = |p: &str| PolicyBody {
            send_policy: p.into(),
        };
        assert!(svc.set_policy(&ana(), choose("everyone")).await.is_err());
        assert_eq!(svc.policy(&ana()).await.ok().unwrap().send_policy, "admins");
        assert!(svc.set_policy(&ana(), choose("members")).await.is_ok());
        assert_eq!(
            svc.policy(&ana()).await.ok().unwrap().send_policy,
            "members"
        );
    }

    #[tokio::test]
    async fn changing_one_consent_keeps_the_other() {
        let desk = Desk::default();
        let svc = service(&desk);
        let change = |contact, meeting| SmsPreferencesReq {
            contact_opt_out: contact,
            meeting_opt_out: meeting,
        };
        let first = svc.change_preferences(ANA, change(Some(true), None)).await;
        assert!(first.is_ok());
        let second = svc.change_preferences(ANA, change(None, Some(true))).await;
        let second = second.ok().unwrap();
        assert!(second.contact_opt_out && second.meeting_opt_out);
    }
}
