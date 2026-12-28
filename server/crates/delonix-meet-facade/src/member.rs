//! Contrato dos membros de uma organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Employee {
    pub user_id: Uuid,
    pub username: String,
    pub email: String,
    pub role: String,
    pub title: String,
    pub branch_id: Option<Uuid>,
    pub branch_name: Option<String>,
    /// Último evento de auditoria do membro (login, etc.). Só preenchido na listagem.
    pub last_active: Option<DateTime<Utc>>,
    /// Telefone E.164 do membro NESTA org. Só o vê um admin ou o próprio; para
    /// os colegas vai `null` e basta-lhes `can_sms`.
    pub phone: Option<String>,
    /// `odoo` | `manual` | `null` — quem escreveu o número (ver migração 0060).
    pub phone_source: Option<String>,
    /// Tem número e não desligou os SMS de contactos. Não diz se QUEM PERGUNTA
    /// pode enviar: isso é a política da org.
    pub can_sms: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct AddEmployeeReq {
    /// Adicionar por email: se o utilizador existir liga-o; senão cria a conta.
    pub email: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub branch_id: Option<Uuid>,
}

/// O colaborador adicionado e, SÓ quando a conta nasceu sem password
/// indicada, a password temporária gerada — mostrada uma vez.
#[derive(Serialize, utoipa::ToSchema)]
pub struct AddEmployeeResp {
    #[serde(flatten)]
    pub employee: Employee,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temporary_password: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct UpdateEmployeeReq {
    pub role: Option<String>,
    pub title: Option<String>,
    pub branch_id: Option<Uuid>,
}

#[facade(version = "v1")]
pub trait Members {
    /// `sees_phones`: um administrador vê os números; os colegas, só o seu.
    #[requires("org.member")]
    async fn list(&self, caller: &Caller, sees_phones: bool) -> Result<Vec<Employee>, DomainError>;

    /// Cria a conta se o endereço não existir. Nunca reclama a de outra
    /// organização.
    #[requires("admin.manage_accounts")]
    async fn add(
        &self,
        caller: &Caller,
        cmd: AddEmployeeReq,
    ) -> Result<AddEmployeeResp, DomainError>;

    #[requires("admin.manage_accounts")]
    async fn update(
        &self,
        caller: &Caller,
        user_id: Uuid,
        cmd: UpdateEmployeeReq,
    ) -> Result<Employee, DomainError>;

    /// Arquiva o acesso; a conta fica.
    #[requires("admin.manage_accounts")]
    async fn remove(&self, caller: &Caller, user_id: Uuid) -> Result<(), DomainError>;
}
