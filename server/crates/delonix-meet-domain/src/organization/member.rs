//! Os membros de uma organização: quem entra, com que papel, e quem sai.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use crate::identity::authorization::SystemRole;

const MIN_USERNAME_BYTES: usize = 2;

#[derive(Debug, Clone)]
pub struct Member {
    pub user_id: Uuid,
    pub username: String,
    pub email: String,
    pub role: String,
    pub title: String,
    pub branch_id: Option<Uuid>,
    pub branch_name: Option<String>,
    pub last_active: Option<DateTime<Utc>>,
    pub phone: Option<String>,
    pub phone_source: Option<String>,
    pub can_sms: bool,
}

#[derive(Debug, Clone)]
pub struct NewMember {
    pub user_id: Uuid,
    pub branch_id: Option<Uuid>,
    pub role: SystemRole,
    pub title: String,
}

/// Por esta porta só se dão dois papéis de sistema.
pub fn role(raw: &str) -> Result<SystemRole, DomainError> {
    match raw {
        "admin" => Ok(SystemRole::Admin),
        "member" => Ok(SystemRole::Member),
        _ => Err(DomainError::invalid("invalid_argument", "role inválido")),
    }
}

/// O endereço tem de ser do domínio da organização, se ela tiver um.
pub fn check_domain(email: &str, domain: Option<&str>) -> Result<(), DomainError> {
    match domain.filter(|d| !d.is_empty()) {
        Some(domain) if email.split('@').nth(1) != Some(domain) => Err(DomainError::invalid(
            "invalid_argument",
            format!("o email tem de ser do domínio da organização (@{domain})"),
        )),
        _ => Ok(()),
    }
}

/// Uma conta de OUTRA organização não se reclama por email, nem com o domínio
/// da organização vazio (R25).
#[must_use]
pub fn belongs_elsewhere(email: &str) -> DomainError {
    DomainError::conflict(
        "conflict",
        format!(
            "a conta {email} já pertence a outra organização; \
             a entrada numa segunda organização tem de ser feita pelo dono da conta"
        ),
    )
}

#[must_use]
pub fn username(asked: Option<&str>, email: &str) -> String {
    let asked = asked.map(str::trim);
    let local = email.split('@').next().unwrap_or("employee");
    asked
        .filter(|s| s.len() >= MIN_USERNAME_BYTES)
        .unwrap_or(local)
        .to_string()
}

pub fn ensure_not_self(actor: Uuid, user_id: Uuid) -> Result<(), DomainError> {
    if actor == user_id {
        return Err(DomainError::invalid(
            "invalid_argument",
            "não podes arquivar o teu próprio acesso",
        ));
    }
    Ok(())
}

/// A pertença e as contas que ela abre. Tudo limitado à organização.
#[async_trait]
pub trait MemberRepository: Send + Sync {
    /// Os activos. `sees_phones` mostra todos os números; sem ele, só o de
    /// `viewer`.
    async fn list(
        &self,
        org_id: Uuid,
        viewer: Uuid,
        sees_phones: bool,
    ) -> Result<Vec<Member>, DomainError>;
    async fn find(&self, org_id: Uuid, user_id: Uuid) -> Result<Option<Member>, DomainError>;
    async fn is_active(&self, org_id: Uuid, user_id: Uuid) -> Result<bool, DomainError>;
    async fn email_domain(&self, org_id: Uuid) -> Result<Option<String>, DomainError>;
    async fn account_by_email(&self, email: &str) -> Result<Option<Uuid>, DomainError>;
    /// Membro activo de outra organização que não esta.
    async fn is_elsewhere(&self, org_id: Uuid, user_id: Uuid) -> Result<bool, DomainError>;
    async fn create_account(
        &self,
        email: &str,
        username: &str,
        password_hash: &str,
    ) -> Result<Uuid, DomainError>;
    /// Junta a pessoa, ou actualiza a filial e o cargo de quem já cá estava.
    /// Uma pertença nova ocupa um lugar, contado com a organização bloqueada.
    /// `true` = é nova.
    async fn enrol(&self, org_id: Uuid, member: &NewMember) -> Result<bool, DomainError>;
    async fn set_role(
        &self,
        org_id: Uuid,
        user_id: Uuid,
        role: SystemRole,
    ) -> Result<(), DomainError>;
    async fn set_title(&self, org_id: Uuid, user_id: Uuid, title: &str) -> Result<(), DomainError>;
    async fn set_branch(
        &self,
        org_id: Uuid,
        user_id: Uuid,
        branch_id: Uuid,
    ) -> Result<(), DomainError>;
    /// `false` = não era membro activo.
    async fn archive(&self, org_id: Uuid, user_id: Uuid, by: Uuid) -> Result<bool, DomainError>;
}

/// O que acontece a quem acaba de entrar (o ramal automático). Nunca falha a
/// entrada.
#[async_trait]
pub trait Welcome: Send + Sync {
    async fn joined(&self, org_id: Uuid, user_id: Uuid);
}
