//! Contrato do PIN de um ramal e dos bilhetes que configuram um softphone.

use crate::Caller;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// O ramal de quem pede, visto pela própria pessoa.
#[derive(Debug, Serialize, ToSchema)]
pub struct MyExtension {
    pub id: Uuid,
    #[schema(example = "1004")]
    pub extension: String,
    pub label: String,
    pub active: bool,
    /// `unset` (por definir), `set` (definido) ou `locked` (bloqueado).
    #[schema(example = "set")]
    pub pin_state: String,
    /// Número curto que o ramal marca para entrar numa reunião.
    pub meeting_access_number: String,
}

#[derive(Deserialize, ToSchema)]
pub struct SetPinReq {
    /// Seis dígitos. Recusados: todos iguais, sequências, e o que contém o
    /// número do ramal.
    #[schema(example = "482913")]
    pub pin: String,
}

/// Um PIN acabado de gerar. Sai UMA vez: só o hash fica guardado.
#[derive(Serialize, ToSchema)]
pub struct GeneratedPin {
    #[schema(example = "482913")]
    pub pin: String,
    /// O ramal a que o PIN pertence.
    #[schema(example = "1004")]
    pub extension: String,
}

/// Um bilhete acabado de emitir. O URL leva o token: mostra-se uma vez. Sem
/// `Debug` de propósito — o URL É a credencial, e um `{:?}` punha-o num registo.
#[derive(Serialize, ToSchema)]
pub struct ProvisioningTicket {
    /// O URL que o Linphone descarrega («remote provisioning»). A consola põe-no
    /// num QR; serve uma vez.
    #[schema(example = "https://meet.exemplo.ao/api/public/extension-provisioning/3f9c…")]
    pub provisioning_url: String,
    /// Depois disto o URL já não serve.
    pub expires_at: DateTime<Utc>,
    /// O ramal que o QR configura.
    #[schema(example = "1004")]
    pub extension: String,
}

/// A própria pessoa, no seu ramal.
#[facade(version = "v1")]
pub trait MyExtensionAccess {
    #[requires("org.member")]
    async fn mine(&self, caller: &Caller) -> Result<MyExtension, DomainError>;

    #[requires("org.member")]
    async fn set_my_pin(&self, caller: &Caller, req: SetPinReq) -> Result<(), DomainError>;

    /// O PIN sai nesta resposta e em mais nenhuma.
    #[requires("org.member")]
    async fn regenerate_my_pin(&self, caller: &Caller) -> Result<GeneratedPin, DomainError>;

    #[requires("org.member")]
    async fn my_ticket(&self, caller: &Caller) -> Result<ProvisioningTicket, DomainError>;
}

/// O administrador, nos ramais da organização.
#[facade(version = "v1")]
pub trait ExtensionAccess {
    /// Só num ramal da empresa: o PIN de uma pessoa é dela.
    #[requires("org.administer")]
    async fn set_pin(&self, caller: &Caller, id: Uuid, req: SetPinReq) -> Result<(), DomainError>;

    /// Como em `set_pin`, só num ramal da empresa.
    #[requires("org.administer")]
    async fn regenerate_pin(&self, caller: &Caller, id: Uuid) -> Result<GeneratedPin, DomainError>;

    /// Em qualquer ramal: é como se força uma pessoa a gerar outro.
    #[requires("org.administer")]
    async fn clear_pin(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError>;

    #[requires("org.administer")]
    async fn ticket(&self, caller: &Caller, id: Uuid) -> Result<ProvisioningTicket, DomainError>;
}
