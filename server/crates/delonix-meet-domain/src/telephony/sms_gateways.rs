//! Por onde uma organização manda SMS: os gateways, os telefones e modems que
//! eles anunciam, e o ponto de envio escolhido (ADR-0005).

use super::money::Money;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Um dispositivo ou gateway sem relatório há mais do que isto está desligado.
pub const ONLINE_WINDOW_SECS: i64 = 30;
const NAME_MAX: usize = 60;
const DEFAULT_NAME: &str = "Gateway USB";
/// O que se guarda do token em claro, para o administrador o reconhecer.
const PREFIX_LEN: usize = 13;

#[derive(Debug, Clone)]
pub struct Gateway {
    pub id: Uuid,
    pub name: String,
    pub prefix: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub online: bool,
}

/// O nome dado, ou um que se perceba.
#[must_use]
pub fn gateway_name(given: &str) -> String {
    let name: String = given.trim().chars().take(NAME_MAX).collect();
    if name.is_empty() {
        return DEFAULT_NAME.into();
    }
    name
}

#[must_use]
pub fn token_prefix(token: &str) -> String {
    token.chars().take(PREFIX_LEN).collect()
}

#[derive(Debug)]
pub struct NewGateway {
    pub org_id: Uuid,
    pub name: String,
    pub prefix: String,
    /// O resumo do token, nunca o próprio.
    pub token_hash: String,
    pub created_by: Uuid,
}

/// Um telefone ou modem, como o agente o anunciou pela última vez.
#[derive(Debug, Clone)]
pub struct SmsDevice {
    pub id: Uuid,
    pub gateway_id: Uuid,
    pub gateway_name: String,
    pub device_key: String,
    pub vendor_id: String,
    pub product_id: String,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial: Option<String>,
    pub kind: String,
    pub transport: String,
    pub port: Option<String>,
    pub capable: bool,
    pub reason: Option<String>,
    pub operator_name: Option<String>,
    pub signal_percent: Option<i32>,
    pub last_seen_at: DateTime<Utc>,
    pub online: bool,
    pub selected: bool,
}

/// Um dispositivo desta organização que se quer para ponto de envio.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub capable: bool,
    pub reason: Option<String>,
}

impl Candidate {
    pub fn ensure_capable(self) -> Result<(), DomainError> {
        if self.capable {
            return Ok(());
        }
        let why = self.reason;
        Err(DomainError::precondition(
            "failed_precondition",
            why.unwrap_or_else(|| "este dispositivo não consegue enviar SMS".into()),
        ))
    }
}

/// Um dispositivo com o que enviou hoje.
#[derive(Debug, Clone)]
pub struct DeviceActivity {
    pub id: Uuid,
    pub gateway_name: String,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub kind: String,
    pub capable: bool,
    pub reason: Option<String>,
    pub operator_name: Option<String>,
    pub online: bool,
    pub selected: bool,
    pub battery_percent: Option<i32>,
    pub balance_at: Option<DateTime<Utc>>,
    pub sent_today: i64,
    pub failed_today: i64,
    /// Como o agente o reportou pela última vez.
    pub balance: Option<Money>,
}

impl DeviceActivity {
    #[must_use]
    pub fn kind(&self) -> &'static str {
        if self.kind.starts_with("android") {
            "phone_gateway"
        } else {
            "usb_modem"
        }
    }

    #[must_use]
    pub fn state(&self) -> &'static str {
        match (self.capable, self.online) {
            (false, _) => "not_capable",
            (true, true) => "active",
            (true, false) => "offline",
        }
    }

    #[must_use]
    pub fn name(&self) -> String {
        match (&self.manufacturer, &self.product) {
            (Some(m), Some(p)) => format!("{m} {p}"),
            (None, Some(one)) | (Some(one), None) => one.clone(),
            (None, None) => self.gateway_name.clone(),
        }
    }
}

/// Uma operadora do plano de numeração, e se a instalação tem ligação a ela.
#[derive(Debug, Clone)]
pub struct OperatorLink {
    pub operator: &'static str,
    pub label: &'static str,
    pub prefixes: Vec<&'static str>,
    pub configured: bool,
}

/// Enviadas e falhadas hoje por uma operadora.
#[derive(Debug, Clone)]
pub struct OperatorActivity {
    pub operator: String,
    pub sent: i64,
    pub failed: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct Totals {
    pub sent_today: i64,
    pub failed_today: i64,
    pub queued: i64,
}

#[async_trait]
pub trait SmsGatewayRepository: Send + Sync {
    /// Os não revogados, do mais antigo para o mais recente.
    async fn gateways(&self, org: Uuid) -> Result<Vec<Gateway>, DomainError>;
    async fn create(&self, new: &NewGateway) -> Result<Uuid, DomainError>;
    /// Os dispositivos saem com ele: a rota da organização deixa de apontar para
    /// um telefone que já ninguém alcança. `false` se não existia nela.
    async fn revoke(&self, org: Uuid, gateway: Uuid) -> Result<bool, DomainError>;
    async fn devices(&self, org: Uuid) -> Result<Vec<SmsDevice>, DomainError>;
    async fn route(&self, org: Uuid) -> Result<Option<Uuid>, DomainError>;
    /// `None` se não é desta organização ou o gateway dele foi revogado.
    async fn candidate(&self, org: Uuid, device: Uuid) -> Result<Option<Candidate>, DomainError>;
    async fn set_route(&self, org: Uuid, device: Option<Uuid>, by: Uuid)
        -> Result<(), DomainError>;
}

/// As contagens do dia, em Luanda.
#[async_trait]
pub trait SmsActivityRepository: Send + Sync {
    async fn day_start(&self) -> Result<DateTime<Utc>, DomainError>;
    async fn by_device(
        &self,
        org: Uuid,
        since: DateTime<Utc>,
    ) -> Result<Vec<DeviceActivity>, DomainError>;
    async fn by_operator(
        &self,
        org: Uuid,
        since: DateTime<Utc>,
    ) -> Result<Vec<OperatorActivity>, DomainError>;
    async fn totals(&self, org: Uuid, since: DateTime<Utc>) -> Result<Totals, DomainError>;
}

/// O token de um agente. Sem `Debug`: em claro só existe na resposta que o cria.
pub struct GatewayToken {
    pub plain: String,
    pub hash: String,
}

pub trait GatewayTokens: Send + Sync {
    fn new_token(&self) -> GatewayToken;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gateway_always_has_a_name_and_shows_little_of_its_token() {
        assert_eq!(gateway_name("  "), "Gateway USB");
        assert_eq!(gateway_name(" Balcão "), "Balcão");
        assert_eq!(gateway_name(&"á".repeat(90)).chars().count(), 60);
        assert_eq!(token_prefix("dlxg_0123456789abcdef"), "dlxg_01234567");
    }

    #[test]
    fn a_device_that_cannot_send_says_why() {
        let refused = |reason: Option<&str>| {
            let candidate = Candidate {
                capable: false,
                reason: reason.map(Into::into),
            };
            candidate.ensure_capable().unwrap_err().to_string()
        };
        assert!(refused(Some("sem SIM")).contains("sem SIM"));
        assert!(refused(None).contains("não consegue enviar"));
    }
}
