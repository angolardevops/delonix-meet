//! A estrutura de uma organização: filiais, grupos e salas físicas.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

const MAX_NAME_BYTES: usize = 120;

#[derive(Debug, Clone)]
pub struct Branch {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub location: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Group {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub member_count: i64,
}

#[derive(Debug, Clone)]
pub struct MeetingRoom {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub location: String,
    pub capacity: i32,
}

/// `what` nomeia a coisa na recusa: «da filial», «do grupo», «da sala».
pub fn validate_name<'a>(raw: &'a str, what: &str) -> Result<&'a str, DomainError> {
    let name = raw.trim();
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(DomainError::invalid(
            "invalid_argument",
            format!("nome {what} inválido"),
        ));
    }
    Ok(name)
}

/// O tecto do plano; `None` = sem tecto.
pub fn ensure_quota(used: i64, limit: Option<i32>) -> Result<(), DomainError> {
    match limit {
        Some(max) if used >= i64::from(max) => Err(DomainError::conflict(
            "conflict",
            format!("limite da organização atingido ({max})"),
        )),
        _ => Ok(()),
    }
}

/// Os membros a gravar: os pedidos e quem cria, sem repetidos.
#[must_use]
pub fn group_members(mut asked: Vec<Uuid>, creator: Uuid) -> Vec<Uuid> {
    asked.push(creator);
    asked.sort();
    asked.dedup();
    asked
}

/// Tudo limitado à organização. As escritas com tecto recusam por
/// `ensure_quota`.
#[async_trait]
pub trait StructureRepository: Send + Sync {
    async fn branches(&self, org_id: Uuid) -> Result<Vec<Branch>, DomainError>;
    async fn insert_branch(
        &self,
        org_id: Uuid,
        name: &str,
        location: &str,
    ) -> Result<Branch, DomainError>;
    /// Os grupos lêem-se em nome de `viewer`: a tabela só mostra as linhas das
    /// organizações dele (RLS, ADR-0002).
    async fn groups(&self, org_id: Uuid, viewer: Uuid) -> Result<Vec<Group>, DomainError>;
    async fn insert_group(
        &self,
        org_id: Uuid,
        creator: Uuid,
        name: &str,
        members: &[Uuid],
    ) -> Result<Group, DomainError>;
    async fn meeting_rooms(&self, org_id: Uuid) -> Result<Vec<MeetingRoom>, DomainError>;
    async fn insert_meeting_room(
        &self,
        org_id: Uuid,
        name: &str,
        location: &str,
        capacity: i32,
    ) -> Result<MeetingRoom, DomainError>;
}

#[async_trait]
pub trait Membership: Send + Sync {
    /// Dos indicados, os que são membros activos.
    async fn active_among(&self, org_id: Uuid, ids: &[Uuid]) -> Result<Vec<Uuid>, DomainError>;
}
