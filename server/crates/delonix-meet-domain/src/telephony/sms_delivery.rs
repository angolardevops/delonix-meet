//! A entrega dos SMS em fila: o que um agente anuncia e devolve, e o envio às
//! operadoras (ADR-0005). No máximo uma vez: nada volta à fila.

use super::{
    money::{parse_amount_e4, Currency, Money},
    sms_codec::Encoded,
    sms_sending::Operator,
};
use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub const MAX_DEVICES_PER_REPORT: usize = 64;
/// Uma mensagem não reclamada ou não confirmada ao fim disto falha.
pub const STALE_MINUTES: i32 = 10;
const KEY_MAX: usize = 200;
const TEXT_MAX: usize = 200;
const USB_ID_MAX: usize = 8;
const KINDS: [&str; 5] = [
    "modem",
    "android_adb",
    "android_mtp",
    "mass_storage_modem",
    "unknown",
];
const TRANSPORTS: [&str; 3] = ["at_serial", "modemmanager", "none"];

/// Um agente autenticado pelo token do seu gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Agent {
    pub gateway_id: Uuid,
    pub org_id: Uuid,
}

fn clip(text: Option<String>) -> Option<String> {
    text.map(|v| v.chars().take(TEXT_MAX).collect::<String>())
        .filter(|v| !v.is_empty())
}

/// Um telefone ou modem, como o agente o vê agora.
#[derive(Debug, Clone, Default)]
pub struct SeenDevice {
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
    pub battery_percent: Option<i32>,
    /// `None` mantém o último saldo conhecido.
    pub balance: Option<Money>,
}

impl SeenDevice {
    /// Recusa o que não se reconhece e corta o que é texto livre.
    pub fn checked(self) -> Result<Self, DomainError> {
        let refuse = |why: &str| Err(DomainError::invalid("invalid_argument", why));
        if self.device_key.is_empty() || self.device_key.len() > KEY_MAX {
            return refuse("device_key inválido");
        }
        if !KINDS.contains(&self.kind.as_str()) || !TRANSPORTS.contains(&self.transport.as_str()) {
            return refuse("kind ou transport desconhecido");
        }
        let percent = |p: Option<i32>| p.map(|p| p.clamp(0, 100));
        let usb_id = |id: &str| id.chars().take(USB_ID_MAX).collect::<String>();
        Ok(Self {
            vendor_id: usb_id(&self.vendor_id),
            product_id: usb_id(&self.product_id),
            manufacturer: clip(self.manufacturer),
            product: clip(self.product),
            serial: clip(self.serial),
            port: clip(self.port),
            // Sem transporte não é capaz, diga o agente o que disser.
            capable: self.capable && self.transport != "none",
            reason: clip(self.reason),
            operator_name: clip(self.operator_name),
            signal_percent: percent(self.signal_percent),
            battery_percent: percent(self.battery_percent),
            ..self
        })
    }
}

/// O saldo que um agente leu; um valor ilegível não apaga o último.
#[must_use]
pub fn reported_balance(amount: &str, currency: &str) -> Option<Money> {
    let e4 = parse_amount_e4(amount).ok()?;
    Some(Money::new(e4, Currency::parse(currency).ok()?))
}

/// Como acabou o envio de uma mensagem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub sent: bool,
    pub error: Option<String>,
    pub provider_ref: Option<String>,
}

impl Outcome {
    /// O que um agente contou: um erro ao lado de um «enviado» não conta.
    #[must_use]
    pub fn reported(ok: bool, error: Option<String>, provider_ref: Option<String>) -> Self {
        Self {
            sent: ok,
            error: clip(error.filter(|_| !ok)),
            provider_ref: clip(provider_ref),
        }
    }

    #[must_use]
    pub fn of(result: Result<String, String>) -> Self {
        match result {
            Ok(reference) => Self::reported(true, None, Some(reference)),
            Err(why) => Self::reported(false, Some(why), None),
        }
    }
}

/// Uma mensagem reivindicada para uma operadora.
#[derive(Debug, Clone)]
pub struct Outgoing {
    pub id: Uuid,
    pub to: String,
    pub body: String,
    pub operator: Option<String>,
}

/// Referência de concatenação: estável por mensagem, para as partes baterem.
#[must_use]
pub fn concat_reference(id: Uuid) -> u8 {
    id.as_bytes()[15]
}

#[async_trait]
pub trait SmsAgentRepository: Send + Sync {
    /// Quem traz este token, se o gateway não foi revogado. Fica visto agora.
    async fn agent(&self, token_hash: &str) -> Result<Option<Agent>, DomainError>;
    /// Actualiza o inventário. Um dispositivo que deixou de aparecer fica
    /// desligado e mantém a selecção; sai ao fim de uma semana.
    async fn report(&self, agent: Agent, seen: &[SeenDevice]) -> Result<(), DomainError>;
    /// `false` se a mensagem não está nas mãos deste agente.
    async fn finish_claimed(
        &self,
        agent: Agent,
        message: Uuid,
        outcome: &Outcome,
    ) -> Result<bool, DomainError>;
}

#[async_trait]
pub trait SmsOperatorQueue: Send + Sync {
    async fn claim(&self) -> Result<Vec<Outgoing>, DomainError>;
    async fn finish(&self, message: Uuid, outcome: &Outcome) -> Result<(), DomainError>;
    /// O que ficou parado FALHA, não volta à fila.
    async fn fail_stale(&self, minutes: i32) -> Result<(), DomainError>;
}

#[async_trait]
pub trait OperatorChannel: Send + Sync {
    fn linked(&self, operator: Operator) -> bool;
    /// A referência da operadora, ou porque não foi.
    async fn send(
        &self,
        operator: Operator,
        to_e164: &str,
        text: &Encoded,
        reference: u8,
    ) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(kind: &str, transport: &str) -> SeenDevice {
        SeenDevice {
            device_key: "phone-1".into(),
            vendor_id: "123456789".into(),
            kind: kind.into(),
            transport: transport.into(),
            capable: true,
            signal_percent: Some(140),
            battery_percent: Some(-3),
            reason: Some(String::new()),
            product: Some("á".repeat(300)),
            ..SeenDevice::default()
        }
    }

    #[test]
    fn a_reported_device_is_checked_and_trimmed() {
        let kept = seen("modem", "at_serial").checked().unwrap();
        assert!(kept.capable);
        assert_eq!(kept.vendor_id, "12345678");
        assert_eq!(kept.signal_percent, Some(100));
        assert_eq!(kept.battery_percent, Some(0));
        assert_eq!(kept.reason, None);
        assert_eq!(kept.product.unwrap().chars().count(), 200);
        assert!(!seen("modem", "none").checked().unwrap().capable);
        assert!(seen("torradeira", "none").checked().is_err());
        assert!(seen("modem", "pombo").checked().is_err());
        let mut nameless = seen("modem", "none");
        nameless.device_key = String::new();
        assert!(nameless.checked().is_err());
    }

    #[test]
    fn an_unreadable_balance_is_no_balance() {
        assert!(reported_balance("2140.00", "AOA").is_some());
        assert!(reported_balance("muito", "AOA").is_none());
        assert!(reported_balance("10", "conchas").is_none());
    }

    #[test]
    fn a_sent_message_carries_no_error() {
        let sent = Outcome::reported(true, Some("x".into()), Some("42".into()));
        assert_eq!(
            (sent.error, sent.provider_ref.as_deref()),
            (None, Some("42"))
        );
        assert!(!Outcome::of(Err("sem rede".into())).sent);
    }
}
