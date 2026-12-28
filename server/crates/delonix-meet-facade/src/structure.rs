//! Contrato da estrutura de uma organização: filiais, grupos e salas físicas.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Branch {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub location: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Group {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub member_count: i64,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct MeetingRoom {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub location: String,
    pub capacity: i32,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateBranchReq {
    pub name: String,
    #[serde(default)]
    pub location: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateGroupReq {
    pub name: String,
    #[serde(default)]
    pub member_ids: Vec<Uuid>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateMeetingRoomReq {
    pub name: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub capacity: i32,
}

/// Qualquer membro lê e cria grupos; filiais e salas são do administrador.
#[facade(version = "v1")]
pub trait Structure {
    #[requires("org.member")]
    async fn branches(&self, caller: &Caller) -> Result<Vec<Branch>, DomainError>;

    #[requires("org.administer")]
    async fn create_branch(
        &self,
        caller: &Caller,
        cmd: CreateBranchReq,
    ) -> Result<Branch, DomainError>;

    #[requires("org.member")]
    async fn groups(&self, caller: &Caller) -> Result<Vec<Group>, DomainError>;

    /// Quem cria entra sempre; quem não é da organização é ignorado.
    #[requires("org.member")]
    async fn create_group(
        &self,
        caller: &Caller,
        cmd: CreateGroupReq,
    ) -> Result<Group, DomainError>;

    #[requires("org.member")]
    async fn meeting_rooms(&self, caller: &Caller) -> Result<Vec<MeetingRoom>, DomainError>;

    #[requires("org.administer")]
    async fn create_meeting_room(
        &self,
        caller: &Caller,
        cmd: CreateMeetingRoomReq,
    ) -> Result<MeetingRoom, DomainError>;
}
