//! A configuração de uma operadora: o tronco SIP e a ordem dele.

use super::{cost::PricePoint, ports::SipSnapshot, pricing::NewPrice, trunk::MAX_TRUNKS_PER_ORG};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

/// O que se sabe de um tronco sem lhe tocar. A password nunca sai da base: só
/// se diz se existe.
#[derive(Debug, Clone)]
pub struct TrunkConfig {
    pub id: Uuid,
    pub name: String,
    pub short_code: String,
    pub scope: String,
    pub host: String,
    pub port: i32,
    pub transport: String,
    pub srtp: String,
    pub register: bool,
    pub username: String,
    pub password_configured: bool,
    pub prefixes: Vec<String>,
    pub max_channels: i32,
    pub position: i32,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Sem `Debug`: leva a password, ainda que cifrada.
pub struct NewTrunk {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub short_code: String,
    pub scope: String,
    pub host: String,
    pub port: i32,
    pub transport: String,
    pub srtp: String,
    pub register: bool,
    pub username: String,
    /// Vazia quando não há password.
    pub password_sealed: String,
    pub prefixes: Vec<String>,
    pub max_channels: i32,
    pub enabled: bool,
    pub created_by: Uuid,
}

/// O que muda; `None` não mexe. Sem `Debug`, como [`NewTrunk`].
#[derive(Default)]
pub struct TrunkChange {
    pub name: Option<String>,
    pub short_code: Option<String>,
    pub scope: Option<String>,
    pub host: Option<String>,
    pub port: Option<i32>,
    pub transport: Option<String>,
    pub srtp: Option<String>,
    pub register: Option<bool>,
    pub username: Option<String>,
    /// `""` apaga-a.
    pub password_sealed: Option<String>,
    pub prefixes: Option<Vec<String>>,
    pub max_channels: Option<i32>,
    pub enabled: Option<bool>,
}

/// Os campos que decidem a LIGAÇÃO à operadora: mudar o nome ou os prefixos
/// não deita abaixo um registo.
const CONNECTION: [&str; 8] = [
    "host",
    "port",
    "transport",
    "srtp",
    "register",
    "username",
    "enabled",
    "password",
];

impl TrunkChange {
    /// O que fica diferente, com os valores que não são segredo.
    #[must_use]
    pub fn against(&self, now: &TrunkConfig) -> Difference {
        let text = |b: bool| b.to_string();
        let fields = [
            ("name", now.name.clone(), self.name.clone()),
            (
                "short_code",
                now.short_code.clone(),
                self.short_code.clone(),
            ),
            ("scope", now.scope.clone(), self.scope.clone()),
            ("host", now.host.clone(), self.host.clone()),
            (
                "port",
                now.port.to_string(),
                self.port.map(|p| p.to_string()),
            ),
            ("transport", now.transport.clone(), self.transport.clone()),
            ("srtp", now.srtp.clone(), self.srtp.clone()),
            ("register", text(now.register), self.register.map(text)),
            ("username", now.username.clone(), self.username.clone()),
            (
                "prefixes",
                now.prefixes.join(","),
                self.prefixes.as_ref().map(|p| p.join(",")),
            ),
            (
                "max_channels",
                now.max_channels.to_string(),
                self.max_channels.map(|m| m.to_string()),
            ),
            ("enabled", text(now.enabled), self.enabled.map(text)),
        ];
        let mut changed: Vec<(&'static str, String)> = fields
            .into_iter()
            .filter_map(|(field, old, new)| {
                let new = new.filter(|new| *new != old)?;
                Some((field, format!("{field}: {old} → {new}")))
            })
            .collect();
        // Conta sempre que vem: não se compara com a que lá está.
        if self.password_sealed.is_some() {
            changed.push(("password", "password: (alterada)".into()));
        }
        Difference(changed)
    }
}

pub struct Difference(Vec<(&'static str, String)>);

impl Difference {
    #[must_use]
    pub fn in_words(&self) -> String {
        let words: Vec<&str> = self.0.iter().map(|(_, text)| text.as_str()).collect();
        words.join("; ")
    }

    #[must_use]
    pub fn touches_connection(&self) -> bool {
        self.0.iter().any(|(field, _)| CONNECTION.contains(field))
    }
}

/// Os troncos de todas as organizações vão ao servidor de media num só
/// documento com limite de tamanho: sem tecto, uma deixava as outras sem
/// troncos.
pub fn ensure_room_for_another(existing: i64) -> Result<(), DomainError> {
    if existing < MAX_TRUNKS_PER_ORG {
        return Ok(());
    }
    Err(DomainError::precondition(
        "telephony.trunk_limit_reached",
        format!("uma organização tem no máximo {MAX_TRUNKS_PER_ORG} troncos"),
    ))
}

/// Ascendente por `(position, id)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cursor {
    pub position: i32,
    pub id: Uuid,
}

/// Tentativas e atendidas de um tronco.
#[derive(Debug, Clone, Copy, Default)]
pub struct CallCounts {
    pub attempts: i64,
    pub answered: i64,
}

#[async_trait]
pub trait TrunkRepository: Send + Sync {
    async fn page(
        &self,
        org: Uuid,
        after: Option<&Cursor>,
        limit: i64,
    ) -> Result<Vec<TrunkConfig>, DomainError>;
    async fn get(&self, org: Uuid, id: Uuid) -> Result<Option<TrunkConfig>, DomainError>;
    /// No fim da ordem, com o primeiro preço ou sem ele.
    async fn create(&self, new: &NewTrunk, price: Option<&NewPrice>) -> Result<(), DomainError>;
    async fn change(&self, org: Uuid, id: Uuid, change: &TrunkChange) -> Result<(), DomainError>;
    /// `false` se não existe. `telephony.trunk_in_use` se o plano o usa.
    async fn delete(&self, org: Uuid, id: Uuid) -> Result<bool, DomainError>;
    /// Devolve a ordem que havia.
    async fn reorder(&self, org: Uuid, order: &[Uuid]) -> Result<Vec<Uuid>, DomainError>;
    /// Os nacionais de toda a organização, pela ordem.
    async fn national_order(&self, org: Uuid) -> Result<Vec<Uuid>, DomainError>;
    /// Das chamadas de saída nas últimas `hours`.
    async fn outbound_counts(
        &self,
        org: Uuid,
        hours: i32,
    ) -> Result<HashMap<Uuid, CallCounts>, DomainError>;
    async fn prices(&self, org: Uuid) -> Result<HashMap<Uuid, Vec<PricePoint>>, DomainError>;
}

/// O que o servidor de media mediu, ou porque não se sabe.
pub struct Measured {
    pub snapshot: Option<SipSnapshot>,
    pub unknown_because: Option<&'static str>,
}

/// O que rodeia a configuração: a rede, as chaves e o servidor de media.
#[async_trait]
pub trait TrunkSurroundings: Send + Sync {
    /// Recusa um destino interno: o servidor de media liga-lhe em nome do
    /// inquilino.
    async fn check_host(&self, host: &str, port: i32) -> Result<(), DomainError>;
    fn seal_password(&self, trunk: Uuid, plain: &str) -> Result<String, DomainError>;
    async fn measure(&self, trunks: &[Uuid]) -> Measured;
    /// Avisa o servidor de media de que o tronco mudou. Não espera nem falha:
    /// ele volta a ler os troncos sozinho.
    fn refresh(&self, trunk: Uuid);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> TrunkConfig {
        TrunkConfig {
            id: Uuid::nil(),
            name: "Unitel".into(),
            short_code: "UNI".into(),
            scope: "national".into(),
            host: "sip.example".into(),
            port: 5061,
            transport: "tls".into(),
            srtp: "mandatory".into(),
            register: true,
            username: "delonix".into(),
            password_configured: true,
            prefixes: vec!["9".into()],
            max_channels: 10,
            position: 0,
            enabled: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn only_what_changed_counts_and_a_name_does_not_drop_the_line() {
        let change = TrunkChange {
            name: Some("Unitel SA".into()),
            port: Some(5061),
            ..TrunkChange::default()
        };
        let diff = change.against(&config());
        assert_eq!(diff.in_words(), "name: Unitel → Unitel SA");
        assert!(!diff.touches_connection());
    }

    #[test]
    fn a_new_password_restarts_the_line_and_is_never_written_down() {
        let change = TrunkChange {
            password_sealed: Some("v1:segredo".into()),
            ..TrunkChange::default()
        };
        let diff = change.against(&config());
        assert!(diff.touches_connection());
        assert_eq!(diff.in_words(), "password: (alterada)");
    }

    #[test]
    fn there_is_a_ceiling() {
        assert!(ensure_room_for_another(MAX_TRUNKS_PER_ORG - 1).is_ok());
        let full = ensure_room_for_another(MAX_TRUNKS_PER_ORG).unwrap_err();
        assert_eq!(full.code, "telephony.trunk_limit_reached");
    }
}
