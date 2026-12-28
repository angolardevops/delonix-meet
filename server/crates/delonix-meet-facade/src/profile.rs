//! Contrato das organizações de uma pessoa e das suas definições.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Organization {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct OrgSummary {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub role: String,
    pub member_count: i64,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub retention_days: i32,
    /// Retenção do chat da sala em dias corridos (G9); `null` = promessa por
    /// omissão (até ao fim do dia UTC da última mensagem).
    #[serde(default)]
    pub chat_retention_days: Option<i32>,
    pub max_groups: Option<i32>,
    pub max_rooms: Option<i32>,
    pub max_meetings: Option<i32>,
    /// O papel de quem pede (ADR-0008). `role` continua a ser o texto herdado
    /// (`admin` | `member`), derivado deste.
    pub role_id: Uuid,
    pub role_name: String,
    /// `owner` | `admin` | `member` | `external_guest`, ou `null` num papel personalizado.
    pub role_key: Option<String>,
    /// A org tem membros humanos activos e nenhum Proprietário activo.
    pub owner_missing: bool,
    /// Quem pode enviar SMS a contactos da org: `admins` | `members`.
    pub sms_send_policy: String,
    /// A organização permite o motor de voz do BROWSER (a Web Speech do
    /// Chrome/Edge, que envia o áudio aos servidores da Google). `true` por
    /// omissão — ver a migração 0127: proibir por omissão mudava o
    /// comportamento de quem não o pediu.
    pub allow_web_speech: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct OrgSettingsReq {
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub retention_days: i32,
    /// `null`/omisso = promessa por omissão (fim do dia UTC da última
    /// mensagem); como os outros campos deste pedido, o valor gravado é
    /// sempre o que vier aqui, não um `PATCH` parcial.
    #[serde(default)]
    pub chat_retention_days: Option<i32>,
    // `max_groups`/`max_rooms`/`max_meetings`/`voice_media_backend`/
    // `voice_did_model` SAÍRAM deste pedido de propósito (não as acrescentes
    // de volta): são o plano que a PLATAFORMA vende, não política de
    // tenant — a auditoria de 2026-10-08 encontrou que qualquer admin do
    // próprio tenant as escrevia aqui. A leitura continua em `OrgSummary`
    // (o admin vê o seu plano); a escrita fica para uma rota de operador,
    // atrás de `require_platform_admin`, no PR2 — ainda não existe nesta
    // árvore.
    /// A organização exige autenticação de dois factores. Hoje impede os
    /// membros de removerem o ÚLTIMO factor; não força a inscrição no login.
    /// Omisso => mantém o actual.
    #[serde(default)]
    pub require_mfa: Option<bool>,
    /// A organização permite o motor de voz do browser (a Web Speech, que
    /// envia o áudio aos servidores da Google). `false` PROÍBE-A: os clientes
    /// recebem a política à entrada da sala e o servidor recusa uma frase que
    /// venha marcada com esse motor (`signaling.rs`, `ClientMsg::Transcript`).
    /// Omisso => mantém o actual.
    ///
    /// É política de TENANT e fica aqui de propósito, ao contrário das quotas:
    /// quem decide onde o áudio da sua organização pode ser processado é a
    /// organização, não o plano que a plataforma vende.
    #[serde(default)]
    pub allow_web_speech: Option<bool>,
}

/// Resposta de `POST /api/orgs/{org_id}/settings`: os valores como ficaram
/// gravados (domínio normalizado, retenção limitada a 0–3650).
#[derive(Serialize, utoipa::ToSchema)]
pub struct OrgSettingsUpdated {
    /// Sempre `true`.
    pub ok: bool,
    pub domain: String,
    pub retention_days: i32,
    pub chat_retention_days: Option<i32>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateOrgReq {
    pub name: String,
}

/// Corpo de `POST /api/orgs/{org_id}/upgrade`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpgradeOrgReq {
    /// Nome da empresa (2-80 caracteres).
    pub name: String,
}

/// `#[public]` quer dizer «sem permissão de organização»: limita-se às de quem
/// pede, já autenticado.
#[facade(version = "v1")]
pub trait Organizations {
    #[public]
    async fn mine(&self, user_id: Uuid) -> Result<Vec<OrgSummary>, DomainError>;

    /// Quem não é membro activo recebe «não encontrada».
    #[public]
    async fn get(&self, user_id: Uuid, org_id: Uuid) -> Result<OrgSummary, DomainError>;

    #[public]
    async fn create(&self, user_id: Uuid, cmd: CreateOrgReq) -> Result<Organization, DomainError>;

    /// De particular a empresarial (ADR-0019).
    #[requires("org.administer")]
    async fn upgrade(&self, caller: &Caller, cmd: UpgradeOrgReq)
        -> Result<OrgSummary, DomainError>;

    #[requires("admin.change_retention")]
    async fn update_settings(
        &self,
        caller: &Caller,
        cmd: OrgSettingsReq,
    ) -> Result<OrgSettingsUpdated, DomainError>;
}
