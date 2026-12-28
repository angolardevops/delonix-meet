//! Contrato da importação de pessoas por CSV.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ImportReq {
    /// CSV UTF-8 com cabeçalho: `email` obrigatório; `role` (nome ou chave),
    /// `department` (nome) e `delivery` (`link`|`code`) opcionais.
    pub csv: String,
    /// Valida e diz o que faria, sem escrever.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ImportLine {
    /// Número da linha no ficheiro (o cabeçalho é a 1).
    pub line: usize,
    pub email: String,
    /// `invited` | `updated` | `unchanged` | `error` (em `dry_run`: `would_invite`, `would_update`).
    pub outcome: String,
    pub code: Option<String>,
    pub message: Option<String>,
    pub invitation_id: Option<Uuid>,
    /// Token do convite criado, esta única vez.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ImportReport {
    pub dry_run: bool,
    pub lines: Vec<ImportLine>,
    pub invited: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub errors: usize,
}

/// `within` é o departamento a que quem importa está limitado.
#[facade(version = "v1")]
pub trait Import {
    #[requires("admin.manage_accounts")]
    async fn run(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        cmd: ImportReq,
    ) -> Result<ImportReport, DomainError>;
}
