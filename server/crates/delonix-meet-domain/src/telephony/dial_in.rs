//! Acesso por telefone: um par (número, PIN) abre UMA sala de voz activa.
//!
//! Isolamento: a sala de voz é de uma organização, e um PIN nunca abre a de
//! outra (único por número enquanto activa).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Backend de media escolhido pela org. Impls reais nas sub-fases 2/3.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaBackend {
    Freeswitch,
    Provider,
}
impl MediaBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            MediaBackend::Freeswitch => "freeswitch",
            MediaBackend::Provider => "provider",
        }
    }
    pub fn parse(s: &str) -> MediaBackend {
        match s {
            "provider" => MediaBackend::Provider,
            _ => MediaBackend::Freeswitch, // default seguro (residência)
        }
    }
}

/// Estima o custo (na moeda da tarifa) de uma chamada, arredondando ao minuto.
pub fn estimate_cost(duration_secs: i64, tariff_per_min: f64) -> f64 {
    let minutes = ((duration_secs.max(0) + 59) / 60) as f64; // ceil
    (minutes * tariff_per_min * 10_000.0).round() / 10_000.0
}

/// Sorteios de PIN antes de desistir.
pub const PIN_ATTEMPTS: usize = 8;

#[derive(Debug, Clone)]
pub struct DialInRoom {
    pub id: Uuid,
    pub org_id: Uuid,
    pub room_code: String,
    pub pin: String,
    pub did_id: Option<Uuid>,
    pub media_backend: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub created_by: Uuid,
}

impl DialInRoom {
    /// Encerrar corta a chamada de TODOS: é do criador ou de um administrador,
    /// não de qualquer colega (R141).
    pub fn ensure_may_close(&self, user: Uuid, is_admin: bool) -> Result<(), DomainError> {
        if is_admin || self.created_by == user {
            return Ok(());
        }
        Err(DomainError::forbidden("voice.room_close_forbidden"))
    }
}

#[derive(Debug, Clone)]
pub struct NewDialInRoom {
    pub org_id: Uuid,
    pub room_code: String,
    pub pin: String,
    pub number_id: Uuid,
    pub media_backend: &'static str,
    pub created_by: Uuid,
}

#[derive(Debug, Clone)]
pub struct DialInParticipant {
    pub id: Uuid,
    pub channel: String,
    pub caller_number: String,
    pub joined_at: DateTime<Utc>,
    pub left_at: Option<DateTime<Utc>>,
}

/// Um número do inventário. Sem organização, é do pool partilhado.
#[derive(Debug, Clone)]
pub struct DialInNumber {
    pub id: Uuid,
    pub org_id: Option<Uuid>,
    pub e164: String,
    pub market: String,
    pub model: String,
    pub provider: String,
    pub active: bool,
    pub created_at: DateTime<Utc>,
    pub extension_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewNumber {
    pub org_id: Option<Uuid>,
    pub e164: String,
    pub market: String,
    pub model: &'static str,
    pub provider: String,
}

impl NewNumber {
    /// Um `shared` sem `org_scoped` vai para o pool de todas as organizações.
    pub fn plan(
        org: Uuid,
        e164: &str,
        market: &str,
        model: &str,
        provider: &str,
        org_scoped: Option<bool>,
    ) -> Result<Self, DomainError> {
        let e164 = e164.trim();
        if !e164.starts_with('+') || e164.len() < 8 || e164.len() > 20 {
            let message = "número deve estar em formato +E.164";
            return Err(DomainError::invalid("invalid_argument", message));
        }
        let model = match model {
            "dedicated" => "dedicated",
            _ => "shared",
        };
        let scoped = org_scoped.unwrap_or(model == "dedicated");
        Ok(Self {
            org_id: scoped.then_some(org),
            e164: e164.into(),
            market: market.trim().into(),
            model,
            provider: provider.trim().into(),
        })
    }
}

/// Que número serve uma sala nova.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberChoice {
    /// O pedido, se for da organização ou do pool.
    Chosen(Uuid),
    /// Só um da própria organização.
    Dedicated,
    /// Um da organização, ou do pool se ela não tiver nenhum livre.
    Shared,
}

/// O que a organização escolheu para o acesso por telefone.
#[derive(Debug, Clone)]
pub struct DialInSettings {
    pub media_backend: String,
    pub number_model: String,
}

#[derive(Debug, Clone)]
pub struct CallRecord {
    pub id: Uuid,
    pub direction: String,
    pub caller_number: String,
    pub did_e164: String,
    pub duration_secs: i32,
    pub cost_estimate: f64,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewCallRecord {
    pub org_id: Uuid,
    pub voice_room_id: Uuid,
    pub direction: String,
    pub caller_number: String,
    pub did_e164: String,
    pub duration_secs: i32,
    pub cost_estimate: f64,
}

#[derive(Debug, Clone, Default)]
pub struct CallTotals {
    pub calls: i64,
    pub minutes: i64,
    pub cost: f64,
}

/// Os dias de um período; um desconhecido conta como um mês.
#[must_use]
pub fn period_days(period: &str) -> i32 {
    match period {
        "week" => 7,
        "quarter" => 90,
        "year" => 365,
        _ => 30,
    }
}

#[async_trait]
pub trait DialInRooms: Send + Sync {
    /// O dono da sala de conferência com este código.
    async fn conference_owner(&self, code: &str) -> Result<Option<Uuid>, DomainError>;
    async fn settings(&self, org: Uuid) -> Result<DialInSettings, DomainError>;
    /// Nunca um número já dado a um ramal: esse toca directamente, sem PIN, e o
    /// mesmo número passava a querer dizer duas coisas.
    async fn free_number(
        &self,
        org: Uuid,
        choice: NumberChoice,
    ) -> Result<Option<DialInNumber>, DomainError>;
    /// `None` se o PIN já serve outra sala activa deste número.
    async fn open(&self, new: &NewDialInRoom) -> Result<Option<DialInRoom>, DomainError>;
    async fn room(&self, org: Uuid, id: Uuid) -> Result<Option<DialInRoom>, DomainError>;
    async fn participants(&self, id: Uuid) -> Result<Vec<DialInParticipant>, DomainError>;
    /// Encerra a sala e dá todos por saídos. Repetir não muda nada.
    async fn close(&self, id: Uuid) -> Result<(), DomainError>;
}

#[async_trait]
pub trait DialInNumbers: Send + Sync {
    /// `None` se o número já existe no inventário.
    async fn add(&self, new: &NewNumber) -> Result<Option<DialInNumber>, DomainError>;
    /// Os da organização e os do pool.
    async fn visible_to(&self, org: Uuid) -> Result<Vec<DialInNumber>, DomainError>;
}

#[async_trait]
pub trait CallRecords: Send + Sync {
    async fn latest(&self, org: Uuid) -> Result<Vec<CallRecord>, DomainError>;
    async fn totals(&self, org: Uuid, days: i32) -> Result<CallTotals, DomainError>;
    async fn org_of_room(&self, voice_room: Uuid) -> Result<Option<Uuid>, DomainError>;
    async fn add(&self, new: &NewCallRecord) -> Result<Uuid, DomainError>;
}

/// Quem é quem, para o acesso por telefone.
#[async_trait]
pub trait DialInPeople: Send + Sync {
    async fn is_member(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError>;
    async fn is_admin(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError>;
    fn runs_the_platform(&self, user: Uuid) -> bool;
    /// Seis dígitos ao acaso.
    fn new_pin(&self) -> String;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_rounds_up_to_the_minute() {
        assert_eq!(estimate_cost(0, 10.0), 0.0);
        assert_eq!(estimate_cost(1, 10.0), 10.0); // 1s → 1 min
        assert_eq!(estimate_cost(60, 10.0), 10.0);
        assert_eq!(estimate_cost(61, 10.0), 20.0); // 61s → 2 min
        assert_eq!(estimate_cost(600, 2.5), 25.0);
    }

    #[test]
    fn a_shared_number_goes_to_everyone_unless_told_otherwise() {
        let org = Uuid::from_u128(1);
        let plan = |model, scoped| {
            let new = NewNumber::plan(org, " +244222000111 ", " AO ", model, "", scoped);
            let new = new.unwrap();
            (new.model, new.org_id)
        };
        assert_eq!(plan("shared", None), ("shared", None));
        assert_eq!(plan("outro", None), ("shared", None));
        assert_eq!(plan("shared", Some(true)), ("shared", Some(org)));
        assert_eq!(plan("dedicated", None), ("dedicated", Some(org)));
        assert_eq!(plan("dedicated", Some(false)), ("dedicated", None));
        for bad in ["244222000111", "+24422", "+244222000111222333444"] {
            assert!(NewNumber::plan(org, bad, "AO", "shared", "", None).is_err());
        }
    }

    #[test]
    fn an_unknown_period_is_a_month() {
        let days = ["week", "month", "quarter", "year", "século"].map(period_days);
        assert_eq!(days, [7, 30, 90, 365, 30]);
    }
}
