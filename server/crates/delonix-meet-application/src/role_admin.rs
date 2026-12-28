//! Escrever os papéis personalizados.

use std::collections::BTreeMap;

use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::authorization::{
    validate_role_name, CapabilityValue, RoleDef, RoleScope, RoleSet, Subject,
};
use delonix_meet_domain::identity::{
    own_account, role as stored, role_write as rules, segregation::SegregationRepository,
};
use delonix_meet_facade::role::{
    CreateRoleReq, DeleteRoleQuery, DuplicateRoleReq, LimitsReq, PutCapabilitiesReq, Role,
    RoleCapabilities, RoleWithWarnings, Roles, RolesAdmin, ScopeReq, UpdateRoleReq,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::AuditSink;
use serde_json::json;
use uuid::Uuid;

use crate::{bulk::record, role::RoleService};

const MAX_COPIES: usize = 50;

pub struct RoleAdminService<R, H, S, A, W> {
    pub roles: RoleService<R, H, S, A>,
    pub writer: W,
}

fn limits(l: &LimitsReq) -> rules::RequestedLimits {
    rules::RequestedLimits {
        max_simultaneous_destinations: l.max_simultaneous_destinations,
        max_external_guests_per_month: l.max_external_guests_per_month,
        max_session_minutes: l.max_session_minutes,
        max_resolution_p: l.max_resolution_p,
    }
}

fn audited(r: &Role) -> serde_json::Value {
    json!({
        "name": r.name, "description": r.description, "inherits_from": r.inherits_from,
        "scope": r.scope.kind, "department_id": r.scope.department_id, "odoo_group": r.odoo_group,
        "max_simultaneous_destinations": r.limits.max_simultaneous_destinations.value,
        "max_external_guests_per_month": r.limits.max_external_guests_per_month.value,
    })
}

fn written(values: &rules::Values) -> BTreeMap<&'static str, &'static str> {
    let explicit = values
        .iter()
        .filter(|(_, v)| **v != CapabilityValue::Inherit);
    explicit.map(|(c, v)| (c.as_str(), v.as_str())).collect()
}

impl<R, H, S, A, W> RoleAdminService<R, H, S, A, W>
where
    R: stored::RoleRepository,
    H: stored::RoleHolders,
    S: SegregationRepository,
    A: AuditSink,
    W: rules::RoleWriter,
{
    async fn actor(&self, caller: &Caller) -> Result<Subject, DomainError> {
        let (org_id, user_id) = (caller.org_id(), caller.user_id());
        let subject = self.roles.holders.subject(org_id, user_id).await?;
        subject.ok_or_else(own_account::not_found)
    }

    async fn scope(&self, org_id: Uuid, asked: &ScopeReq) -> Result<RoleScope, DomainError> {
        let scope = rules::scope(&asked.kind, asked.department_id)?;
        if let Some(id) = scope.department_id() {
            if !self.writer.department_exists(org_id, id).await? {
                return Err(DomainError::not_found("department.not_found"));
            }
        }
        Ok(scope)
    }

    /// O nome da cópia: o pedido, ou «X (cópia)», «X (cópia) 2»…
    async fn copy_name(
        &self,
        org_id: Uuid,
        source: &RoleDef,
        wanted: Option<&str>,
    ) -> Result<String, DomainError> {
        if let Some(wanted) = wanted {
            let name = validate_role_name(wanted)?;
            if self.writer.name_taken(org_id, &name).await? {
                return Err(rules::duplicate_name());
            }
            return Ok(name);
        }
        let base = format!("{} (cópia)", source.name);
        let mut name = base.clone();
        for i in 2..MAX_COPIES {
            if !self.writer.name_taken(org_id, &name).await? {
                break;
            }
            name = format!("{base} {i}");
        }
        Ok(name)
    }

    async fn view(&self, caller: &Caller, role_id: Uuid) -> Result<RoleWithWarnings, DomainError> {
        let role = self.roles.get(caller, role_id).await?;
        let set = self.set(caller.org_id()).await?;
        let warnings = self.roles.warnings(caller.org_id(), &set, role_id).await?;
        Ok(RoleWithWarnings { role, warnings })
    }

    async fn set(&self, org_id: Uuid) -> Result<RoleSet, DomainError> {
        Ok(self.roles.repository.load(org_id).await?.set)
    }

    async fn audit(&self, caller: &Caller, action: &str, summary: serde_json::Value) {
        record(&self.roles.audit, caller, action, summary).await;
    }
}

impl<R, H, S, A, W> RolesAdmin for RoleAdminService<R, H, S, A, W>
where
    R: stored::RoleRepository,
    H: stored::RoleHolders,
    S: SegregationRepository,
    A: AuditSink,
    W: rules::RoleWriter,
{
    async fn create(
        &self,
        caller: &Caller,
        cmd: CreateRoleReq,
    ) -> Result<RoleWithWarnings, DomainError> {
        let org_id = caller.org_id();
        let actor = self.actor(caller).await?;
        let name = validate_role_name(&cmd.name)?;
        let values = rules::values(&cmd.capabilities)?;
        let limits = rules::limits(limits(&cmd.limits.unwrap_or_default()))?;
        let set = self.set(org_id).await?;
        let mut def = RoleDef {
            id: Uuid::new_v4(),
            name,
            system: None,
            inherits_from: Some(cmd.inherits_from.unwrap_or(set.member_role())),
            scope: RoleScope::Organization,
            values,
            limits,
        };
        rules::check_write(&set, &def, actor)?;
        if let Some(scope) = &cmd.scope {
            def.scope = self.scope(org_id, scope).await?;
        }
        let after = rules::with_role(&set, def.clone())?;
        let odoo_group = rules::odoo_group(&after, def.id, actor, cmd.odoo_group.as_deref())?;
        let new = rules::NewRole {
            def,
            description: cmd.description.trim().to_string(),
            odoo_group,
        };
        self.writer.insert(org_id, &new, caller.user_id()).await?;
        let def = new.def;
        let summary = json!({"role_id": def.id, "name": def.name,
            "inherits_from": def.inherits_from, "scope": def.scope.kind(),
            "department_id": def.scope.department_id(), "capabilities": cmd.capabilities,
            "odoo_group": cmd.odoo_group});
        self.audit(caller, "role.created", summary).await;
        self.view(caller, def.id).await
    }

    async fn update(
        &self,
        caller: &Caller,
        role_id: Uuid,
        cmd: UpdateRoleReq,
    ) -> Result<RoleWithWarnings, DomainError> {
        let org_id = caller.org_id();
        let actor = self.actor(caller).await?;
        let before = self.roles.get(caller, role_id).await?;
        let set = self.set(org_id).await?;
        let mut def = rules::custom(&set, role_id)?.clone();
        let name = cmd.name.as_deref().map(validate_role_name).transpose()?;
        let asked = cmd.limits.as_ref().map(limits);
        let mut change = rules::RoleChange {
            name,
            description: cmd.description.map(|d| d.trim().to_string()),
            inherits_from: cmd.inherits_from,
            limits: asked.map(rules::limits).transpose()?,
            ..Default::default()
        };
        if cmd.inherits_from.is_some() {
            def.inherits_from = cmd.inherits_from;
            rules::check_write(&set, &def, actor)?;
        }
        if let Some(scope) = &cmd.scope {
            def.scope = self.scope(org_id, scope).await?;
            change.scope = Some(def.scope);
        }
        if let Some(name) = &change.name {
            def.name.clone_from(name);
        }
        if let Some(group) = &cmd.odoo_group {
            let after = rules::with_role(&set, def)?;
            let group = rules::odoo_group(&after, role_id, actor, Some(group))?;
            change.odoo_group = Some(group);
        }
        self.writer
            .change(org_id, role_id, &change, caller.user_id())
            .await?;
        let after = self.view(caller, role_id).await?;
        let summary = json!({"role_id": role_id, "before": audited(&before),
            "after": audited(&after.role)});
        self.audit(caller, "role.updated", summary).await;
        Ok(after)
    }

    async fn delete(
        &self,
        caller: &Caller,
        role_id: Uuid,
        query: DeleteRoleQuery,
    ) -> Result<(), DomainError> {
        let org_id = caller.org_id();
        let actor = self.actor(caller).await?;
        let set = self.set(org_id).await?;
        let role = rules::custom(&set, role_id)?;
        rules::ensure_no_children(&set, role_id)?;
        let counts = self.roles.holders.counts(org_id).await?;
        let people = counts.get(&role_id).copied().unwrap_or(0);
        let invitations = self.writer.pending_invitations(org_id, role_id).await?;
        let asked = query.reassign_to;
        let to = rules::reassignment(&set, role_id, actor, (people, invitations), asked)?;
        let moved = self.writer.delete(org_id, role_id, to).await?;
        let summary = json!({"role_id": role_id, "name": role.name, "reassign_to": asked,
            "moved_user_ids": moved, "moved_invitations": invitations});
        self.audit(caller, "role.deleted", summary).await;
        Ok(())
    }

    async fn duplicate(
        &self,
        caller: &Caller,
        role_id: Uuid,
        cmd: DuplicateRoleReq,
    ) -> Result<RoleWithWarnings, DomainError> {
        let org_id = caller.org_id();
        let actor = self.actor(caller).await?;
        let roles = self.roles.repository.load(org_id).await?;
        let source = roles.find(role_id).ok_or_else(stored::not_found)?;
        let mut def = RoleDef {
            id: Uuid::new_v4(),
            system: None,
            inherits_from: source.def.inherits_from.or(Some(roles.set.member_role())),
            values: rules::copied_values(&source.def)?,
            ..source.def.clone()
        };
        rules::check_write(&roles.set, &def, actor)?;
        def.name = self
            .copy_name(org_id, &source.def, cmd.name.as_deref())
            .await?;
        // O grupo do Odoo não se copia: cada um liga-se a um só papel.
        let new = rules::NewRole {
            def,
            description: source.description.clone(),
            odoo_group: None,
        };
        self.writer.insert(org_id, &new, caller.user_id()).await?;
        let id = new.def.id;
        let summary = json!({"role_id": id, "from_role_id": role_id, "name": new.def.name});
        self.audit(caller, "role.duplicated", summary).await;
        self.view(caller, id).await
    }

    async fn put_capabilities(
        &self,
        caller: &Caller,
        role_id: Uuid,
        cmd: PutCapabilitiesReq,
    ) -> Result<RoleCapabilities, DomainError> {
        let org_id = caller.org_id();
        let actor = self.actor(caller).await?;
        let values = rules::values(&cmd.values)?;
        let set = self.set(org_id).await?;
        let current = rules::custom(&set, role_id)?;
        let mut def = current.clone();
        def.values = values;
        rules::check_write(&set, &def, actor)?;
        self.writer
            .set_values(org_id, role_id, &def.values, caller.user_id())
            .await?;
        let summary = json!({"role_id": role_id, "before": written(&current.values),
            "after": written(&def.values)});
        self.audit(caller, "role.capabilities_updated", summary)
            .await;
        self.roles.capabilities(caller, role_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::role::tests::{
        caller, service, NoRules, World, ADMIN, GUEST, MANAGER, MEMBER, OWNER,
    };
    use rules::RoleWriter;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Writes {
        made: Mutex<Vec<rules::NewRole>>,
        changed: Mutex<Vec<rules::RoleChange>>,
        deleted: Mutex<Vec<(Uuid, Option<Uuid>)>>,
    }

    impl Writes {
        fn count(&self) -> usize {
            self.made.lock().unwrap().len()
                + self.changed.lock().unwrap().len()
                + self.deleted.lock().unwrap().len()
        }
    }

    #[async_trait::async_trait]
    impl RoleWriter for &Writes {
        async fn department_exists(&self, _: Uuid, _: Uuid) -> Result<bool, DomainError> {
            Ok(false)
        }
        async fn name_taken(&self, _: Uuid, name: &str) -> Result<bool, DomainError> {
            Ok(name.ends_with("(cópia)"))
        }
        async fn pending_invitations(&self, _: Uuid, _: Uuid) -> Result<i64, DomainError> {
            Ok(1)
        }
        async fn insert(&self, _: Uuid, r: &rules::NewRole, _: Uuid) -> Result<(), DomainError> {
            self.made.lock().unwrap().push(r.clone());
            Ok(())
        }
        async fn change(
            &self,
            _: Uuid,
            _: Uuid,
            change: &rules::RoleChange,
            _: Uuid,
        ) -> Result<(), DomainError> {
            self.changed.lock().unwrap().push(change.clone());
            Ok(())
        }
        async fn set_values(
            &self,
            _: Uuid,
            _: Uuid,
            _: &rules::Values,
            _: Uuid,
        ) -> Result<(), DomainError> {
            self.changed
                .lock()
                .unwrap()
                .push(rules::RoleChange::default());
            Ok(())
        }
        async fn delete(
            &self,
            _: Uuid,
            role_id: Uuid,
            to: Option<Uuid>,
        ) -> Result<Vec<Uuid>, DomainError> {
            self.deleted.lock().unwrap().push((role_id, to));
            Ok(vec![])
        }
    }

    type Tested<'a> = RoleAdminService<World, World, NoRules, RecordingAuditSink, &'a Writes>;

    fn admin(writes: &Writes) -> Tested<'_> {
        RoleAdminService {
            roles: service(),
            writer: writes,
        }
    }

    fn new_role(capability: &str, group: Option<&str>) -> CreateRoleReq {
        CreateRoleReq {
            name: "Auditor".into(),
            description: String::new(),
            inherits_from: None,
            scope: None,
            limits: None,
            odoo_group: group.map(String::from),
            capabilities: BTreeMap::from([(capability.to_string(), "allow".to_string())]),
        }
    }

    #[tokio::test]
    async fn nobody_writes_a_role_with_what_they_do_not_have() {
        let writes = Writes::default();
        let s = admin(&writes);
        // A Ana é gestora só das Vendas: na organização não gere contas nem papéis.
        let ana = caller(crate::role::tests::ANA);
        for capability in ["admin.manage_roles", "admin.manage_accounts"] {
            let refused = s.create(&ana, new_role(capability, None)).await;
            assert_eq!(refused.err().unwrap().code, "authz.escalation");
        }
        let column = PutCapabilitiesReq {
            values: BTreeMap::from([("admin.manage_roles".into(), "allow".into())]),
        };
        let refused = s.put_capabilities(&ana, MANAGER, column).await;
        assert_eq!(refused.err().unwrap().code, "authz.escalation");
        assert_eq!(writes.count(), 0);
    }

    #[tokio::test]
    async fn a_group_is_checked_against_the_role_as_it_will_be() {
        let writes = Writes::default();
        let s = admin(&writes);
        // Quem herda do Administrador recebe o que ele pode, sem o escrever.
        let ana = caller(crate::role::tests::ANA);
        let mut role = new_role("admin.manage_roles", Some("base.group_x"));
        role.capabilities.clear();
        role.inherits_from = Some(ADMIN);
        let refused = s.create(&ana, role).await;
        assert_eq!(refused.err().unwrap().code, "authz.escalation");
        assert_eq!(writes.count(), 0);
    }

    #[tokio::test]
    async fn a_system_role_neither_changes_nor_goes_away() {
        let writes = Writes::default();
        let (s, owner) = (admin(&writes), caller(OWNER));
        for role in [OWNER, ADMIN, MEMBER, GUEST] {
            let codes = [
                s.update(&owner, role, UpdateRoleReq::default())
                    .await
                    .err()
                    .unwrap()
                    .code,
                s.delete(&owner, role, DeleteRoleQuery { reassign_to: None })
                    .await
                    .err()
                    .unwrap()
                    .code,
            ];
            assert_eq!(codes, ["role.system_immutable"; 2]);
        }
        assert_eq!(writes.count(), 0);
    }

    #[tokio::test]
    async fn a_role_with_people_needs_somewhere_to_send_them() {
        let writes = Writes::default();
        let (s, owner) = (admin(&writes), caller(OWNER));
        for (to, code) in [
            (None, "role.reassignment_required"),
            (Some(MANAGER), "role.reassign_to_self"),
            (Some(Uuid::new_v4()), "role.not_found"),
        ] {
            let query = DeleteRoleQuery { reassign_to: to };
            let refused = s.delete(&owner, MANAGER, query).await;
            assert_eq!(refused.err().unwrap().code, code);
        }
        let query = DeleteRoleQuery {
            reassign_to: Some(MEMBER),
        };
        s.delete(&owner, MANAGER, query).await.unwrap();
        assert_eq!(*writes.deleted.lock().unwrap(), [(MANAGER, Some(MEMBER))]);
    }

    #[tokio::test]
    async fn a_copy_never_carries_what_only_system_roles_have() {
        let writes = Writes::default();
        let (s, owner) = (admin(&writes), caller(OWNER));
        let refused = s.duplicate(&owner, OWNER, DuplicateRoleReq::default());
        assert_eq!(refused.await.err().unwrap().code, "role.duplicate_owner");
        let _ = s
            .duplicate(&owner, ADMIN, DuplicateRoleReq::default())
            .await;
        let made = writes.made.lock().unwrap();
        let copy = &made[0].def;
        assert!(copy.system.is_none());
        assert!(copy.name.ends_with("(cópia) 2"));
        assert!(!copy.values.is_empty());
        assert!(copy.values.keys().all(|c| !c.info().system_only));
    }
}
