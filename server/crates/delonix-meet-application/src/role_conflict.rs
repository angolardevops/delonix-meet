//! Casos de uso dos conflitos de papel vindos do Odoo.

use chrono::{DateTime, Utc};
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::identity::role_conflict as rules;
use delonix_meet_facade::role_conflict::{
    ConflictQuery, ResolveConflictReq, RoleConflict, RoleConflictPage, RoleConflicts,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::AuditSink;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::bulk::record;

pub struct RoleConflictService<R, G, A> {
    pub repository: R,
    pub roles: G,
    pub audit: A,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    at: DateTime<Utc>,
    id: Uuid,
}

fn dto(r: rules::RoleConflict) -> RoleConflict {
    RoleConflict {
        id: r.id,
        org_id: r.org_id,
        user_id: r.user_id,
        username: r.username,
        email: r.email,
        current_role_id: r.current_role_id,
        proposed_role_ids: r.proposed_role_ids,
        odoo_groups: r.odoo_groups,
        status: r.status,
        decision: r.decision,
        applied_role_id: r.applied_role_id,
        resolved_by: r.resolved_by,
        resolved_at: r.resolved_at,
        created_at: r.created_at,
    }
}

impl<R: rules::RoleConflictRepository, G, A> RoleConflictService<R, G, A> {
    async fn conflict(&self, org_id: Uuid, id: Uuid) -> Result<rules::RoleConflict, DomainError> {
        let found = self.repository.find(org_id, id).await?;
        found.ok_or_else(rules::not_found)
    }
}

impl<R, G, A> RoleConflicts for RoleConflictService<R, G, A>
where
    R: rules::RoleConflictRepository,
    G: rules::RoleGrants,
    A: AuditSink,
{
    async fn list(
        &self,
        caller: &Caller,
        query: ConflictQuery,
    ) -> Result<RoleConflictPage, DomainError> {
        let status = rules::status_filter(query.status)?;
        let page = PageRequest {
            page_size: query.page_size,
            page_token: query.page_token,
        };
        let size = page.size();
        let cursor: Option<Cursor> = page.cursor()?;
        let after = cursor.map(|c| rules::ConflictPosition { at: c.at, id: c.id });
        let rows = self
            .repository
            .page(caller.org_id(), &status, after, i64::from(size) + 1)
            .await?;
        let page = Page::from_overfetch(rows, size, |c| Cursor {
            at: c.created_at,
            id: c.id,
        });
        Ok(RoleConflictPage {
            items: page.items.into_iter().map(dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn resolve(
        &self,
        caller: &Caller,
        conflict_id: Uuid,
        cmd: ResolveConflictReq,
    ) -> Result<RoleConflict, DomainError> {
        let (org_id, actor) = (caller.org_id(), caller.user_id());
        let conflict = self.conflict(org_id, conflict_id).await?;
        let applied = rules::decide(&conflict, &cmd.decision, cmd.role_id)?;
        if let Some(role) = applied {
            self.roles.ensure_can_assign(org_id, actor, role).await?;
            self.roles.apply(org_id, conflict.user_id, role).await?;
        }
        let how = rules::Resolution {
            decision: cmd.decision,
            applied_role_id: applied,
            resolved_by: actor,
        };
        if !self.repository.close(org_id, conflict_id, &how).await? {
            return Err(rules::not_pending());
        }
        let summary = json!({"conflict_id": conflict_id, "user_id": conflict.user_id,
            "decision": how.decision, "before_role_id": conflict.current_role_id,
            "applied_role_id": applied});
        record(&self.audit, caller, "role_conflict.resolved", summary).await;
        Ok(dto(self.conflict(org_id, conflict_id).await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const SALES: Uuid = Uuid::from_u128(1);
    const LEGAL: Uuid = Uuid::from_u128(2);

    struct World {
        conflict: Mutex<rules::RoleConflict>,
        applied: Mutex<Vec<Uuid>>,
        may_assign: bool,
    }

    impl World {
        fn new(proposed: &[Uuid]) -> Self {
            Self {
                conflict: Mutex::new(rules::RoleConflict {
                    id: Uuid::new_v4(),
                    org_id: Uuid::new_v4(),
                    user_id: Uuid::new_v4(),
                    username: "Rui".into(),
                    email: "rui@kaeso.ao".into(),
                    current_role_id: Uuid::new_v4(),
                    proposed_role_ids: proposed.to_vec(),
                    odoo_groups: vec![],
                    status: rules::PENDING.into(),
                    decision: None,
                    applied_role_id: None,
                    resolved_by: None,
                    resolved_at: None,
                    created_at: Utc::now(),
                }),
                applied: Mutex::default(),
                may_assign: true,
            }
        }

        async fn resolve(
            &self,
            decision: &str,
            role_id: Option<Uuid>,
        ) -> Result<RoleConflict, DomainError> {
            let c = self.conflict.lock().unwrap().clone();
            let service = RoleConflictService {
                repository: self,
                roles: self,
                audit: RecordingAuditSink::default(),
            };
            let cmd = ResolveConflictReq {
                decision: decision.into(),
                role_id,
            };
            let caller = Caller::verified(Uuid::new_v4(), c.org_id);
            service.resolve(&caller, c.id, cmd).await
        }
    }

    #[async_trait::async_trait]
    impl rules::RoleConflictRepository for &World {
        async fn page(
            &self,
            _: Uuid,
            _: &str,
            _: Option<rules::ConflictPosition>,
            _: i64,
        ) -> Result<Vec<rules::RoleConflict>, DomainError> {
            Ok(vec![])
        }
        async fn find(
            &self,
            org_id: Uuid,
            id: Uuid,
        ) -> Result<Option<rules::RoleConflict>, DomainError> {
            let c = self.conflict.lock().unwrap().clone();
            Ok((c.org_id == org_id && c.id == id).then_some(c))
        }
        async fn close(
            &self,
            _: Uuid,
            _: Uuid,
            how: &rules::Resolution,
        ) -> Result<bool, DomainError> {
            let mut c = self.conflict.lock().unwrap();
            c.status = "resolved".into();
            c.applied_role_id = how.applied_role_id;
            Ok(true)
        }
    }

    #[async_trait::async_trait]
    impl rules::RoleGrants for &World {
        async fn ensure_can_assign(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<(), DomainError> {
            match self.may_assign {
                true => Ok(()),
                false => Err(DomainError::forbidden("authz.escalation")),
            }
        }
        async fn apply(&self, _: Uuid, _: Uuid, role_id: Uuid) -> Result<(), DomainError> {
            self.applied.lock().unwrap().push(role_id);
            Ok(())
        }
    }

    #[tokio::test]
    async fn only_a_proposed_role_is_applied_and_only_once() {
        let world = World::new(&[SALES, LEGAL]);
        for (decision, role, code) in [
            ("apply_proposed", None, "role_conflict.role_required"),
            (
                "apply_proposed",
                Some(Uuid::new_v4()),
                "role_conflict.role_required",
            ),
            ("outra", Some(SALES), "role_conflict.invalid_decision"),
        ] {
            let refused = world.resolve(decision, role).await;
            assert_eq!(refused.err().unwrap().code, code);
        }
        let done = world.resolve("apply_proposed", Some(LEGAL)).await.unwrap();
        assert_eq!(done.applied_role_id, Some(LEGAL));
        let again = world.resolve("apply_proposed", Some(SALES)).await;
        assert_eq!(again.err().unwrap().code, "role_conflict.not_pending");
        assert_eq!(*world.applied.lock().unwrap(), [LEGAL]);
    }

    #[tokio::test]
    async fn who_cannot_give_the_role_leaves_the_conflict_open() {
        let mut world = World::new(&[SALES]);
        world.may_assign = false;
        let refused = world.resolve("apply_proposed", None).await;
        assert_eq!(refused.err().unwrap().code, "authz.escalation");
        assert_eq!(world.conflict.lock().unwrap().status, rules::PENDING);
        let kept = world.resolve("keep_current", None).await.unwrap();
        assert_eq!(kept.applied_role_id, None);
        assert!(world.applied.lock().unwrap().is_empty());
    }
}
