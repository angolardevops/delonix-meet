//! Atribuir um papel a uma pessoa.

use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::authorization::{validate_assignment, SystemRole};
use delonix_meet_domain::identity::{own_account, role as rules, role_write::RoleAssigner};
use delonix_meet_facade::role::{AssignRoleReq, RoleAssignment, RoleAssignments};
use delonix_meet_facade::Caller;
use seiva_core::ports::AuditSink;
use serde_json::json;
use uuid::Uuid;

use crate::bulk::record;

/// Sem escalada: ninguém dá um papel com o que não tem (ADR-0008 §5).
pub struct AssignmentGuard<R, H> {
    pub roles: R,
    pub holders: H,
}

impl<R: rules::RoleRepository, H: rules::RoleHolders> AssignmentGuard<R, H> {
    pub async fn check(&self, caller: &Caller, role_id: Uuid) -> Result<(), DomainError> {
        let (org_id, actor) = (caller.org_id(), caller.user_id());
        let subject = self.holders.subject(org_id, actor).await?;
        let subject = subject.ok_or_else(own_account::not_found)?;
        validate_assignment(&self.roles.load(org_id).await?.set, role_id, subject)
    }

    pub async fn check_system(&self, caller: &Caller, role: SystemRole) -> Result<(), DomainError> {
        let set = self.roles.load(caller.org_id()).await?.set;
        let role = set.by_system(role).ok_or_else(rules::not_found)?;
        self.check(caller, role.id).await
    }
}

pub struct RoleAssignmentService<R, H, G, A> {
    pub guard: AssignmentGuard<R, H>,
    pub assigner: G,
    pub audit: A,
}

impl<R, H, G, A> RoleAssignments for RoleAssignmentService<R, H, G, A>
where
    R: rules::RoleRepository,
    H: rules::RoleHolders,
    G: RoleAssigner,
    A: AuditSink,
{
    async fn assign(
        &self,
        caller: &Caller,
        user_id: Uuid,
        cmd: AssignRoleReq,
    ) -> Result<RoleAssignment, DomainError> {
        let (org_id, role_id) = (caller.org_id(), cmd.role_id);
        let before = self.guard.holders.subject(org_id, user_id).await?;
        let before = before.ok_or_else(|| DomainError::not_found("member.not_found"))?;
        self.guard.check(caller, role_id).await?;
        let changed = self.assigner.assign(org_id, user_id, role_id).await?;
        let set = self.guard.roles.load(org_id).await?.set;
        let name = |id: Uuid| set.get(id).map(|r| r.name.clone());
        let role_name = name(role_id).unwrap_or_default();
        if changed {
            let summary = json!({"user_id": user_id,
                "before": {"role_id": before.role_id, "role_name": name(before.role_id)},
                "after": {"role_id": role_id, "role_name": role_name}});
            record(&self.audit, caller, "member.role_changed", summary).await;
        }
        Ok(RoleAssignment {
            user_id,
            role_id,
            role_name,
            changed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::role::tests::{caller, World, ADMIN, ANA, MANAGER, MEMBER, OWNER};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Assigned(Mutex<Vec<Uuid>>);

    #[async_trait::async_trait]
    impl RoleAssigner for &Assigned {
        async fn assign(&self, _: Uuid, _: Uuid, role_id: Uuid) -> Result<bool, DomainError> {
            self.0.lock().unwrap().push(role_id);
            Ok(true)
        }
    }

    #[tokio::test]
    async fn nobody_hands_out_more_than_they_have() {
        let done = Assigned::default();
        let service = RoleAssignmentService {
            guard: AssignmentGuard {
                roles: World,
                holders: World,
            },
            assigner: &done,
            audit: RecordingAuditSink::default(),
        };
        let give = |role_id| AssignRoleReq { role_id };
        for (role, code) in [
            (OWNER, "role.owner_assignment"),
            (ADMIN, "authz.escalation"),
            (Uuid::new_v4(), "role.not_found"),
        ] {
            let refused = service.assign(&caller(ANA), OWNER, give(role)).await;
            assert_eq!(refused.err().unwrap().code, code);
        }
        let stranger = service
            .assign(&caller(OWNER), Uuid::new_v4(), give(MEMBER))
            .await;
        assert_eq!(stranger.err().unwrap().code, "member.not_found");
        assert!(done.0.lock().unwrap().is_empty());
        for (actor, role) in [(ANA, MANAGER), (OWNER, ADMIN), (OWNER, OWNER)] {
            let given = service.assign(&caller(actor), ANA, give(role)).await;
            assert!(given.unwrap().changed);
        }
        assert_eq!(*done.0.lock().unwrap(), [MANAGER, ADMIN, OWNER]);
    }
}
