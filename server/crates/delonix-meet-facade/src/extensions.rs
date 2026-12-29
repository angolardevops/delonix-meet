//! Contrato dos ramais de uma organização.

use crate::Caller;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Serialize, ToSchema)]
pub struct VoiceExtensionInfo {
    pub id: Uuid,
    pub org_id: Uuid,
    /// A pessoa dona do ramal. `null` num ramal da EMPRESA (recepção, sala,
    /// portaria), que se identifica pela etiqueta.
    pub member_id: Option<Uuid>,
    /// Nome do membro dono — junção com `users`, só para exibição na consola.
    /// `null` num ramal da empresa.
    pub member_username: Option<String>,
    pub member_email: Option<String>,
    pub extension: String,
    pub sip_username: String,
    pub label: String,
    pub active: bool,
    pub created_at: DateTime<Utc>,
    /// Estado do PIN: `unset` (por definir), `set` (definido) ou `locked`
    /// (bloqueado por falhas seguidas). O valor do PIN nunca sai numa leitura.
    #[schema(example = "unset")]
    pub pin_state: String,
    /// Número curto que este ramal marca para entrar numa reunião: o
    /// FreeSWITCH atende e pede o PIN da sala. É o mesmo para todos os ramais
    /// (configuração do servidor) e nunca é o número de um ramal.
    pub meeting_access_number: String,
    /// Endereço PÚBLICO do servidor SIP onde o softphone deste ramal se liga
    /// (`VOICE_RAMAIS_PUBLIC_HOST`/`_PORT`/`_TRANSPORT`). `null` quando a
    /// instalação não o configurou — o servidor não adivinha um valor. Não é o
    /// `sip_domain`: esse é o realm do digest, um nome lógico.
    pub sip_server: Option<SipServerInfo>,
}

/// Servidor/proxy SIP público dos ramais. É o mesmo para todos os ramais da
/// instalação (configuração do servidor).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SipServerInfo {
    /// Nome DNS ou IP público.
    #[schema(example = "meet.exemplo.ao")]
    pub host: String,
    #[schema(example = 5070)]
    pub port: u16,
    /// `udp`, `tcp` ou `tls`.
    #[schema(example = "udp")]
    pub transport: String,
    /// O proxy pronto a colar no softphone: `sip:host:porta;transport=x`.
    #[schema(example = "sip:meet.exemplo.ao:5070;transport=udp")]
    pub uri: String,
}

/// Resposta de criação/regeneração: inclui a password SIP em claro, UMA VEZ —
/// o mesmo padrão de revelação única que `apikeys::CreatedKey` já usa.
#[derive(Serialize, ToSchema)]
pub struct CreatedExtension {
    #[serde(flatten)]
    pub extension: VoiceExtensionInfo,
    /// A password SIP em claro — copiar agora para o softphone; não é
    /// mostrada outra vez (só fica o hash e o HA1 na base).
    pub sip_password: String,
    /// Domínio SIP a usar junto com `sip_username`/`sip_password` na
    /// configuração da conta do softphone. É o realm do digest — um nome
    /// lógico, que pode não resolver em DNS; o endereço a que o softphone se
    /// liga é `sip_server`.
    pub sip_domain: String,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateExtensionReq {
    /// A pessoa dona do ramal. Ausente = ramal da EMPRESA (recepção, sala,
    /// portaria): a etiqueta passa a ser obrigatória e o ramal nasce sem PIN.
    #[serde(default)]
    pub member_id: Option<Uuid>,
    pub extension: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateExtensionReq {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub active: Option<bool>,
}

/// O intervalo de onde saem os números automáticos de uma organização.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct ExtensionRange {
    /// Primeiro número do intervalo (3 a 5 dígitos, sem zero à esquerda).
    #[schema(example = 1000)]
    pub range_start: u32,
    /// Último número do intervalo, inclusive.
    #[schema(example = 1999)]
    pub range_end: u32,
    /// Atribuir um ramal automaticamente a quem entra na organização (R278).
    /// Desligado por omissão.
    #[serde(default)]
    pub auto_assign_on_join: bool,
}

/// O que o `PUT` do intervalo aceita.
#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
pub struct PutExtensionRangeReq {
    #[schema(example = 1000)]
    pub range_start: u32,
    #[schema(example = 1999)]
    pub range_end: u32,
    /// Ausente = MANTER o que está gravado. Um cliente que só conhece o
    /// intervalo não desliga a atribuição automática sem querer.
    #[serde(default)]
    pub auto_assign_on_join: Option<bool>,
}

/// Um ramal criado pela atribuição em massa. Sem password SIP: ninguém a viu
/// — o administrador regenera-a por ramal quando for configurar o aparelho.
#[derive(Debug, Serialize, ToSchema)]
pub struct AssignedExtension {
    pub id: Uuid,
    pub member_id: Uuid,
    pub member_username: String,
    pub extension: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AssignMissingResp {
    /// Ramais criados NESTA chamada.
    pub assigned: Vec<AssignedExtension>,
    /// Pessoas activas que já tinham ramal antes da chamada.
    pub already_assigned: usize,
    /// Pessoas activas que continuam sem ramal depois desta chamada, por
    /// tecto do lote ou por o intervalo se ter esgotado.
    pub remaining: usize,
    /// `true` se não há mais números livres no intervalo: alargar o intervalo
    /// é a única forma de `remaining` chegar a zero.
    pub range_exhausted: bool,
    pub range_start: u32,
    pub range_end: u32,
}

#[facade(version = "v1")]
pub trait Extensions {
    #[requires("org.administer")]
    async fn list(&self, caller: &Caller) -> Result<Vec<VoiceExtensionInfo>, DomainError>;

    /// A password SIP sai nesta resposta e em mais nenhuma.
    #[requires("org.administer")]
    async fn create(
        &self,
        caller: &Caller,
        req: CreateExtensionReq,
    ) -> Result<CreatedExtension, DomainError>;

    #[requires("org.administer")]
    async fn update(
        &self,
        caller: &Caller,
        id: Uuid,
        req: UpdateExtensionReq,
    ) -> Result<VoiceExtensionInfo, DomainError>;

    /// Como em `create`, a password nova sai uma vez.
    #[requires("org.administer")]
    async fn regenerate_password(
        &self,
        caller: &Caller,
        id: Uuid,
    ) -> Result<CreatedExtension, DomainError>;

    #[requires("org.administer")]
    async fn delete(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError>;

    #[requires("org.administer")]
    async fn range(&self, caller: &Caller) -> Result<ExtensionRange, DomainError>;

    /// Só decide de onde saem os PRÓXIMOS números automáticos.
    #[requires("org.administer")]
    async fn set_range(
        &self,
        caller: &Caller,
        req: PutExtensionRangeReq,
    ) -> Result<ExtensionRange, DomainError>;

    /// Um ramal a cada pessoa activa que ainda não tem, por lotes.
    #[requires("org.administer")]
    async fn assign_missing(&self, caller: &Caller) -> Result<AssignMissingResp, DomainError>;
}
