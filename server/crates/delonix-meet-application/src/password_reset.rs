//! Casos de uso da reposição da palavra-passe por um administrador, e do uso de
//! qualquer reposição.

use chrono::{Duration, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::{password_reset as rules, validation};
use delonix_meet_domain::organization::directory::outside_department;
use delonix_meet_facade::password_reset::{
    AcceptPasswordResetReq, AcceptedPasswordReset, IssuedPasswordReset, PasswordResets,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

use crate::account_mail::{hash, MailToken};

pub struct PasswordResetService<R, G, A> {
    pub repository: R,
    pub guard: G,
    pub audit: A,
}

impl<R, G, A: AuditSink> PasswordResetService<R, G, A> {
    async fn record(&self, org_id: Option<Uuid>, actor: Uuid, action: &str, summary: String) {
        let entry = AuditEntry::new(actor.to_string(), action, "ok")
            .in_tenant(org_id.map(|o| o.to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R, G, A> PasswordResets for PasswordResetService<R, G, A>
where
    R: rules::PasswordResetRepository,
    G: rules::AccountGuard,
    A: AuditSink,
{
    async fn issue(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        user_id: Uuid,
    ) -> Result<IssuedPasswordReset, DomainError> {
        let (org_id, actor) = (caller.org_id(), caller.user_id());
        let target = self.guard.active_member(org_id, user_id).await?;
        let target = target.ok_or_else(|| DomainError::not_found("member.not_found"))?;
        if within.is_some() && target.department_id != within {
            return Err(outside_department());
        }
        self.guard
            .ensure_can_assign(org_id, actor, target.role_id)
            .await?;
        rules::ensure_local(self.guard.is_external(user_id).await?)?;
        let token = MailToken::new("dlxr_");
        let reset = rules::NewReset {
            user_id,
            org_id,
            token_hash: token.hash,
            token_prefix: token.prefix,
            expires_at: Utc::now() + Duration::hours(rules::VALIDITY_HOURS),
            issued_by: actor,
        };
        let id = self.repository.issue(&reset).await?;
        let summary = user_id.to_string();
        self.record(Some(org_id), actor, "user.password_reset_issued", summary)
            .await;
        Ok(IssuedPasswordReset {
            id,
            user_id,
            expires_at: reset.expires_at,
            token: token.token,
            delivery_channel: "manual",
        })
    }

    async fn accept(
        &self,
        cmd: AcceptPasswordResetReq,
    ) -> Result<AcceptedPasswordReset, DomainError> {
        // A MESMA política do registo e da mudança, num só sítio.
        validation::validate_password(&cmd.password)
            .map_err(|m| DomainError::invalid("invalid_argument", m))?;
        let done = self
            .repository
            .redeem(&hash(&cmd.token), &cmd.password)
            .await?;
        // TODAS as sessões: quem repõe pode estar a recuperar de um acesso
        // indevido, e deixar a sessão do intruso de pé esvaziava a reposição.
        let sessions_revoked = self.guard.end_all_sessions(done.user_id).await?;
        let summary = sessions_revoked.to_string();
        self.record(
            done.org_id,
            done.user_id,
            "user.password_reset_used",
            summary,
        )
        .await;
        Ok(AcceptedPasswordReset { sessions_revoked })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeRepo {
        issued: Mutex<Vec<rules::NewReset>>,
        redeemed: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl rules::PasswordResetRepository for FakeRepo {
        async fn issue(&self, reset: &rules::NewReset) -> Result<Uuid, DomainError> {
            self.issued.lock().unwrap().push(reset.clone());
            Ok(Uuid::nil())
        }
        async fn redeem(&self, hash: &str, _: &str) -> Result<rules::Redeemed, DomainError> {
            let issued = self.issued.lock().unwrap();
            let known = issued.iter().find(|r| r.token_hash == hash);
            let known = known.ok_or_else(rules::not_found)?;
            self.redeemed.lock().unwrap().push(hash.into());
            Ok(rules::Redeemed {
                user_id: known.user_id,
                org_id: Some(known.org_id),
            })
        }
    }

    #[derive(Default)]
    struct Guard {
        department: Option<Uuid>,
        stranger: bool,
        above: bool,
        odoo: bool,
        ended: Mutex<Vec<Uuid>>,
    }

    #[async_trait::async_trait]
    impl rules::AccountGuard for Guard {
        async fn active_member(
            &self,
            _: Uuid,
            _: Uuid,
        ) -> Result<Option<rules::ResetTarget>, DomainError> {
            Ok((!self.stranger).then_some(rules::ResetTarget {
                role_id: Uuid::nil(),
                department_id: self.department,
            }))
        }
        async fn ensure_can_assign(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<(), DomainError> {
            if self.above {
                return Err(DomainError::forbidden("authz.escalation"));
            }
            Ok(())
        }
        async fn is_external(&self, _: Uuid) -> Result<bool, DomainError> {
            Ok(self.odoo)
        }
        async fn end_all_sessions(&self, user_id: Uuid) -> Result<u64, DomainError> {
            self.ended.lock().unwrap().push(user_id);
            Ok(3)
        }
    }

    type Service = PasswordResetService<FakeRepo, Guard, RecordingAuditSink>;

    fn service(guard: Guard) -> (Service, Caller) {
        let s = PasswordResetService {
            repository: FakeRepo::default(),
            guard,
            audit: RecordingAuditSink::default(),
        };
        (s, Caller::verified(Uuid::new_v4(), Uuid::new_v4()))
    }

    fn redeem(token: &str, password: &str) -> AcceptPasswordResetReq {
        AcceptPasswordResetReq {
            token: token.into(),
            password: password.into(),
        }
    }

    #[tokio::test]
    async fn the_token_is_shown_once_and_using_it_ends_every_session() {
        let (s, who) = service(Guard::default());
        let ana = Uuid::new_v4();
        let issued = s.issue(&who, None, ana).await.ok().unwrap();
        assert!(issued.token.starts_with("dlxr_"));
        assert_ne!(
            s.repository.issued.lock().unwrap()[0].token_hash,
            issued.token
        );
        let cmd = redeem(&format!(" {} ", issued.token), "Palavra-Passe-9!");
        assert_eq!(s.accept(cmd).await.ok().unwrap().sessions_revoked, 3);
        assert_eq!(*s.guard.ended.lock().unwrap(), [ana]);
    }

    #[tokio::test]
    async fn every_guard_refuses_before_a_token_exists() {
        let guards = [
            (
                Guard {
                    stranger: true,
                    ..Default::default()
                },
                None,
                "member.not_found",
            ),
            (
                Guard {
                    department: Some(Uuid::new_v4()),
                    ..Default::default()
                },
                Some(Uuid::new_v4()),
                "authz.missing_capability",
            ),
            (
                Guard {
                    above: true,
                    ..Default::default()
                },
                None,
                "authz.escalation",
            ),
            (
                Guard {
                    odoo: true,
                    ..Default::default()
                },
                None,
                "account.managed_by_odoo",
            ),
        ];
        for (guard, within, code) in guards {
            let (s, who) = service(guard);
            let refused = s.issue(&who, within, Uuid::new_v4()).await;
            assert_eq!(refused.err().unwrap().code, code);
            assert!(s.repository.issued.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_weak_password_or_a_wrong_token_ends_no_session() {
        let (s, who) = service(Guard::default());
        let issued = s.issue(&who, None, Uuid::new_v4()).await.ok().unwrap();
        let weak = s.accept(redeem(&issued.token, "a")).await;
        assert_eq!(weak.err().unwrap().code, "invalid_argument");
        let wrong = s.accept(redeem("dlxr_outro", "Palavra-Passe-9!")).await;
        assert_eq!(wrong.err().unwrap().code, "password_reset.not_found");
        assert!(s.repository.redeemed.lock().unwrap().is_empty());
        assert!(s.guard.ended.lock().unwrap().is_empty());
    }
}
