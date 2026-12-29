//! Contrato dos números públicos atribuídos a ramais.

use crate::Caller;
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
pub struct AssignExtensionDidReq {
    pub did_id: Uuid,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExtensionDidInfo {
    pub did_id: Uuid,
    pub e164: String,
}

#[facade(version = "v1")]
pub trait ExtensionNumbers {
    /// Quem ligar para o número passa a tocar DIRECTAMENTE no ramal.
    #[requires("org.administer")]
    async fn assign(
        &self,
        caller: &Caller,
        extension: Uuid,
        req: AssignExtensionDidReq,
    ) -> Result<ExtensionDidInfo, DomainError>;

    /// O número volta a ficar livre. Sem número atribuído, não é um erro.
    #[requires("org.administer")]
    async fn release(&self, caller: &Caller, extension: Uuid) -> Result<(), DomainError>;
}
