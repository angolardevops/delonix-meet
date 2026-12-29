//! Contrato da entrada na sala embebida noutro produto (ADR-0033).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryTicketReq {
    /// A pessoa, pelo email. Tem de ser da organização da chave.
    pub email: String,
    /// O nome, para a conta que ainda não exista.
    #[serde(default)]
    pub name: Option<String>,
    /// A origem da página que vai mostrar a sala (`https://360.exemplo.ao`).
    /// Tem de estar em `EMBED_ORIGINS`.
    pub origin: String,
}

#[derive(Serialize, ToSchema)]
pub struct EntryTicketResp {
    /// 256 bits; serve uma vez.
    pub ticket: String,
    /// Validade, em segundos.
    pub expires_in: i64,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryReq {
    pub ticket: String,
    /// A origem de quem entregou o bilhete, como o browser a disse à página.
    pub origin: String,
}
