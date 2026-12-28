//! Os convites para uma organização. O token é a credencial: só existe na
//! resposta que o cria, e guarda-se o hash.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub use crate::identity::api_key::RepositoryError;

const PREFIX_LEN: usize = 8;

/// Uma semana.
pub const DEFAULT_INVITE_HOURS: i64 = 168;
pub const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

#[must_use]
pub fn new_token(delivery: &str) -> String {
    if delivery == "code" {
        let bytes: [u8; 10] = delonix_meet_core::crypto::random_bytes();
        bytes
            .iter()
            .map(|b| CODE_ALPHABET[*b as usize % CODE_ALPHABET.len()] as char)
            .collect()
    } else {
        delonix_meet_core::crypto::prefixed_token("dlxi_")
    }
}

#[must_use]
pub fn token_hash(token: &str) -> String {
    delonix_meet_core::crypto::sha256_hex(token.trim().to_uppercase_if_code())
}

trait CodeNorm {
    fn to_uppercase_if_code(&self) -> String;
}
impl CodeNorm for str {
    /// Os códigos curtos escrevem-se à mão: sem maiúsculas nem hífenes.
    fn to_uppercase_if_code(&self) -> String {
        if self.starts_with("dlxi_") {
            self.to_string()
        } else {
            self.replace('-', "").to_uppercase()
        }
    }
}

#[derive(Debug, Clone)]
pub struct Invitation {
    pub id: Uuid,
    pub org_id: Uuid,
    pub email: String,
    pub role_id: Uuid,
    pub role_name: String,
    pub department_id: Option<Uuid>,
    pub department_name: Option<String>,
    pub external: bool,
    pub delivery: String,
    pub token_prefix: String,
    pub status: String,
    pub expires_at: DateTime<Utc>,
    pub invited_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub resent_at: Option<DateTime<Utc>>,
    pub accepted_at: Option<DateTime<Utc>>,
}

impl Invitation {
    /// Quem só gere um departamento não vê nem mexe nos convites dos outros.
    pub fn ensure_within(&self, department: Option<Uuid>) -> Result<(), DomainError> {
        if department.is_some_and(|d| self.department_id != Some(d)) {
            return Err(super::directory::outside_department());
        }
        Ok(())
    }

    pub fn ensure_resendable(&self) -> Result<(), DomainError> {
        if matches!(self.status.as_str(), "pending" | "expired") {
            return Ok(());
        }
        Err(DomainError::conflict(
            "invitation.not_pending",
            "só se reenvia um convite pendente ou expirado",
        ))
    }
}

#[must_use]
pub fn not_pending() -> DomainError {
    DomainError::conflict("invitation.not_pending", "o convite já não está pendente")
}

/// O estado pedido na lista; omisso são os pendentes.
pub fn status_filter(raw: Option<String>) -> Result<String, DomainError> {
    let status = raw.unwrap_or_else(|| "pending".into());
    if !matches!(
        status.as_str(),
        "pending" | "accepted" | "revoked" | "expired" | "all"
    ) {
        return Err(
            DomainError::invalid("invitation.invalid_status", "estado desconhecido")
                .with_field("status", "pending | accepted | revoked | expired | all"),
        );
    }
    Ok(status)
}

/// O que se guarda de um token.
pub struct StoredToken {
    pub hash: String,
    /// Para o reconhecer na consola.
    pub prefix: String,
}

impl StoredToken {
    #[must_use]
    pub fn of(token: &str) -> Self {
        Self {
            hash: token_hash(token),
            prefix: token.chars().take(PREFIX_LEN).collect(),
        }
    }
}

/// A última linha mostrada, por data de criação.
#[derive(Debug, Clone, Copy)]
pub struct InvitationPosition {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

pub struct InvitationSearch {
    pub status: String,
    pub department_id: Option<Uuid>,
    pub after: Option<InvitationPosition>,
    pub limit: i64,
}

#[async_trait]
pub trait InvitationRepository: Send + Sync {
    async fn list(
        &self,
        org_id: Uuid,
        search: &InvitationSearch,
    ) -> Result<Vec<Invitation>, RepositoryError>;
    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<Invitation>, RepositoryError>;
    /// `false`: já não estava pendente.
    async fn revoke(&self, org_id: Uuid, id: Uuid) -> Result<bool, RepositoryError>;
    /// Troca o token e a validade. `false`: já não estava pendente.
    async fn rotate(
        &self,
        org_id: Uuid,
        id: Uuid,
        token: &StoredToken,
        hours: i64,
    ) -> Result<bool, RepositoryError>;
    /// Passa a `expired` os pendentes fora de prazo; devolve quantos.
    async fn expire_overdue(&self) -> Result<u64, RepositoryError>;
}

/// As regras de entrada da organização que os convites consultam.
#[async_trait]
pub trait GuestPolicy: Send + Sync {
    /// Quantas horas dura o acesso (e o convite) de um convidado externo.
    async fn external_guest_hours(&self, org_id: Uuid) -> Result<i64, DomainError>;
}

/// O convite por correio. Nunca falha: devolve o canal por que foi.
#[async_trait]
pub trait InvitationMailer: Send + Sync {
    async fn send(&self, invitation: &Invitation, token: &str, hours: i64) -> &'static str;
}
