//! A conta SIP de uma organização e o estado do registo dela (ADR-0009 §5).

use super::ports::{PortError, SipSnapshot};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Codecs que a plataforma sabe negociar. Lista fechada: um nome livre
/// acabava num `codec-prefs` que o FreeSWITCH ignora sem dizer nada.
pub const KNOWN_CODECS: [&str; 8] = [
    "OPUS", "G722", "PCMA", "PCMU", "G729", "GSM", "iLBC", "SPEEX",
];

/// Pela ordem de preferência, sem repetidos e com o nome certo.
pub fn known_codecs(wanted: &[String]) -> Result<Vec<String>, DomainError> {
    let mut codecs: Vec<String> = Vec::new();
    for name in wanted {
        let known = KNOWN_CODECS
            .iter()
            .find(|k| k.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| {
                let valid = KNOWN_CODECS.join(", ");
                let message = format!("codec «{name}» desconhecido — válidos: {valid}");
                DomainError::invalid("telephony.invalid_codec", message)
                    .with_field("codecs", KNOWN_CODECS.join(" | "))
            })?;
        if !codecs.iter().any(|c| c == known) {
            codecs.push((*known).to_string());
        }
    }
    Ok(codecs)
}

/// Sem `Debug`: leva a password, ainda que cifrada.
#[derive(Clone)]
pub struct SipAccount {
    pub org_id: Uuid,
    pub domain: String,
    pub sbc_host: String,
    pub transport: String,
    pub srtp: String,
    pub codecs: Vec<String>,
    pub username: String,
    /// Vazia quando não há password.
    pub password_sealed: String,
    pub updated_at: DateTime<Utc>,
}

/// Sem `Debug`, como [`SipAccount`].
pub struct AccountUpdate {
    pub org_id: Uuid,
    pub domain: String,
    pub sbc_host: String,
    pub transport: String,
    pub srtp: String,
    pub codecs: Vec<String>,
    pub username: String,
    /// `None` mantém; `""` apaga.
    pub password_sealed: Option<String>,
    pub updated_by: Uuid,
}

/// Médias das chamadas com medida nas últimas 24 horas.
#[derive(Debug, Clone, Default)]
pub struct CallQuality {
    pub jitter_ms: Option<f64>,
    pub loss_pct: Option<f64>,
    pub mos: Option<f64>,
    pub calls: i64,
}

#[async_trait]
pub trait SipAccountRepository: Send + Sync {
    async fn get(&self, org: Uuid) -> Result<Option<SipAccount>, DomainError>;
    /// `telephony.sip_domain_taken` se o domínio é de outra organização: é ele
    /// que decide de quem é uma chamada que entra.
    async fn save(&self, update: &AccountUpdate) -> Result<(), DomainError>;
    /// Sem olhar a maiúsculas.
    async fn by_domain(&self, domain: &str) -> Result<Option<SipAccount>, DomainError>;
    async fn quality(&self, org: Uuid) -> Result<CallQuality, DomainError>;
}

/// As chaves que guardam a password da conta.
pub trait SipSecrets: Send + Sync {
    fn seal(&self, org: Uuid, plain: &str) -> Result<String, DomainError>;
    fn open(&self, org: Uuid, sealed: &str) -> Result<String, DomainError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reauthentication {
    Confirmed,
    Denied,
    /// A conta não tem password local nem segundo factor.
    Impossible,
}

/// Quem pede prova outra vez que é quem é.
#[async_trait]
pub trait Reauthenticator: Send + Sync {
    /// Falhou vezes demais há pouco. Pergunta-se ANTES de verificar: um travão
    /// que deixa passar a resposta certa não trava a força bruta.
    fn is_blocked(&self, user: Uuid) -> bool;
    fn note_failure(&self, user: Uuid);
    async fn verify(
        &self,
        user: Uuid,
        password: Option<&str>,
        mfa_code: Option<&str>,
    ) -> Result<Reauthentication, DomainError>;
}

/// O plano de sinalização desta instalação.
#[async_trait]
pub trait SipPlane: Send + Sync {
    fn is_configured(&self) -> bool;
    fn has_sbc(&self) -> bool;
    /// Do servidor de media e do SBC, sem gateways. `None` se não respondem.
    async fn snapshot(&self) -> Option<SipSnapshot>;
    async fn restart(&self, gateways: &[String]) -> Result<(), PortError>;
}

/// O que se sabe para dizer como está o registo.
#[derive(Debug, Clone, Copy, Default)]
pub struct Observed {
    pub plane_configured: bool,
    pub account_configured: bool,
    pub media_answers: bool,
    pub sbc_configured: bool,
    pub sbc_answers: bool,
    pub trunks_down: bool,
    pub trunks_degraded: bool,
}

impl Observed {
    /// O estado e as razões, legíveis por máquina.
    #[must_use]
    pub fn verdict(self) -> (&'static str, Vec<&'static str>) {
        if !self.plane_configured {
            return ("not_configured", vec!["sip_not_configured"]);
        }
        let sbc_silent = self.sbc_configured && !self.sbc_answers;
        let reasons = [
            (!self.account_configured, "settings_missing"),
            (!self.media_answers, "media_server_unreachable"),
            (!self.sbc_configured, "sbc_not_configured"),
            (sbc_silent, "sbc_unreachable"),
            (self.trunks_down, "trunk_down"),
            (self.trunks_degraded, "trunk_degraded"),
        ];
        let state = if !self.media_answers {
            "down"
        } else if sbc_silent || self.trunks_down || self.trunks_degraded {
            "degraded"
        } else {
            "healthy"
        };
        let reasons = reasons.into_iter().filter(|(applies, _)| *applies);
        (state, reasons.map(|(_, why)| why).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codecs_come_from_the_list_once_each_and_in_order() {
        let wanted = ["pcma".into(), " Opus".into(), "PCMA".into()];
        assert_eq!(known_codecs(&wanted).unwrap(), ["PCMA", "OPUS"]);
        let unknown = known_codecs(&["EVS".into()]).unwrap_err();
        assert_eq!(unknown.code, "telephony.invalid_codec");
    }

    #[test]
    fn the_verdict_follows_what_was_measured() {
        let healthy = Observed {
            plane_configured: true,
            account_configured: true,
            media_answers: true,
            sbc_configured: true,
            sbc_answers: true,
            ..Observed::default()
        };
        assert_eq!(healthy.verdict(), ("healthy", vec![]));
        // Não ter SBC diz-se, mas não é uma avaria.
        let no_sbc = Observed {
            sbc_configured: false,
            sbc_answers: false,
            ..healthy
        };
        assert_eq!(no_sbc.verdict(), ("healthy", vec!["sbc_not_configured"]));
        let one_down = Observed {
            trunks_down: true,
            ..healthy
        };
        assert_eq!(one_down.verdict().0, "degraded");
        let silent = Observed {
            media_answers: false,
            ..healthy
        };
        assert_eq!(silent.verdict().0, "down");
        assert_eq!(Observed::default().verdict().0, "not_configured");
    }
}
