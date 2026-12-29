//! Contrato da conta SIP de uma organização e do estado do registo dela.

use crate::Caller;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SipSettings {
    /// `null` antes de configurado.
    pub configured: bool,
    pub domain: Option<String>,
    pub sbc_host: Option<String>,
    pub transport: Option<String>,
    pub srtp: Option<String>,
    pub codecs: Vec<String>,
    pub username: Option<String>,
    pub password_configured: bool,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize, ToSchema)]
pub struct PutSipSettingsReq {
    /// `sip.delonix.co.ao`.
    pub domain: String,
    #[serde(default)]
    pub sbc_host: String,
    /// `tls` | `tcp` | `udp`.
    pub transport: String,
    /// `mandatory` | `optional` | `off` (diferente de `off` exige `tls`).
    pub srtp: String,
    /// Ordem de preferência, dos conhecidos: OPUS, G722, PCMA, PCMU, G729, GSM, iLBC, SPEEX.
    #[serde(default)]
    pub codecs: Vec<String>,
    #[serde(default)]
    pub username: String,
    /// Write-only. Ausente mantém; `""` apaga.
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct RevealReq {
    /// Password da conta de quem pede.
    #[serde(default)]
    pub password: Option<String>,
    /// Ou um código MFA (TOTP ou de recuperação), para contas sem password
    /// local (SSO).
    #[serde(default)]
    pub mfa_code: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct RevealedCredentials {
    pub domain: String,
    pub username: String,
    pub password: String,
}

#[derive(Serialize, ToSchema)]
pub struct ComponentStatus {
    pub software: String,
    pub version: Option<String>,
    pub uptime_secs: Option<u64>,
}

#[derive(Serialize, ToSchema)]
pub struct TrunkCounts {
    pub total: usize,
    pub up: usize,
    pub degraded: usize,
    pub down: usize,
    pub unknown: usize,
}

#[derive(Serialize, ToSchema)]
pub struct Channels {
    /// Soma dos canais em uso MEDIDOS; `null` se nenhum tronco foi medido.
    pub in_use: Option<u64>,
    /// Soma dos máximos declarados dos troncos activos.
    pub max: i64,
}

#[derive(Serialize, ToSchema)]
pub struct Quality {
    /// Média, das chamadas com medida na janela; `null` sem chamadas (`reason`).
    pub jitter_ms: Option<f64>,
    pub loss_pct: Option<f64>,
    pub mos: Option<f64>,
    pub calls: i64,
    pub window_hours: i64,
    /// `no_calls_in_window`.
    pub reason: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct SipRegistration {
    /// `healthy` | `degraded` | `down` | `not_configured`.
    pub state: String,
    /// `sip_not_configured`, `media_server_unreachable`, `sbc_unreachable`,
    /// `sbc_not_configured`, `trunk_down`, `trunk_degraded`, `settings_missing`.
    pub reasons: Vec<String>,
    /// Configurado pela org (não medido).
    pub domain: Option<String>,
    pub sbc_host: Option<String>,
    pub transport: Option<String>,
    pub srtp: Option<String>,
    pub codecs_configured: Vec<String>,
    /// Medido no SBC (Kamailio); `null` sem medida (`sbc_error`).
    pub sbc: Option<ComponentStatus>,
    pub sbc_error: Option<String>,
    /// Medido no media server (FreeSWITCH); `null` sem medida (`media_error`).
    pub media: Option<ComponentStatus>,
    pub media_error: Option<String>,
    /// Codecs de saída que o FreeSWITCH diz oferecer.
    pub codecs_offered: Vec<String>,
    pub sessions_active: Option<u32>,
    pub channels: Channels,
    pub trunks: TrunkCounts,
    pub quality: Quality,
    pub measured_at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct RestartResp {
    /// Gateways a que se pediu novo registo.
    pub gateways: usize,
}

#[facade(version = "v1")]
pub trait TelephonySip {
    /// Sem a password.
    #[requires("org.administer")]
    async fn settings(&self, caller: &Caller) -> Result<SipSettings, DomainError>;

    #[requires("org.administer")]
    async fn save(
        &self,
        caller: &Caller,
        req: PutSipSettingsReq,
    ) -> Result<SipSettings, DomainError>;

    /// A password, a quem prova outra vez que é quem é.
    #[requires("org.administer")]
    async fn reveal(
        &self,
        caller: &Caller,
        req: RevealReq,
    ) -> Result<RevealedCredentials, DomainError>;

    /// Medido agora.
    #[requires("org.administer")]
    async fn registration(&self, caller: &Caller) -> Result<SipRegistration, DomainError>;

    /// Pede novo registo de todos os troncos ligados; não espera por ele.
    #[requires("org.administer")]
    async fn restart(&self, caller: &Caller) -> Result<RestartResp, DomainError>;
}
