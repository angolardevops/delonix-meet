//! Ler os papéis, a matriz de permissões e o que cada pessoa pode.

use std::collections::{BTreeMap, HashMap};

use delonix_meet_core::{
    page::{encode_cursor, PageRequest},
    DomainError,
};
use delonix_meet_domain::identity::authorization::{
    self as authz, Capability, CapabilityValue, EffectiveValues, ResourceScope, RoleSet,
};
use delonix_meet_domain::identity::{
    own_account, role as rules, segregation::SegregationRepository,
};
use delonix_meet_facade::role::{
    EvaluationItem, EvaluationReq, EvaluationResult, LimitDto, MatrixRole, MatrixRow,
    MyCapabilities, MyCapability, OdooSyncDto, PermissionMatrix, Role, RoleCapabilities,
    RoleCapabilityRow, RoleLimitsDto, RolePage, RoleRef, RoleScopeDto, Roles, SodWarning,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::{AuditEntry, AuditSink};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::bulk::record;

pub struct RoleService<R, H, S, A> {
    pub repository: R,
    pub holders: H,
    pub segregation: S,
    pub audit: A,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    name: String,
    id: Uuid,
}

fn limit(value: Option<i32>, effective: Option<i32>) -> LimitDto {
    LimitDto {
        value,
        effective,
        enforced: true,
    }
}

fn not_enforced() -> LimitDto {
    LimitDto {
        value: None,
        effective: None,
        enforced: false,
    }
}

fn dto(r: &rules::StoredRole, sync: Option<rules::GroupSync>, member_count: i64) -> Role {
    let (own, effective) = (&r.def.limits, &r.effective_limits);
    let synced = |(group, s): (&String, rules::GroupSync)| OdooSyncDto {
        group: group.clone(),
        total: s.total,
        synced: s.synced,
    };
    Role {
        id: r.def.id,
        key: r.def.system.map(|s| s.key().to_string()),
        name: r.def.name.clone(),
        description: r.description.clone(),
        system: r.def.system.is_some(),
        inherits_from: r.def.inherits_from,
        scope: RoleScopeDto {
            kind: r.def.scope.kind().to_string(),
            department_id: r.def.scope.department_id(),
            department_name: r.department_name.clone(),
        },
        limits: RoleLimitsDto {
            max_simultaneous_destinations: limit(
                own.max_simultaneous_destinations,
                effective.max_simultaneous_destinations,
            ),
            max_external_guests_per_month: limit(
                own.max_external_guests_per_month,
                effective.max_external_guests_per_month,
            ),
            max_session_minutes: not_enforced(),
            max_resolution_p: not_enforced(),
        },
        odoo_group: r.odoo_group.clone(),
        odoo_sync: r.odoo_group.as_ref().zip(sync).map(synced),
        member_count,
        updated_at: r.updated_at,
        updated_by_name: r.updated_by_name.clone(),
    }
}

fn capability_rows(set: &RoleSet, role: &rules::StoredRole) -> Vec<RoleCapabilityRow> {
    let effective = authz::effective_for_role(set, role.def.id);
    let row = |c: Capability| {
        let info = c.info();
        let locked_reason = if role.def.system.is_some() {
            Some("system_role")
        } else if info.system_only {
            Some("system_only")
        } else if !info.enforced {
            Some("not_enforced")
        } else {
            None
        };
        RoleCapabilityRow {
            capability: info.code,
            value: role.def.value(c).as_str(),
            organization: effective[&c].organization.as_str(),
            own_department: effective[&c].own_department.as_str(),
            locked: locked_reason.is_some(),
            locked_reason,
        }
    };
    Capability::ALL.into_iter().map(row).collect()
}

fn csv_field(s: &str) -> String {
    // Fórmulas não se interpretam ao abrir numa folha de cálculo.
    let s = if s.starts_with(['=', '+', '-', '@']) {
        format!("'{s}")
    } else {
        s.to_string()
    };
    if s.contains([',', '"', '\n', ';']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

type Effective = HashMap<Uuid, BTreeMap<Capability, EffectiveValues>>;

fn effective(roles: &rules::OrgRoles) -> Effective {
    let ids = roles.stored.iter().map(|r| r.def.id);
    ids.map(|id| (id, authz::effective_for_role(&roles.set, id)))
        .collect()
}

fn csv(roles: &rules::OrgRoles) -> String {
    let decisions = effective(roles);
    let mut out = String::from("\u{feff}grupo,capacidade,codigo,imposta");
    for r in &roles.stored {
        out.push(',');
        out.push_str(&csv_field(&r.def.name));
    }
    out.push('\n');
    for c in Capability::ALL {
        let info = c.info();
        let enforced = if info.enforced { "sim" } else { "não" };
        let (group, label) = (csv_field(info.group_label), csv_field(info.label));
        out.push_str(&format!("{group},{label},{},{enforced}", info.code));
        for r in &roles.stored {
            out.push(',');
            match r.def.value(c) {
                CapabilityValue::Inherit => {
                    let decision = decisions[&r.def.id][&c].organization.as_str();
                    out.push_str(&format!("inherit ({decision})"));
                }
                value => out.push_str(value.as_str()),
            }
        }
        out.push('\n');
    }
    out
}

impl<R, H, S, A> RoleService<R, H, S, A>
where
    R: rules::RoleRepository,
    H: rules::RoleHolders,
    S: SegregationRepository,
{
    async fn view(
        &self,
        org_id: Uuid,
        role: &rules::StoredRole,
        counts: &HashMap<Uuid, i64>,
    ) -> Result<Role, DomainError> {
        let id = role.def.id;
        let sync = match &role.odoo_group {
            Some(group) => Some(self.holders.group_sync(org_id, group, id).await?),
            None => None,
        };
        Ok(dto(role, sync, counts.get(&id).copied().unwrap_or(0)))
    }

    /// As regras de segregação que o papel, sozinho, já viola.
    pub(crate) async fn warnings(
        &self,
        org_id: Uuid,
        set: &RoleSet,
        role_id: Uuid,
    ) -> Result<Vec<SodWarning>, DomainError> {
        let stored = self.segregation.all(org_id).await?;
        let violated = rules::violated_alone(set, stored, role_id).into_iter();
        Ok(violated
            .map(|rule| SodWarning {
                code: "sod.role_grants_combination",
                rule_id: rule.id,
                rule_name: rule.name,
            })
            .collect())
    }
}

impl<R, H, S, A> Roles for RoleService<R, H, S, A>
where
    R: rules::RoleRepository,
    H: rules::RoleHolders,
    S: SegregationRepository,
    A: AuditSink,
{
    async fn list(&self, caller: &Caller, page: PageRequest) -> Result<RolePage, DomainError> {
        let org_id = caller.org_id();
        let size = page.size() as usize;
        let cursor: Option<Cursor> = page.cursor()?;
        let roles = self.repository.load(org_id).await?.stored;
        let counts = self.holders.counts(org_id).await?;
        // A ordem é estável e o cursor guarda o último id mostrado. Uma
        // organização tem poucos papéis.
        let start = match cursor {
            None => 0,
            Some(c) => roles
                .iter()
                .position(|r| r.def.id == c.id)
                .map_or(roles.len(), |i| i + 1),
        };
        let mut items = Vec::new();
        for role in roles.iter().skip(start).take(size) {
            items.push(self.view(org_id, role, &counts).await?);
        }
        let more = start + size < roles.len();
        let last = items.last().filter(|_| more);
        let next_page_token = last.map(|r| {
            encode_cursor(&Cursor {
                name: r.name.clone(),
                id: r.id,
            })
        });
        Ok(RolePage {
            items,
            next_page_token,
        })
    }

    async fn get(&self, caller: &Caller, role_id: Uuid) -> Result<Role, DomainError> {
        let org_id = caller.org_id();
        let roles = self.repository.load(org_id).await?;
        let role = roles.find(role_id).ok_or_else(rules::not_found)?;
        let counts = self.holders.counts(org_id).await?;
        self.view(org_id, role, &counts).await
    }

    async fn capabilities(
        &self,
        caller: &Caller,
        role_id: Uuid,
    ) -> Result<RoleCapabilities, DomainError> {
        let roles = self.repository.load(caller.org_id()).await?;
        let role = roles.find(role_id).ok_or_else(rules::not_found)?;
        Ok(RoleCapabilities {
            role_id,
            catalog_version: authz::CATALOG_VERSION,
            items: capability_rows(&roles.set, role),
            warnings: self.warnings(caller.org_id(), &roles.set, role_id).await?,
        })
    }

    async fn matrix(&self, caller: &Caller) -> Result<PermissionMatrix, DomainError> {
        let roles = self.repository.load(caller.org_id()).await?;
        let counts = self.holders.counts(caller.org_id()).await?;
        let decisions = effective(&roles);
        let row = |c: Capability| {
            let info = c.info();
            let stored = roles.stored.iter();
            let decision = |id: Uuid| decisions[&id][&c].organization.as_str();
            MatrixRow {
                capability: info.code,
                group: info.group,
                group_label: info.group_label,
                label: info.label,
                hint: info.hint,
                enforced: info.enforced,
                values: stored
                    .clone()
                    .map(|r| (r.def.id, r.def.value(c).as_str()))
                    .collect(),
                effective: stored.map(|r| (r.def.id, decision(r.def.id))).collect(),
            }
        };
        let role = |r: &rules::StoredRole| MatrixRole {
            id: r.def.id,
            key: r.def.system.map(|s| s.key().to_string()),
            name: r.def.name.clone(),
            member_count: counts.get(&r.def.id).copied().unwrap_or(0),
        };
        Ok(PermissionMatrix {
            catalog_version: authz::CATALOG_VERSION,
            member_total: counts.values().sum(),
            roles: roles.stored.iter().map(role).collect(),
            rows: Capability::ALL.into_iter().map(row).collect(),
        })
    }

    async fn matrix_csv(&self, caller: &Caller) -> Result<String, DomainError> {
        let out = csv(&self.repository.load(caller.org_id()).await?);
        let actor = caller.user_id().to_string();
        let entry = AuditEntry::new(actor, "role.matrix_exported", "ok")
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", "csv")
            .redacted();
        let _ = self.audit.record(&entry).await;
        Ok(out)
    }

    async fn evaluate(
        &self,
        caller: &Caller,
        cmd: EvaluationReq,
    ) -> Result<EvaluationResult, DomainError> {
        let org_id = caller.org_id();
        let asked = match &cmd.capability {
            Some(c) => vec![Capability::parse(c)?],
            None => Capability::ALL.to_vec(),
        };
        let subject = self.holders.subject(org_id, cmd.user_id).await?;
        let subject = subject.ok_or_else(|| DomainError::not_found("member.not_found"))?;
        let set = self.repository.load(org_id).await?.set;
        let named = |id: Uuid| RoleRef {
            id,
            name: set.get(id).map(|r| r.name.clone()).unwrap_or_default(),
        };
        let (scope, resource_scope) = match cmd.department_id {
            Some(department_id) => (ResourceScope::Department { department_id }, "department"),
            None => (ResourceScope::Organization, "organization"),
        };
        let evaluated = |c: Capability| {
            let found = authz::can(&set, subject, c, scope);
            EvaluationItem {
                capability: c.as_str(),
                decision: found.decision.as_str(),
                reason: found.reason.as_str(),
                via_role: found.via_role_id.map(named),
                chain: found.chain.iter().copied().map(named).collect(),
                enforced: c.info().enforced,
            }
        };
        let items = asked.into_iter().map(evaluated).collect();
        let summary = json!({"user_id": cmd.user_id, "capability": cmd.capability,
            "department_id": cmd.department_id});
        record(&self.audit, caller, "authorization.evaluated", summary).await;
        Ok(EvaluationResult {
            user_id: cmd.user_id,
            role: named(subject.role_id),
            member_department_id: subject.department_id,
            resource_scope,
            resource_department_id: cmd.department_id,
            items,
        })
    }

    async fn own_capabilities(
        &self,
        org_id: Uuid,
        user_id: Uuid,
    ) -> Result<MyCapabilities, DomainError> {
        let own = self.holders.own(org_id, user_id).await?;
        let own = own.ok_or_else(own_account::not_found)?;
        let item = |e: rules::EffectiveCapability| MyCapability {
            capability: e.capability,
            organization: e.organization,
            own_department: e.own_department,
        };
        Ok(MyCapabilities {
            role_id: own.role_id,
            role_key: own.role_key.map(String::from),
            department_id: own.department_id,
            catalog_version: authz::CATALOG_VERSION,
            items: own.items.into_iter().map(item).collect(),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use authz::{RoleDef, RoleLimits, RoleScope, Subject, SystemRole};
    use chrono::Utc;
    use delonix_meet_domain::identity::segregation as sod;
    use seiva_core::testing::RecordingAuditSink;

    pub(crate) const OWNER: Uuid = Uuid::from_u128(1);
    pub(crate) const ADMIN: Uuid = Uuid::from_u128(2);
    pub(crate) const MANAGER: Uuid = Uuid::from_u128(3);
    pub(crate) const MEMBER: Uuid = Uuid::from_u128(4);
    pub(crate) const GUEST: Uuid = Uuid::from_u128(5);
    const SALES: Uuid = Uuid::from_u128(20);
    pub(crate) const ANA: Uuid = Uuid::from_u128(30);

    /// Uma organização com um papel personalizado, limitado às Vendas.
    pub(crate) struct World;

    #[async_trait::async_trait]
    impl rules::RoleRepository for World {
        async fn load(&self, _: Uuid) -> Result<rules::OrgRoles, DomainError> {
            let manager = RoleDef {
                id: MANAGER,
                name: "=Gestor, Vendas".into(),
                system: None,
                inherits_from: Some(MEMBER),
                scope: RoleScope::Department {
                    department_id: Some(SALES),
                },
                values: HashMap::from([(Capability::AdminManageAccounts, CapabilityValue::Allow)]),
                limits: RoleLimits::default(),
            };
            let defs = vec![
                RoleDef::system(OWNER, SystemRole::Owner),
                RoleDef::system(ADMIN, SystemRole::Admin),
                manager,
                RoleDef::system(MEMBER, SystemRole::Member),
                RoleDef::system(GUEST, SystemRole::ExternalGuest),
            ];
            let stored = |def: RoleDef| rules::StoredRole {
                def,
                description: String::new(),
                department_name: None,
                effective_limits: RoleLimits::default(),
                odoo_group: None,
                updated_at: Utc::now(),
                updated_by_name: None,
            };
            Ok(rules::OrgRoles {
                set: RoleSet::new(defs.clone())?,
                stored: defs.into_iter().map(stored).collect(),
            })
        }
    }

    #[async_trait::async_trait]
    impl rules::RoleHolders for World {
        async fn counts(&self, _: Uuid) -> Result<HashMap<Uuid, i64>, DomainError> {
            Ok(HashMap::from([(OWNER, 1), (MANAGER, 2)]))
        }
        async fn group_sync(
            &self,
            _: Uuid,
            _: &str,
            _: Uuid,
        ) -> Result<rules::GroupSync, DomainError> {
            unreachable!("nenhum papel tem grupo do Odoo")
        }
        async fn subject(&self, _: Uuid, user_id: Uuid) -> Result<Option<Subject>, DomainError> {
            let (role_id, department_id) = match user_id {
                ANA => (MANAGER, Some(SALES)),
                OWNER => (OWNER, None),
                _ => return Ok(None),
            };
            Ok(Some(Subject {
                role_id,
                department_id,
            }))
        }
        async fn own(
            &self,
            _: Uuid,
            _: Uuid,
        ) -> Result<Option<rules::OwnCapabilities>, DomainError> {
            Ok(None)
        }
    }

    pub(crate) struct NoRules;

    #[async_trait::async_trait]
    impl SegregationRepository for NoRules {
        async fn page(
            &self,
            _: Uuid,
            _: Option<&sod::RulePosition>,
            _: i64,
        ) -> Result<Vec<sod::StoredRule>, DomainError> {
            Ok(vec![])
        }
        async fn all(&self, _: Uuid) -> Result<Vec<sod::StoredRule>, DomainError> {
            Ok(vec![])
        }
        async fn find(&self, _: Uuid, _: Uuid) -> Result<Option<sod::StoredRule>, DomainError> {
            Ok(None)
        }
        async fn insert(&self, _: Uuid, _: &sod::NewRule) -> Result<Uuid, DomainError> {
            unreachable!()
        }
        async fn change(&self, _: Uuid, _: Uuid, _: &sod::RuleChange) -> Result<(), DomainError> {
            unreachable!()
        }
        async fn delete(&self, _: Uuid, _: Uuid) -> Result<(), DomainError> {
            unreachable!()
        }
        async fn owner_role(&self, _: Uuid) -> Result<Uuid, DomainError> {
            Ok(OWNER)
        }
        async fn known_roles(&self, _: Uuid, _: &[Uuid]) -> Result<i64, DomainError> {
            Ok(0)
        }
        async fn acceptances(&self, _: Uuid) -> Result<Vec<sod::Acceptance>, DomainError> {
            Ok(vec![])
        }
        async fn accept(
            &self,
            _: &sod::NewAcceptance,
        ) -> Result<chrono::DateTime<Utc>, DomainError> {
            unreachable!()
        }
    }

    pub(crate) fn service() -> RoleService<World, World, NoRules, RecordingAuditSink> {
        RoleService {
            repository: World,
            holders: World,
            segregation: NoRules,
            audit: RecordingAuditSink::default(),
        }
    }

    pub(crate) fn caller(user_id: Uuid) -> Caller {
        Caller::verified(user_id, Uuid::new_v4())
    }

    #[tokio::test]
    async fn the_pages_follow_the_order_without_repeating() {
        let (s, caller) = (service(), caller(OWNER));
        let mut seen = Vec::new();
        let mut token = None;
        loop {
            let page = PageRequest {
                page_size: Some(2),
                page_token: token,
            };
            let page = s.list(&caller, page).await.unwrap();
            seen.extend(page.items.iter().map(|r| r.id));
            token = page.next_page_token;
            if token.is_none() {
                break;
            }
        }
        assert_eq!(seen, [OWNER, ADMIN, MANAGER, MEMBER, GUEST]);
    }

    #[tokio::test]
    async fn a_department_role_only_decides_in_its_department() {
        let (s, caller) = (service(), caller(OWNER));
        let ask = |user_id, department_id| EvaluationReq {
            user_id,
            capability: Some("admin.manage_accounts".into()),
            department_id,
        };
        for (department, decision) in [
            (Some(SALES), "allow"),
            (Some(Uuid::new_v4()), "deny"),
            (None, "deny"),
        ] {
            let found = s.evaluate(&caller, ask(ANA, department)).await.unwrap();
            assert_eq!(found.items[0].decision, decision);
        }
        let stranger = s.evaluate(&caller, ask(Uuid::new_v4(), None)).await;
        assert_eq!(stranger.err().unwrap().code, "member.not_found");
        let outsider = s.own_capabilities(caller.org_id(), OWNER).await;
        assert_eq!(outsider.err().unwrap().code, "not_found");
    }

    #[tokio::test]
    async fn the_spreadsheet_never_runs_a_role_name() {
        let csv = service().matrix_csv(&caller(OWNER)).await.unwrap();
        let head = csv.lines().next().unwrap();
        assert!(head.contains(",\"'=Gestor, Vendas\","));
        assert_eq!(csv.lines().count(), 1 + Capability::ALL.len());
    }

    #[test]
    fn csv_escapes_and_neutralises_formulas() {
        assert_eq!(csv_field("Gestor"), "Gestor");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("=HYPERLINK(1)"), "'=HYPERLINK(1)");
        assert_eq!(csv_field("diz \"olá\""), "\"diz \"\"olá\"\"\"");
        assert_eq!(csv_field("x;y"), "\"x;y\"");
    }
}
