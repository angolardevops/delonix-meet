//! Segregação de funções: as regras guardadas, quem as viola e o risco aceite.
//! A decisão («viola?») é a de [`super::authorization::violates`].

use std::collections::BTreeSet;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::authorization::{self as authz, Capability, RoleSet, Subject};

const MAX_NAME_CHARS: usize = 80;
const MIN_JUSTIFICATION_CHARS: usize = 10;

#[derive(Debug, Clone)]
pub struct StoredRule {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub description: String,
    pub capabilities: Vec<String>,
    pub exempt_role_ids: Vec<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl StoredRule {
    /// Para a policy. Um código que saiu do catálogo é ignorado.
    #[must_use]
    pub fn policy(&self) -> authz::SodRule {
        let known = self.capabilities.iter();
        authz::SodRule {
            id: self.id,
            capabilities: known.filter_map(|c| Capability::parse(c).ok()).collect(),
            exempt_roles: self.exempt_role_ids.iter().copied().collect(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NewRule {
    pub name: String,
    pub description: String,
    pub capabilities: Vec<String>,
    pub exempt_role_ids: Vec<Uuid>,
    pub created_by: Uuid,
}

/// O que muda; `None` fica como estava.
#[derive(Debug, Clone, Default)]
pub struct RuleChange {
    pub name: Option<String>,
    pub description: Option<String>,
    pub capabilities: Option<Vec<String>>,
    pub exempt_role_ids: Option<Vec<Uuid>>,
}

/// A última regra da página anterior.
#[derive(Debug, Clone)]
pub struct RulePosition {
    pub name: String,
    pub id: Uuid,
}

#[derive(Debug, Clone)]
pub struct Person {
    pub user_id: Uuid,
    pub username: String,
    pub email: String,
    pub role_id: Uuid,
    pub department_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct Acceptance {
    pub rule_id: Uuid,
    pub user_id: Uuid,
    pub role_id: Uuid,
    pub justification: String,
    pub accepted_by: Option<Uuid>,
    pub accepted_by_name: Option<String>,
    pub accepted_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewAcceptance {
    pub rule_id: Uuid,
    pub user_id: Uuid,
    pub role_id: Uuid,
    pub justification: String,
    pub accepted_by: Uuid,
}

#[derive(Debug, Clone)]
pub struct Violation {
    pub rule_id: Uuid,
    pub rule_name: String,
    pub person: Person,
    pub role_name: String,
    pub accepted: Option<Acceptance>,
}

pub fn rule_name(raw: &str) -> Result<String, DomainError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(
            DomainError::invalid("sod.invalid_name", "nome com 1–80 caracteres")
                .with_field("name", "1–80"),
        );
    }
    Ok(name.to_string())
}

/// Códigos do catálogo, sem repetidos e pelo menos dois.
pub fn combination(raw: &[String]) -> Result<Vec<String>, DomainError> {
    let caps = raw
        .iter()
        .map(|c| Capability::parse(c))
        .collect::<Result<BTreeSet<_>, _>>()?;
    authz::validate_sod_rule(&caps)?;
    Ok(caps.iter().map(|c| c.as_str().to_string()).collect())
}

/// `known`: quantos dos papéis isentos são desta organização.
pub fn check_exempt(ids: &[Uuid], known: i64) -> Result<(), DomainError> {
    let distinct = ids.iter().collect::<BTreeSet<_>>().len();
    if usize::try_from(known) == Ok(distinct) {
        return Ok(());
    }
    Err(DomainError::invalid(
        "sod.unknown_role",
        "um papel isento não é desta organização",
    )
    .with_field("exempt_role_ids", "ids de papéis desta org"))
}

pub fn justification(raw: &str) -> Result<String, DomainError> {
    let text = raw.trim();
    if text.chars().count() < MIN_JUSTIFICATION_CHARS {
        return Err(DomainError::invalid(
            "sod.justification_required",
            "a justificação tem pelo menos 10 caracteres",
        )
        .with_field("justification", "≥ 10 caracteres"));
    }
    Ok(text.to_string())
}

#[must_use]
pub fn not_found() -> DomainError {
    DomainError::not_found("sod.not_found")
}

#[must_use]
pub fn duplicate_name() -> DomainError {
    DomainError::conflict("sod.duplicate_name", "já existe uma regra com esse nome")
}

#[must_use]
pub fn not_violating() -> DomainError {
    DomainError::precondition("sod.not_violating", "esta pessoa não viola a regra")
}

/// Quem viola o quê. Uma aceitação só vale enquanto a pessoa tiver o papel que
/// tinha quando foi aceite.
#[must_use]
pub fn violations(
    set: &RoleSet,
    rules: &[StoredRule],
    people: &[Person],
    acceptances: &[Acceptance],
) -> Vec<Violation> {
    let mut found = Vec::new();
    for rule in rules {
        let policy = rule.policy();
        for person in people {
            let subject = Subject {
                role_id: person.role_id,
                department_id: person.department_id,
            };
            if !authz::violates(set, subject, &policy) {
                continue;
            }
            let accepted = acceptances.iter().find(|a| {
                a.rule_id == rule.id && a.user_id == person.user_id && a.role_id == person.role_id
            });
            let role = set.get(person.role_id);
            found.push(Violation {
                rule_id: rule.id,
                rule_name: rule.name.clone(),
                person: person.clone(),
                role_name: role.map(|r| r.name.clone()).unwrap_or_default(),
                accepted: accepted.cloned(),
            });
        }
    }
    found
}

/// As regras e as aceitações. Tudo limitado à organização.
#[async_trait]
pub trait SegregationRepository: Send + Sync {
    async fn page(
        &self,
        org_id: Uuid,
        after: Option<&RulePosition>,
        limit: i64,
    ) -> Result<Vec<StoredRule>, DomainError>;
    async fn all(&self, org_id: Uuid) -> Result<Vec<StoredRule>, DomainError>;
    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<StoredRule>, DomainError>;
    /// O nome repetido responde [`duplicate_name`].
    async fn insert(&self, org_id: Uuid, rule: &NewRule) -> Result<Uuid, DomainError>;
    async fn change(&self, org_id: Uuid, id: Uuid, change: &RuleChange) -> Result<(), DomainError>;
    async fn delete(&self, org_id: Uuid, id: Uuid) -> Result<(), DomainError>;
    async fn owner_role(&self, org_id: Uuid) -> Result<Uuid, DomainError>;
    /// Quantos destes papéis são da organização.
    async fn known_roles(&self, org_id: Uuid, ids: &[Uuid]) -> Result<i64, DomainError>;
    async fn acceptances(&self, org_id: Uuid) -> Result<Vec<Acceptance>, DomainError>;
    async fn accept(&self, new: &NewAcceptance) -> Result<DateTime<Utc>, DomainError>;
}

/// Os papéis e as pessoas activas da organização.
#[async_trait]
pub trait RolesAndPeople: Send + Sync {
    async fn roles(&self, org_id: Uuid) -> Result<RoleSet, DomainError>;
    async fn people(&self, org_id: Uuid, role_id: Option<Uuid>)
        -> Result<Vec<Person>, DomainError>;
}
