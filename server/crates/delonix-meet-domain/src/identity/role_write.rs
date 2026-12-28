//! Escrever um papel personalizado: o que se aceita e o que se recusa.

use std::collections::{BTreeMap, HashMap};

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::authorization::{
    self as authz, Capability, CapabilityValue, ProposedRole, RoleDef, RoleLimits, RoleScope,
    RoleSet, Subject, SystemRole,
};

pub type Values = HashMap<Capability, CapabilityValue>;

/// Um papel novo, já validado.
#[derive(Debug, Clone)]
pub struct NewRole {
    pub def: RoleDef,
    pub description: String,
    pub odoo_group: Option<String>,
}

/// O que muda; `None` fica como estava.
#[derive(Debug, Clone, Default)]
pub struct RoleChange {
    pub name: Option<String>,
    pub description: Option<String>,
    pub inherits_from: Option<Uuid>,
    pub scope: Option<RoleScope>,
    /// Substitui os limites todos.
    pub limits: Option<RoleLimits>,
    /// `Some(None)` retira o grupo.
    pub odoo_group: Option<Option<String>>,
}

/// Os limites pedidos, incluindo os que o servidor ainda não impõe.
#[derive(Debug, Clone, Copy, Default)]
pub struct RequestedLimits {
    pub max_simultaneous_destinations: Option<i32>,
    pub max_external_guests_per_month: Option<i32>,
    pub max_session_minutes: Option<i32>,
    pub max_resolution_p: Option<i32>,
}

pub fn values(raw: &BTreeMap<String, String>) -> Result<Values, DomainError> {
    raw.iter()
        .map(|(k, v)| Ok((Capability::parse(k)?, CapabilityValue::parse(v)?)))
        .collect()
}

pub fn limits(asked: RequestedLimits) -> Result<RoleLimits, DomainError> {
    for (field, value) in [
        ("max_session_minutes", asked.max_session_minutes),
        ("max_resolution_p", asked.max_resolution_p),
    ] {
        if value.is_some() {
            return Err(DomainError::precondition(
                "role.limit_not_enforced",
                format!("{field} ainda não é imposto pelo servidor e não se grava"),
            )
            .with_field(field, "null"));
        }
    }
    Ok(RoleLimits {
        max_simultaneous_destinations: authz::validate_limit(
            "max_simultaneous_destinations",
            asked.max_simultaneous_destinations,
        )?,
        max_external_guests_per_month: authz::validate_limit(
            "max_external_guests_per_month",
            asked.max_external_guests_per_month,
        )?,
    })
}

/// Se o departamento existe, pergunta-o quem chama.
pub fn scope(kind: &str, department_id: Option<Uuid>) -> Result<RoleScope, DomainError> {
    match (kind, department_id) {
        ("organization", _) => Ok(RoleScope::Organization),
        ("department", Some(_)) => Ok(RoleScope::Department { department_id }),
        ("department", None) => Err(DomainError::invalid(
            "role.department_required",
            "um papel de departamento indica o departamento",
        )
        .with_field("scope.department_id", "uuid")),
        _ => Err(
            DomainError::invalid("role.invalid_scope", "âmbito desconhecido")
                .with_field("scope.kind", "organization | department"),
        ),
    }
}

/// O papel, se for personalizado.
pub fn custom(set: &RoleSet, role_id: Uuid) -> Result<&RoleDef, DomainError> {
    let role = set.get(role_id).ok_or_else(super::role::not_found)?;
    if role.system.is_some() {
        return Err(DomainError::precondition(
            "role.system_immutable",
            "os papéis de sistema não se alteram nem se apagam",
        ));
    }
    Ok(role)
}

/// A matriz e a herança propostas, sem escalada de quem escreve.
pub fn check_write(set: &RoleSet, role: &RoleDef, actor: Subject) -> Result<(), DomainError> {
    let proposed = ProposedRole {
        id: role.id,
        inherits_from: role.inherits_from,
        values: role.values.clone(),
    };
    authz::validate_role_write(set, &proposed, &authz::allowed_in_org(set, actor))
}

/// Os papéis como ficam depois de `role` entrar ou mudar.
pub fn with_role(set: &RoleSet, role: RoleDef) -> Result<RoleSet, DomainError> {
    let id = role.id;
    let others = set.roles().filter(|r| r.id != id).cloned();
    RoleSet::new(others.chain([role]).collect())
}

/// O grupo do Odoo a ligar; vazio não liga nenhum. Um grupo não pode dar um
/// papel que quem o liga não poderia atribuir (ADR-0008 §5). `set` é o que fica
/// DEPOIS da escrita.
pub fn odoo_group(
    set: &RoleSet,
    role_id: Uuid,
    actor: Subject,
    raw: Option<&str>,
) -> Result<Option<String>, DomainError> {
    let Some(group) = raw.map(str::trim).filter(|g| !g.is_empty()) else {
        return Ok(None);
    };
    let group = authz::validate_odoo_group(group)?;
    if set.get(role_id).and_then(|r| r.system) == Some(SystemRole::Owner) {
        return Err(DomainError::precondition(
            "role.odoo_group_owner_forbidden",
            "um grupo do Odoo nunca dá o papel de Proprietário",
        ));
    }
    authz::validate_assignment(set, role_id, actor)?;
    Ok(Some(group))
}

/// Os valores de uma cópia. Um papel de sistema copiado fica com os valores
/// explícitos, menos o que um personalizado não pode ter.
pub fn copied_values(source: &RoleDef) -> Result<Values, DomainError> {
    if source.system == Some(SystemRole::Owner) {
        return Err(DomainError::precondition(
            "role.duplicate_owner",
            "o Proprietário não se duplica",
        ));
    }
    let allowed = |c: &Capability| {
        let info = c.info();
        !info.system_only && info.enforced
    };
    let value = |c: Capability| match source.system {
        Some(_) => Some((c, source.value(c))),
        None => source.values.get(&c).map(|v| (c, *v)),
    };
    Ok(Capability::ALL
        .into_iter()
        .filter(allowed)
        .filter_map(value)
        .collect())
}

pub fn ensure_no_children(set: &RoleSet, role_id: Uuid) -> Result<(), DomainError> {
    if set.roles().any(|r| r.inherits_from == Some(role_id)) {
        return Err(DomainError::conflict(
            "role.has_children",
            "há papéis que herdam deste — mude-lhes a herança primeiro",
        ));
    }
    Ok(())
}

/// Para onde passam as pessoas e os convites; `None` se não houver ninguém.
pub fn reassignment(
    set: &RoleSet,
    role_id: Uuid,
    actor: Subject,
    (people, invitations): (i64, i64),
    reassign_to: Option<Uuid>,
) -> Result<Option<Uuid>, DomainError> {
    if people == 0 && invitations == 0 {
        return Ok(None);
    }
    let Some(to) = reassign_to else {
        return Err(DomainError::precondition(
            "role.reassignment_required",
            format!("o papel tem {people} pessoas e {invitations} convites — indique reassign_to"),
        )
        .with_field("reassign_to", "id de outro papel"));
    };
    if to == role_id {
        return Err(DomainError::precondition(
            "role.reassign_to_self",
            "reassign_to é o próprio papel",
        ));
    }
    authz::validate_assignment(set, to, actor)?;
    Ok(Some(to))
}

#[must_use]
pub fn duplicate_name() -> DomainError {
    DomainError::conflict("role.duplicate_name", "já existe um papel com esse nome")
}

#[must_use]
pub fn duplicate_group() -> DomainError {
    DomainError::conflict(
        "role.duplicate_odoo_group",
        "esse grupo do Odoo já está ligado a outro papel",
    )
}

/// Atribui o papel a uma pessoa, com a regra do último Proprietário. `false` =
/// já o tinha.
#[async_trait]
pub trait RoleAssigner: Send + Sync {
    async fn assign(&self, org_id: Uuid, user_id: Uuid, role_id: Uuid)
        -> Result<bool, DomainError>;
}

/// Cada escrita recalcula as permissões efectivas na mesma transacção.
#[async_trait]
pub trait RoleWriter: Send + Sync {
    async fn department_exists(&self, org_id: Uuid, id: Uuid) -> Result<bool, DomainError>;
    async fn name_taken(&self, org_id: Uuid, name: &str) -> Result<bool, DomainError>;
    async fn pending_invitations(&self, org_id: Uuid, role_id: Uuid) -> Result<i64, DomainError>;
    async fn insert(&self, org_id: Uuid, role: &NewRole, by: Uuid) -> Result<(), DomainError>;
    async fn change(
        &self,
        org_id: Uuid,
        role_id: Uuid,
        change: &RoleChange,
        by: Uuid,
    ) -> Result<(), DomainError>;
    async fn set_values(
        &self,
        org_id: Uuid,
        role_id: Uuid,
        values: &Values,
        by: Uuid,
    ) -> Result<(), DomainError>;
    /// Apaga o papel e passa as pessoas e os convites pendentes para
    /// `reassign_to`; devolve quem mudou.
    async fn delete(
        &self,
        org_id: Uuid,
        role_id: Uuid,
        reassign_to: Option<Uuid>,
    ) -> Result<Vec<Uuid>, DomainError>;
}
