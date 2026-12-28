//! Contrato da prova de posse do domínio de email de uma organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;

use crate::Caller;

#[derive(Serialize, utoipa::ToSchema)]
pub struct DomainVerificationStatus {
    pub domain: String,
    /// Nome e valor do registo TXT que o admin tem de publicar.
    pub record_name: String,
    pub record_value: String,
    pub verified: bool,
    pub verified_at: Option<DateTime<Utc>>,
}

#[facade(version = "v1")]
pub trait DomainProof {
    /// O registo TXT a publicar, e se já está verificado.
    #[requires("org.administer")]
    async fn status(&self, caller: &Caller) -> Result<DomainVerificationStatus, DomainError>;

    /// Consulta o DNS agora. Repetir depois de verificado só confirma.
    #[requires("org.administer")]
    async fn check(&self, caller: &Caller) -> Result<DomainVerificationStatus, DomainError>;
}
