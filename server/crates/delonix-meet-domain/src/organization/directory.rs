//! O directório de pessoas de uma organização: membros e convites pendentes,
//! com pesquisa, filtros e grupos.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub use crate::identity::api_key::RepositoryError;

const MAX_QUERY: usize = 200;
const MAX_TERMS: usize = 8;

/// Uma linha do directório: um membro (activo ou suspenso) ou um convite
/// pendente.
#[derive(Debug, Clone)]
pub struct DirectoryEntry {
    pub kind: String,
    pub id: Uuid,
    pub user_id: Option<Uuid>,
    pub invitation_id: Option<Uuid>,
    pub name: String,
    pub email: String,
    pub role_id: Uuid,
    pub role_name: String,
    pub role_key: Option<String>,
    pub department_id: Option<Uuid>,
    pub department_name: Option<String>,
    pub origin: String,
    pub status: String,
    pub suspension_reason: Option<String>,
    pub last_access_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// Filtros pré-definidos: (nome, rótulo, grupo).
pub const NAMED_FILTERS: &[(&str, &str, &str)] = &[
    ("active", "Activos", "status"),
    ("invited", "Convidados", "status"),
    ("suspended", "Suspensos", "status"),
    ("inactive_30_days", "Sem entrar há 30 dias", "activity"),
    ("inactive_60_days", "Sem entrar há 60 dias", "activity"),
    ("inactive_90_days", "Sem entrar há 90 dias", "activity"),
    ("never_signed_in", "Nunca entraram", "activity"),
    ("origin_odoo_sso", "Odoo SSO", "origin"),
    ("origin_invitation", "Convite", "origin"),
    ("origin_code", "Código", "origin"),
    ("origin_manual", "Criados na consola", "origin"),
    ("external", "Convidados externos", "kind"),
    ("without_department", "Sem departamento", "department"),
];

fn search_err(code: &'static str, msg: impl Into<String>, field: &str) -> DomainError {
    let msg = msg.into();
    DomainError::invalid(code, msg.clone()).with_field(field, msg)
}

/// Filtros já validados.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DirectoryFilter {
    pub terms: Vec<String>,
    pub statuses: Vec<String>,
    pub origins: Vec<String>,
    /// Sem entrar há pelo menos N dias (inclui nunca).
    pub inactive_days: Option<i32>,
    pub never_signed_in: bool,
    pub external_only: bool,
    pub without_department: bool,
    pub department_id: Option<Uuid>,
    pub role_id: Option<Uuid>,
}

impl DirectoryFilter {
    /// `text` são os termos da pesquisa; `names`, os [`NAMED_FILTERS`]
    /// separados por vírgulas.
    pub fn parse(text: &str, names: &str) -> Result<Self, DomainError> {
        let mut f = Self::default();
        let text = text.trim();
        if text.chars().count() > MAX_QUERY {
            return Err(search_err(
                "search.invalid_query",
                "q tem no máximo 200 caracteres",
                "q",
            ));
        }
        f.terms = text
            .split_whitespace()
            .take(MAX_TERMS)
            .map(str::to_lowercase)
            .collect();
        for name in names.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            f.add(name)?;
        }
        Ok(f)
    }

    fn add(&mut self, name: &str) -> Result<(), DomainError> {
        match name {
            "active" | "invited" | "suspended" => self.statuses.push(name.into()),
            "inactive_30_days" => self.inactive_for(30),
            "inactive_60_days" => self.inactive_for(60),
            "inactive_90_days" => self.inactive_for(90),
            "never_signed_in" => self.never_signed_in = true,
            "origin_odoo_sso" => self.origins.push("odoo_sso".into()),
            "origin_invitation" => self.origins.push("invitation".into()),
            "origin_code" => self.origins.push("code".into()),
            "origin_manual" => self
                .origins
                .extend(["manual", "registration", "sso", "api"].map(String::from)),
            "external" => self.external_only = true,
            "without_department" => self.without_department = true,
            _ => {
                return Err(search_err(
                    "search.unknown_filter",
                    format!("filtro desconhecido: {name}"),
                    "filters",
                ))
            }
        }
        Ok(())
    }

    /// Filtros do mesmo grupo juntam-se com OU: o menor número de dias é o mais
    /// largo.
    fn inactive_for(&mut self, days: i32) {
        self.inactive_days = Some(self.inactive_days.map_or(days, |d| d.min(days)));
    }

    /// Prende a pesquisa ao departamento que quem pede gere. Pedir outro é
    /// recusado, e não ignorado.
    pub fn restrict_to(&mut self, department: Option<Uuid>) -> Result<(), DomainError> {
        let Some(own) = department else {
            return Ok(());
        };
        if self.department_id.is_some_and(|asked| asked != own) {
            return Err(outside_department());
        }
        self.department_id = Some(own);
        Ok(())
    }
}

/// Quem só gere um departamento pediu alguma coisa de fora dele.
#[must_use]
pub fn outside_department() -> DomainError {
    let capability = crate::identity::authorization::Capability::AdminManageAccounts;
    DomainError::forbidden("authz.missing_capability")
        .with_message("fora do departamento que gere")
        .with_field("capability", capability.as_str())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryOrder {
    NameAsc,
    NameDesc,
    LastAccessDesc,
    LastAccessAsc,
}

impl DirectoryOrder {
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        Ok(match raw {
            "name" => Self::NameAsc,
            "-name" => Self::NameDesc,
            "-last_access_at" => Self::LastAccessDesc,
            "last_access_at" => Self::LastAccessAsc,
            other => {
                return Err(search_err(
                    "search.invalid_order_by",
                    format!("ordem desconhecida: {other}"),
                    "order_by",
                ))
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryGrouping {
    Department,
    Role,
    Status,
    Origin,
}

impl DirectoryGrouping {
    /// Vazio: sem agrupamento.
    pub fn parse(raw: &str) -> Result<Option<Self>, DomainError> {
        Ok(Some(match raw {
            "" => return Ok(None),
            "department" => Self::Department,
            "role" => Self::Role,
            "status" => Self::Status,
            "origin" => Self::Origin,
            other => {
                return Err(search_err(
                    "search.invalid_group_by",
                    format!("agrupamento desconhecido: {other}"),
                    "group_by",
                ))
            }
        }))
    }
}

/// A posição da última linha mostrada, para continuar a seguir a ela.
#[derive(Debug, Clone)]
pub struct DirectoryPosition {
    pub text: String,
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DirectoryTotals {
    /// Do conjunto filtrado.
    pub matching: i64,
    pub active: i64,
    pub invited: i64,
    pub suspended: i64,
}

#[derive(Debug, Clone)]
pub struct DirectoryBucket {
    pub key: Option<String>,
    pub label: Option<String>,
    pub count: i64,
}

/// As leituras do directório. Quem as faz é o dono da pertença: `org.rs`.
#[async_trait]
pub trait DirectoryReader: Send + Sync {
    async fn page(
        &self,
        org_id: Uuid,
        filter: &DirectoryFilter,
        order: DirectoryOrder,
        after: Option<&DirectoryPosition>,
        limit: i64,
    ) -> Result<Vec<DirectoryEntry>, RepositoryError>;
    async fn totals(
        &self,
        org_id: Uuid,
        filter: &DirectoryFilter,
    ) -> Result<DirectoryTotals, RepositoryError>;
    async fn groups(
        &self,
        org_id: Uuid,
        filter: &DirectoryFilter,
        by: DirectoryGrouping,
    ) -> Result<Vec<DirectoryBucket>, RepositoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code<T>(r: Result<T, DomainError>) -> &'static str {
        r.err().unwrap().code
    }

    #[test]
    fn every_advertised_filter_is_understood() {
        for (name, _, _) in NAMED_FILTERS {
            assert!(DirectoryFilter::parse("", name).is_ok(), "{name}");
        }
        let unknown = DirectoryFilter::parse("", "active,outro");
        assert_eq!(code(unknown), "search.unknown_filter");
    }

    #[test]
    fn filters_combine_and_the_widest_inactivity_wins() {
        let f = DirectoryFilter::parse(" Ana  SILVA ", "inactive_90_days, inactive_30_days,active")
            .unwrap();
        assert_eq!(f.terms, ["ana", "silva"]);
        assert_eq!((f.inactive_days, f.statuses.len()), (Some(30), 1));
        let long = DirectoryFilter::parse(&"a".repeat(201), "");
        assert_eq!(code(long), "search.invalid_query");
    }

    #[test]
    fn filters_and_orders() {
        let names = "inactive_90_days,inactive_60_days,active,origin_code";
        let f = DirectoryFilter::parse("  Ana  emissão ", names).unwrap();
        assert_eq!(f.inactive_days, Some(60));
        assert_eq!(f.terms, ["ana", "emissão"]);
        assert_eq!(f.statuses, ["active"]);
        assert_eq!(f.origins, ["code"]);
        assert!(DirectoryFilter::parse("", "nope").is_err());
        assert!(DirectoryOrder::parse("-last_access_at").is_ok());
        assert!(DirectoryOrder::parse("email").is_err());
    }

    #[test]
    fn a_department_manager_never_leaves_their_department() {
        let (own, other) = (Uuid::new_v4(), Uuid::new_v4());
        let mut f = DirectoryFilter::default();
        f.restrict_to(Some(own)).unwrap();
        assert_eq!(f.department_id, Some(own));
        f.department_id = Some(other);
        assert_eq!(code(f.restrict_to(Some(own))), "authz.missing_capability");
        f.restrict_to(None).unwrap();
        assert_eq!(f.department_id, Some(other));
    }

    #[test]
    fn unknown_orders_and_groups_are_refused() {
        assert_eq!(
            code(DirectoryOrder::parse("idade")),
            "search.invalid_order_by"
        );
        assert_eq!(
            code(DirectoryGrouping::parse("idade")),
            "search.invalid_group_by"
        );
        assert_eq!(DirectoryGrouping::parse("").unwrap(), None);
    }
}
