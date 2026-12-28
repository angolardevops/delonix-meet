//! Casos de uso das organizações de uma pessoa e das suas definições.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{identity::own_account, organization::profile as rules};
use delonix_meet_facade::profile::{
    CreateOrgReq, OrgSettingsReq, OrgSettingsUpdated, OrgSummary, Organization, Organizations,
    UpgradeOrgReq,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::bulk::record_text;

pub struct OrganizationService<R, A> {
    pub repository: R,
    pub audit: A,
    /// A instalação tem uma só organização.
    pub single_tenancy: bool,
}

fn organization(o: rules::Organization) -> Organization {
    Organization {
        id: o.id,
        name: o.name,
        slug: o.slug,
        created_by: o.created_by,
        created_at: o.created_at,
    }
}

fn summary(o: rules::Profile) -> OrgSummary {
    OrgSummary {
        id: o.id,
        name: o.name,
        slug: o.slug,
        role: o.role,
        member_count: o.member_count,
        domain: o.domain,
        retention_days: o.retention_days,
        chat_retention_days: o.chat_retention_days,
        max_groups: o.max_groups,
        max_rooms: o.max_rooms,
        max_meetings: o.max_meetings,
        role_id: o.role_id,
        role_name: o.role_name,
        role_key: o.role_key,
        owner_missing: o.owner_missing,
        sms_send_policy: o.sms_send_policy,
        allow_web_speech: o.allow_web_speech,
    }
}

impl<R: rules::ProfileRepository, A: AuditSink> Organizations for OrganizationService<R, A> {
    async fn mine(&self, user_id: Uuid) -> Result<Vec<OrgSummary>, DomainError> {
        let found = self.repository.of(user_id, None).await?;
        Ok(found.into_iter().map(summary).collect())
    }

    async fn get(&self, user_id: Uuid, org_id: Uuid) -> Result<OrgSummary, DomainError> {
        let mut found = self.repository.of(user_id, Some(org_id)).await?;
        found.pop().map(summary).ok_or_else(own_account::not_found)
    }

    async fn create(&self, user_id: Uuid, cmd: CreateOrgReq) -> Result<Organization, DomainError> {
        if self.single_tenancy {
            return Err(rules::single_tenancy());
        }
        let name = rules::new_name(&cmd.name)?;
        rules::ensure_can_create(self.repository.created_by(user_id).await?)?;
        self.repository
            .create(user_id, name)
            .await
            .map(organization)
    }

    async fn upgrade(
        &self,
        caller: &Caller,
        cmd: UpgradeOrgReq,
    ) -> Result<OrgSummary, DomainError> {
        let (org_id, by) = (caller.org_id(), caller.user_id());
        let domain = self.repository.convert(org_id, by, &cmd.name).await?;
        let action = "organization.upgraded_to_company";
        record_text(&self.audit, caller, action, &domain).await;
        self.get(by, org_id).await
    }

    async fn update_settings(
        &self,
        caller: &Caller,
        cmd: OrgSettingsReq,
    ) -> Result<OrgSettingsUpdated, DomainError> {
        let org_id = caller.org_id();
        let settings = rules::Settings {
            domain: cmd.domain,
            retention_days: cmd.retention_days,
            chat_retention_days: cmd.chat_retention_days,
            require_mfa: cmd.require_mfa,
            allow_web_speech: cmd.allow_web_speech,
        }
        .normalized()?;
        self.repository.save_settings(org_id, &settings).await?;
        let domain = &settings.domain;
        record_text(&self.audit, caller, "org.settings_updated", domain).await;
        for decision in settings.named_decisions() {
            record_text(&self.audit, caller, decision, &org_id.to_string()).await;
        }
        Ok(OrgSettingsUpdated {
            ok: true,
            domain: settings.domain,
            retention_days: settings.retention_days,
            chat_retention_days: settings.chat_retention_days,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use seiva_core::testing::RecordingAuditSink;

    /// Quantas organizações a pessoa já criou.
    struct Repo(i64);

    #[async_trait::async_trait]
    impl rules::ProfileRepository for Repo {
        async fn of(&self, _: Uuid, _: Option<Uuid>) -> Result<Vec<rules::Profile>, DomainError> {
            Ok(vec![])
        }
        async fn created_by(&self, _: Uuid) -> Result<i64, DomainError> {
            Ok(self.0)
        }
        async fn create(&self, by: Uuid, name: &str) -> Result<rules::Organization, DomainError> {
            Ok(rules::Organization {
                id: Uuid::new_v4(),
                name: name.into(),
                slug: "acme".into(),
                created_by: by,
                created_at: Utc::now(),
            })
        }
        async fn convert(&self, _: Uuid, _: Uuid, _: &str) -> Result<String, DomainError> {
            Err(DomainError::conflict("registration.domain_taken", ""))
        }
        async fn save_settings(&self, _: Uuid, _: &rules::Settings) -> Result<(), DomainError> {
            Ok(())
        }
    }

    fn service(
        created: i64,
        single_tenancy: bool,
    ) -> OrganizationService<Repo, RecordingAuditSink> {
        OrganizationService {
            repository: Repo(created),
            audit: RecordingAuditSink::default(),
            single_tenancy,
        }
    }

    #[tokio::test]
    async fn creating_has_a_name_a_limit_and_a_tenancy() {
        let who = Uuid::new_v4();
        let named = |name: &str| CreateOrgReq { name: name.into() };
        for (created, single, name, code) in [
            (0, true, "Acme", "organization.single_tenancy"),
            (0, false, "  ", "invalid_argument"),
            (20, false, "Acme", "conflict"),
        ] {
            let refused = service(created, single).create(who, named(name)).await;
            assert_eq!(refused.err().unwrap().code, code);
        }
        let made = service(19, false).create(who, named(" Acme ")).await;
        assert_eq!(made.unwrap().name, "Acme");
    }

    #[tokio::test]
    async fn a_stranger_finds_nothing_and_a_refused_upgrade_is_not_audited() {
        let s = service(0, false);
        let who = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        let hidden = s.get(who.user_id(), who.org_id()).await;
        assert_eq!(hidden.err().unwrap().code, "not_found");
        let cmd = UpgradeOrgReq {
            name: "Acme".into(),
        };
        let refused = s.upgrade(&who, cmd).await;
        assert_eq!(refused.err().unwrap().code, "registration.domain_taken");
        assert!(s.audit.entries().is_empty());
    }
}
