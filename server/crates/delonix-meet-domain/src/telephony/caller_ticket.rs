//! O bilhete que identifica quem liga, do atendimento até à ponte da sala.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Quem o bilhete identifica.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerIdentity {
    /// O nome com que entra no censo: o da pessoa, ou a etiqueta do ramal da
    /// empresa.
    pub display_name: String,
    /// A pessoa. `None` num ramal da empresa.
    pub member_id: Option<Uuid>,
}

/// Um bilhete por gravar: só o hash do valor.
#[derive(Debug, Clone)]
pub struct NewTicket<'a> {
    pub token_hash: String,
    pub org_id: Uuid,
    pub room_code: &'a str,
    pub extension_id: Uuid,
    pub who: &'a CallerIdentity,
    pub ttl_secs: f64,
}

#[async_trait]
pub trait CallerTickets: Send + Sync {
    /// Grava o bilhete; os gastos e os expirados não ficam a acumular.
    async fn issue(&self, ticket: &NewTicket<'_>) -> Result<(), DomainError>;
    /// Troca-o pela identidade, UMA vez, e só para a sala dele.
    async fn redeem(
        &self,
        token_hash: &str,
        room_code: &str,
    ) -> Result<Option<CallerIdentity>, DomainError>;
    /// Invalida-o. Idempotente.
    async fn discard(&self, token_hash: &str) -> Result<(), DomainError>;
}
