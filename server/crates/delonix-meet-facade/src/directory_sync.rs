//! Contrato da sincronização de membros pelo directório da empresa.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;
use uuid::Uuid;

use crate::Caller;

#[derive(Debug, Clone)]
pub struct SyncedMember {
    pub id: Uuid,
    pub email: String,
    pub username: String,
    pub external_id: Option<String>,
    pub active: bool,
}

pub struct SyncQuery {
    pub email: Option<String>,
    pub offset: i64,
    pub limit: i64,
}

pub struct SyncPage {
    /// O total da organização, não o tamanho da página: é por ele que o
    /// provedor decide quando parar.
    pub total: i64,
    pub items: Vec<SyncedMember>,
}

pub struct EnrolMember {
    pub email: String,
    pub name: String,
    pub external_id: Option<String>,
    pub active: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ScimTokenResp {
    /// Em claro, **uma vez só**. Depois disto só existe o hash.
    pub token: String,
    /// Os primeiros 12 caracteres, o que fica visível na configuração.
    pub prefix: String,
    /// O caminho base a dar ao provedor.
    pub base_url: String,
}

/// Quem chama é o directório de UMA organização: a do token que apresentou.
#[facade(version = "v1")]
pub trait DirectorySync {
    #[requires("directory.sync")]
    async fn list(&self, caller: &Caller, query: SyncQuery) -> Result<SyncPage, DomainError>;

    #[requires("directory.sync")]
    async fn get(&self, caller: &Caller, id: Uuid) -> Result<SyncedMember, DomainError>;

    #[requires("directory.sync")]
    async fn enrol(&self, caller: &Caller, cmd: EnrolMember) -> Result<SyncedMember, DomainError>;

    /// Desligar SUSPENDE, não apaga, e termina as sessões da pessoa.
    #[requires("directory.sync")]
    async fn set_active(&self, caller: &Caller, id: Uuid, active: bool) -> Result<(), DomainError>;

    #[requires("directory.sync")]
    async fn rename(&self, caller: &Caller, id: Uuid, name: String) -> Result<(), DomainError>;

    /// Invalida o token anterior.
    #[requires("org.administer")]
    async fn rotate_token(&self, caller: &Caller) -> Result<ScimTokenResp, DomainError>;

    /// A organização de um token, se servir. `#[public]`: é a autenticação.
    #[public]
    async fn identify(&self, token: String) -> Result<Option<Uuid>, DomainError>;
}
