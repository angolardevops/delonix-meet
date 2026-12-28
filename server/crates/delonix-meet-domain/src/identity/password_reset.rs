//! Reposição da palavra-passe: a que um administrador emite, e o uso de qualquer
//! uma (a pedida por email vive na mesma tabela).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// 24 h: é um token que alguém entrega à mão e que a pessoa usa no mesmo dia.
pub const VALIDITY_HOURS: i64 = 24;

/// Leva o SHA-256 do token, nunca o token.
#[derive(Debug, Clone)]
pub struct NewReset {
    pub user_id: Uuid,
    pub org_id: Uuid,
    pub token_hash: String,
    pub token_prefix: String,
    pub expires_at: DateTime<Utc>,
    pub issued_by: Uuid,
}

/// Quem repôs. `org_id` é `None` numa reposição pedida pela própria pessoa: não
/// age em nome de organização nenhuma.
#[derive(Debug, Clone, Copy)]
pub struct Redeemed {
    pub user_id: Uuid,
    pub org_id: Option<Uuid>,
}

/// O mesmo erro para token errado, usado, revogado e inexistente: distinguir
/// dava um oráculo a quem adivinha.
#[must_use]
pub fn not_found() -> DomainError {
    DomainError::not_found("password_reset.not_found")
}

pub fn ensure_fresh(expires_at: DateTime<Utc>, now: DateTime<Utc>) -> Result<(), DomainError> {
    if expires_at > now {
        return Ok(());
    }
    Err(DomainError::precondition(
        "password_reset.expired",
        "a reposição expirou — peça outra",
    ))
}

/// Um hash local numa conta do Odoo seria sobrescrito no próximo login.
pub fn ensure_local(external: bool) -> Result<(), DomainError> {
    if !external {
        return Ok(());
    }
    Err(DomainError::conflict(
        "account.managed_by_odoo",
        "a password desta conta é a do Odoo: reponha-a no Odoo",
    ))
}

#[async_trait]
pub trait PasswordResetRepository: Send + Sync {
    /// Grava a nova e revoga a pendente: dois tokens válidos eram duas portas.
    async fn issue(&self, reset: &NewReset) -> Result<Uuid, DomainError>;
    /// Gasta o token e grava a palavra-passe, tudo ou nada.
    async fn redeem(&self, token_hash: &str, password: &str) -> Result<Redeemed, DomainError>;
}

/// O membro cuja palavra-passe se repõe.
#[derive(Debug, Clone, Copy)]
pub struct ResetTarget {
    pub role_id: Uuid,
    pub department_id: Option<Uuid>,
}

/// O que se pergunta às contas antes e depois de repor.
#[async_trait]
pub trait AccountGuard: Send + Sync {
    async fn active_member(
        &self,
        org_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<ResetTarget>, DomainError>;
    /// Repor é tomar a conta: vale a regra de nomeação (ADR-0008 §5).
    async fn ensure_can_assign(
        &self,
        org_id: Uuid,
        actor: Uuid,
        role_id: Uuid,
    ) -> Result<(), DomainError>;
    async fn is_external(&self, user_id: Uuid) -> Result<bool, DomainError>;
    async fn end_all_sessions(&self, user_id: Uuid) -> Result<u64, DomainError>;
}
