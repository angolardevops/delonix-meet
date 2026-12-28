//! Contrato da quarentena: quem mais deixa convites sem resposta.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;
use uuid::Uuid;

use crate::Caller;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct QuarantineRow {
    pub user_id: Uuid,
    pub username: String,
    pub count: i64,
}

#[facade(version = "v1")]
pub trait Quarantine {
    /// Do que mais convites deixou sem resposta para o que menos, até 100.
    #[requires("org.administer")]
    async fn ranking(
        &self,
        caller: &Caller,
        period: &str,
    ) -> Result<Vec<QuarantineRow>, DomainError>;
}
