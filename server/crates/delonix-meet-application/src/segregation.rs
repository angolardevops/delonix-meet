//! Casos de uso da segregação de funções.

use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::identity::segregation as rules;
use delonix_meet_facade::segregation::{
    RiskAcceptance, RiskAcceptanceReq, SegregationOfDuties, SodRule, SodRulePage, SodRuleReq,
    SodViolation, SodViolationPage, SodViolationQuery, UpdateSodRuleReq,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::AuditSink;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::bulk::record;

pub struct SegregationService<R, P, A> {
    pub repository: R,
    pub organization: P,
    pub audit: A,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    name: String,
    id: Uuid,
}

fn dto(r: rules::StoredRule) -> SodRule {
    SodRule {
        id: r.id,
        org_id: r.org_id,
        name: r.name,
        description: r.description,
        capabilities: r.capabilities,
        exempt_role_ids: r.exempt_role_ids,
        created_at: r.created_at,
        updated_at: r.updated_at,
    }
}

fn acceptance_dto(a: rules::Acceptance) -> RiskAcceptance {
    RiskAcceptance {
        rule_id: a.rule_id,
        user_id: a.user_id,
        role_id: a.role_id,
        justification: a.justification,
        accepted_by: a.accepted_by,
        accepted_by_name: a.accepted_by_name,
        accepted_at: a.accepted_at,
    }
}

fn violation_dto(v: rules::Violation) -> SodViolation {
    SodViolation {
        rule_id: v.rule_id,
        rule_name: v.rule_name,
        user_id: v.person.user_id,
        username: v.person.username,
        email: v.person.email,
        role_id: v.person.role_id,
        role_name: v.role_name,
        accepted: v.accepted.map(acceptance_dto),
    }
}

fn audited(r: &rules::StoredRule) -> serde_json::Value {
    json!({"name": r.name, "capabilities": r.capabilities, "exempt_role_ids": r.exempt_role_ids})
}

impl<R: rules::SegregationRepository, P: rules::RolesAndPeople, A> SegregationService<R, P, A> {
    async fn rule(&self, org_id: Uuid, id: Uuid) -> Result<rules::StoredRule, DomainError> {
        let found = self.repository.find(org_id, id).await?;
        found.ok_or_else(rules::not_found)
    }

    async fn check_exempt(&self, org_id: Uuid, ids: &[Uuid]) -> Result<(), DomainError> {
        rules::check_exempt(ids, self.repository.known_roles(org_id, ids).await?)
    }

    async fn found(
        &self,
        org_id: Uuid,
        rule_id: Option<Uuid>,
        role_id: Option<Uuid>,
    ) -> Result<Vec<rules::Violation>, DomainError> {
        let set = self.organization.roles(org_id).await?;
        let mut stored = self.repository.all(org_id).await?;
        stored.retain(|r| rule_id.is_none_or(|id| id == r.id));
        let people = self.organization.people(org_id, role_id).await?;
        let accepted = self.repository.acceptances(org_id).await?;
        Ok(rules::violations(&set, &stored, &people, &accepted))
    }
}

impl<R, P, A> SegregationOfDuties for SegregationService<R, P, A>
where
    R: rules::SegregationRepository,
    P: rules::RolesAndPeople,
    A: AuditSink,
{
    async fn list(&self, caller: &Caller, page: PageRequest) -> Result<SodRulePage, DomainError> {
        let size = page.size();
        let cursor: Option<Cursor> = page.cursor()?;
        let after = cursor.map(|c| rules::RulePosition {
            name: c.name,
            id: c.id,
        });
        let rows = self
            .repository
            .page(caller.org_id(), after.as_ref(), i64::from(size) + 1)
            .await?;
        let page = Page::from_overfetch(rows, size, |r| Cursor {
            name: r.name.to_lowercase(),
            id: r.id,
        });
        Ok(SodRulePage {
            items: page.items.into_iter().map(dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn create(&self, caller: &Caller, cmd: SodRuleReq) -> Result<SodRule, DomainError> {
        let org_id = caller.org_id();
        let name = rules::rule_name(&cmd.name)?;
        let capabilities = rules::combination(&cmd.capabilities)?;
        let exempt_role_ids = match cmd.exempt_role_ids {
            Some(ids) => ids,
            None => vec![self.repository.owner_role(org_id).await?],
        };
        self.check_exempt(org_id, &exempt_role_ids).await?;
        let new = rules::NewRule {
            name,
            description: cmd.description.trim().to_string(),
            capabilities,
            exempt_role_ids,
            created_by: caller.user_id(),
        };
        let id = self.repository.insert(org_id, &new).await?;
        let summary = json!({"rule_id": id, "name": new.name, "capabilities": new.capabilities,
            "exempt_role_ids": new.exempt_role_ids});
        record(&self.audit, caller, "sod.rule_created", summary).await;
        Ok(dto(self.rule(org_id, id).await?))
    }

    async fn get(&self, caller: &Caller, rule_id: Uuid) -> Result<SodRule, DomainError> {
        Ok(dto(self.rule(caller.org_id(), rule_id).await?))
    }

    async fn update(
        &self,
        caller: &Caller,
        rule_id: Uuid,
        cmd: UpdateSodRuleReq,
    ) -> Result<SodRule, DomainError> {
        let org_id = caller.org_id();
        let before = self.rule(org_id, rule_id).await?;
        let change = rules::RuleChange {
            name: cmd.name.as_deref().map(rules::rule_name).transpose()?,
            description: cmd.description.map(|d| d.trim().to_string()),
            capabilities: cmd
                .capabilities
                .as_deref()
                .map(rules::combination)
                .transpose()?,
            exempt_role_ids: cmd.exempt_role_ids,
        };
        if let Some(ids) = &change.exempt_role_ids {
            self.check_exempt(org_id, ids).await?;
        }
        self.repository.change(org_id, rule_id, &change).await?;
        let after = self.rule(org_id, rule_id).await?;
        let summary =
            json!({"rule_id": rule_id, "before": audited(&before), "after": audited(&after)});
        record(&self.audit, caller, "sod.rule_updated", summary).await;
        Ok(dto(after))
    }

    async fn delete(&self, caller: &Caller, rule_id: Uuid) -> Result<(), DomainError> {
        let before = self.rule(caller.org_id(), rule_id).await?;
        self.repository.delete(caller.org_id(), rule_id).await?;
        let summary =
            json!({"rule_id": rule_id, "name": before.name, "capabilities": before.capabilities});
        record(&self.audit, caller, "sod.rule_deleted", summary).await;
        Ok(())
    }

    async fn violations(
        &self,
        caller: &Caller,
        query: SodViolationQuery,
    ) -> Result<SodViolationPage, DomainError> {
        let found = self
            .found(caller.org_id(), query.rule_id, query.role_id)
            .await?;
        Ok(SodViolationPage {
            total: found.len(),
            unaccepted: found.iter().filter(|v| v.accepted.is_none()).count(),
            items: found.into_iter().map(violation_dto).collect(),
        })
    }

    async fn accept_risk(
        &self,
        caller: &Caller,
        rule_id: Uuid,
        cmd: RiskAcceptanceReq,
    ) -> Result<RiskAcceptance, DomainError> {
        let org_id = caller.org_id();
        self.rule(org_id, rule_id).await?;
        let justification = rules::justification(&cmd.justification)?;
        let found = self.found(org_id, Some(rule_id), None).await?;
        let violation = found
            .into_iter()
            .find(|v| v.person.user_id == cmd.user_id)
            .ok_or_else(rules::not_violating)?;
        let new = rules::NewAcceptance {
            rule_id,
            user_id: cmd.user_id,
            role_id: violation.person.role_id,
            justification,
            accepted_by: caller.user_id(),
        };
        let accepted_at = self.repository.accept(&new).await?;
        let summary = json!({"rule_id": rule_id, "user_id": new.user_id, "role_id": new.role_id,
            "justification": new.justification});
        record(&self.audit, caller, "sod.risk_accepted", summary).await;
        Ok(RiskAcceptance {
            rule_id,
            user_id: new.user_id,
            role_id: new.role_id,
            justification: new.justification,
            accepted_by: Some(new.accepted_by),
            accepted_by_name: None,
            accepted_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use delonix_meet_domain::identity::authorization::{RoleDef, RoleSet, SystemRole};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const OWNER: Uuid = Uuid::from_u128(1);
    const ADMIN: Uuid = Uuid::from_u128(2);
    const MEMBER: Uuid = Uuid::from_u128(3);
    const GUEST: Uuid = Uuid::from_u128(4);

    struct World {
        org: Uuid,
        rules: Mutex<Vec<rules::StoredRule>>,
        people: Mutex<Vec<rules::Person>>,
        accepted: Mutex<Vec<rules::Acceptance>>,
    }

    impl World {
        fn new() -> Self {
            let person = |n: u128, role_id| rules::Person {
                user_id: Uuid::from_u128(n),
                username: format!("p{n}"),
                email: format!("p{n}@kaeso.ao"),
                role_id,
                department_id: None,
            };
            Self {
                org: Uuid::new_v4(),
                rules: Mutex::default(),
                people: Mutex::new(vec![
                    person(10, OWNER),
                    person(11, ADMIN),
                    person(12, MEMBER),
                ]),
                accepted: Mutex::default(),
            }
        }
    }

    #[async_trait::async_trait]
    impl rules::SegregationRepository for &World {
        async fn page(
            &self,
            org_id: Uuid,
            _: Option<&rules::RulePosition>,
            _: i64,
        ) -> Result<Vec<rules::StoredRule>, DomainError> {
            rules::SegregationRepository::all(self, org_id).await
        }
        async fn all(&self, org_id: Uuid) -> Result<Vec<rules::StoredRule>, DomainError> {
            let mut all = self.rules.lock().unwrap().clone();
            all.retain(|r| r.org_id == org_id);
            Ok(all)
        }
        async fn find(
            &self,
            org_id: Uuid,
            id: Uuid,
        ) -> Result<Option<rules::StoredRule>, DomainError> {
            let all = rules::SegregationRepository::all(self, org_id).await?;
            Ok(all.into_iter().find(|r| r.id == id))
        }
        async fn insert(&self, org_id: Uuid, new: &rules::NewRule) -> Result<Uuid, DomainError> {
            let id = Uuid::new_v4();
            self.rules.lock().unwrap().push(rules::StoredRule {
                id,
                org_id,
                name: new.name.clone(),
                description: new.description.clone(),
                capabilities: new.capabilities.clone(),
                exempt_role_ids: new.exempt_role_ids.clone(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            });
            Ok(id)
        }
        async fn change(&self, _: Uuid, _: Uuid, _: &rules::RuleChange) -> Result<(), DomainError> {
            Ok(())
        }
        async fn delete(&self, _: Uuid, id: Uuid) -> Result<(), DomainError> {
            self.rules.lock().unwrap().retain(|r| r.id != id);
            Ok(())
        }
        async fn owner_role(&self, _: Uuid) -> Result<Uuid, DomainError> {
            Ok(OWNER)
        }
        async fn known_roles(&self, _: Uuid, ids: &[Uuid]) -> Result<i64, DomainError> {
            let known = [OWNER, ADMIN, MEMBER, GUEST];
            Ok(ids.iter().filter(|i| known.contains(i)).count() as i64)
        }
        async fn acceptances(&self, _: Uuid) -> Result<Vec<rules::Acceptance>, DomainError> {
            Ok(self.accepted.lock().unwrap().clone())
        }
        async fn accept(&self, new: &rules::NewAcceptance) -> Result<DateTime<Utc>, DomainError> {
            let accepted_at = Utc::now();
            self.accepted.lock().unwrap().push(rules::Acceptance {
                rule_id: new.rule_id,
                user_id: new.user_id,
                role_id: new.role_id,
                justification: new.justification.clone(),
                accepted_by: Some(new.accepted_by),
                accepted_by_name: None,
                accepted_at,
            });
            Ok(accepted_at)
        }
    }

    #[async_trait::async_trait]
    impl rules::RolesAndPeople for &World {
        async fn roles(&self, _: Uuid) -> Result<RoleSet, DomainError> {
            RoleSet::new(vec![
                RoleDef::system(OWNER, SystemRole::Owner),
                RoleDef::system(ADMIN, SystemRole::Admin),
                RoleDef::system(MEMBER, SystemRole::Member),
                RoleDef::system(GUEST, SystemRole::ExternalGuest),
            ])
        }
        async fn people(
            &self,
            _: Uuid,
            role_id: Option<Uuid>,
        ) -> Result<Vec<rules::Person>, DomainError> {
            let mut people = self.people.lock().unwrap().clone();
            people.retain(|p| role_id.is_none_or(|r| r == p.role_id));
            Ok(people)
        }
    }

    fn service(world: &World) -> SegregationService<&World, &World, RecordingAuditSink> {
        SegregationService {
            repository: world,
            organization: world,
            audit: RecordingAuditSink::default(),
        }
    }

    fn rule(exempt: Option<Vec<Uuid>>) -> SodRuleReq {
        SodRuleReq {
            name: " Contas e papéis ".into(),
            description: String::new(),
            capabilities: vec!["admin.manage_accounts".into(), "admin.manage_roles".into()],
            exempt_role_ids: exempt,
        }
    }

    fn accept(user_id: Uuid, justification: &str) -> RiskAcceptanceReq {
        RiskAcceptanceReq {
            user_id,
            justification: justification.into(),
        }
    }

    const ALL: SodViolationQuery = SodViolationQuery {
        rule_id: None,
        role_id: None,
    };

    #[tokio::test]
    async fn the_owner_is_exempt_unless_the_rule_says_otherwise() {
        let world = World::new();
        let s = service(&world);
        let caller = Caller::verified(OWNER, world.org);
        let made = s.create(&caller, rule(None)).await.unwrap();
        assert_eq!(made.name, "Contas e papéis");
        assert_eq!(made.exempt_role_ids, [OWNER]);
        let found = s.violations(&caller, ALL).await.unwrap();
        assert!(found.items.iter().all(|v| v.role_id != OWNER));
        s.create(&caller, rule(Some(vec![]))).await.unwrap();
        let found = s.violations(&caller, ALL).await.unwrap();
        assert!(found.items.iter().any(|v| v.role_id == OWNER));
        let foreign = s.create(&caller, rule(Some(vec![Uuid::new_v4()]))).await;
        assert_eq!(foreign.err().unwrap().code, "sod.unknown_role");
    }

    #[tokio::test]
    async fn an_accepted_risk_ends_when_the_person_changes_role() {
        let world = World::new();
        let s = service(&world);
        let caller = Caller::verified(OWNER, world.org);
        let id = s.create(&caller, rule(Some(vec![]))).await.unwrap().id;
        let owner = Uuid::from_u128(10);
        let short = s.accept_risk(&caller, id, accept(owner, " curta ")).await;
        assert_eq!(short.err().unwrap().code, "sod.justification_required");
        let text = "equipa de uma pessoa só";
        let clean = s
            .accept_risk(&caller, id, accept(Uuid::from_u128(12), text))
            .await;
        assert_eq!(clean.err().unwrap().code, "sod.not_violating");
        s.accept_risk(&caller, id, accept(owner, text))
            .await
            .unwrap();
        let of = |page: SodViolationPage| {
            let mine = page.items.into_iter().find(|v| v.user_id == owner);
            mine.unwrap().accepted.is_some()
        };
        assert!(of(s.violations(&caller, ALL).await.unwrap()));
        world.accepted.lock().unwrap()[0].role_id = ADMIN;
        assert!(!of(s.violations(&caller, ALL).await.unwrap()));
    }

    #[tokio::test]
    async fn a_rule_of_another_organization_does_not_exist() {
        let world = World::new();
        let s = service(&world);
        let id = s
            .create(&Caller::verified(OWNER, world.org), rule(None))
            .await
            .unwrap()
            .id;
        let other = Caller::verified(OWNER, Uuid::new_v4());
        let codes = [
            s.get(&other, id).await.err().unwrap().code,
            s.update(&other, id, UpdateSodRuleReq::default())
                .await
                .err()
                .unwrap()
                .code,
            s.delete(&other, id).await.err().unwrap().code,
            s.accept_risk(&other, id, accept(OWNER, "justificação longa"))
                .await
                .err()
                .unwrap()
                .code,
        ];
        assert_eq!(codes, ["sod.not_found"; 4]);
        assert_eq!(world.rules.lock().unwrap().len(), 1);
    }
}
