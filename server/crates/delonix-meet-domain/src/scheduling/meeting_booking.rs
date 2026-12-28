//! Marcar uma reunião.

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::session_options::Options;

pub const DESCRIPTION_MAX_CHARS: usize = 4000;

/// A regra de repetição, tal como foi pedida.
#[derive(Debug, Clone)]
pub struct Recurrence {
    pub freq: Option<String>,
    pub interval: i16,
    pub until: Option<NaiveDate>,
    pub count: Option<i16>,
    pub byday: Option<String>,
}

impl Recurrence {
    /// Uma reunião que não se repete.
    #[must_use]
    pub fn none() -> Self {
        Self {
            freq: None,
            interval: 1,
            until: None,
            count: None,
            byday: None,
        }
    }
}

/// Uma reunião pronta a gravar: já validada, com organização e com sala.
#[derive(Debug, Clone)]
pub struct NewMeeting {
    pub host: Uuid,
    /// A organização em cujo contexto nasce (migração 0104). `None` só para
    /// quem não tem nenhuma.
    pub org_id: Option<Uuid>,
    pub title: String,
    pub description: String,
    /// `video` | `voice`.
    pub kind: String,
    pub starts_at: DateTime<Utc>,
    pub duration_min: i32,
    pub room_ref: Option<Uuid>,
    pub room_code: String,
    pub recurrence: Recurrence,
    pub options: Options,
    pub sms_reminder_min: Option<i32>,
    pub invitees: Vec<Uuid>,
    pub external_emails: Vec<String>,
}

fn invalid(message: &'static str) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

/// O título sem espaços à volta.
pub fn title(raw: &str) -> Result<&str, DomainError> {
    let title = raw.trim();
    if title.is_empty() || title.len() > 140 {
        return Err(invalid("title must be 1-140 chars"));
    }
    Ok(title)
}

pub fn ensure_kind(kind: &str) -> Result<(), DomainError> {
    match kind {
        "video" | "voice" => Ok(()),
        _ => Err(invalid("kind must be 'video' or 'voice'")),
    }
}

pub fn ensure_duration(minutes: i32) -> Result<(), DomainError> {
    match minutes {
        5..=1440 => Ok(()),
        _ => Err(invalid("duration must be 5-1440 min")),
    }
}

/// As ocorrências de uma série nascem sem lembrete; aceitar o campo aí era
/// prometer um SMS por ocorrência e mandar só o primeiro.
pub fn ensure_sms_reminder(minutes: Option<i32>, recurring: bool) -> Result<(), DomainError> {
    match minutes {
        None => Ok(()),
        Some(5..=1440) if recurring => Err(DomainError::precondition(
            "failed_precondition",
            "sms.reminder_recurring_unsupported: lembrete por SMS ainda não existe em reuniões recorrentes",
        )),
        Some(5..=1440) => Ok(()),
        Some(_) => Err(invalid("sms_reminder_min tem de estar entre 5 e 1440")),
    }
}

/// As reuniões que uma organização pode ter e as que tem.
#[derive(Debug, Clone, Copy)]
pub struct Quota {
    /// `None` = ilimitado.
    pub limit: Option<i32>,
    pub used: i64,
}

impl Quota {
    pub fn ensure_one_more(self) -> Result<(), DomainError> {
        match self.limit {
            Some(max) if self.used >= i64::from(max) => Err(DomainError::conflict(
                "conflict",
                format!("limite de reuniões da organização atingido ({max})"),
            )),
            _ => Ok(()),
        }
    }
}

/// O que o anfitrião pode, segundo as organizações dele.
#[async_trait]
pub trait HostRights: Send + Sync {
    /// O poder de criar sessões (ADR-0008 §1).
    async fn ensure_may_create(&self, host: Uuid) -> Result<(), DomainError>;
    /// A organização em nome da qual manda SMS. Falha se não puder.
    async fn sms_org(&self, host: Uuid) -> Result<Uuid, DomainError>;
    /// A primeira organização activa.
    async fn home_org(&self, host: Uuid) -> Result<Option<Uuid>, DomainError>;
    async fn quota(&self, org_id: Uuid) -> Result<Quota, DomainError>;
}

#[async_trait]
pub trait MeetingDesk: Send + Sync {
    /// O que fica por avisar depois de gravar.
    type Pending: Send;
    /// A reunião gravada, como a lê quem a pediu.
    type Meeting: Send + Sync;
    type SmsDelivery: Send;

    /// Grava a reunião, os convidados e o registo do `meeting.created` numa só
    /// transacção: nem uma reunião sem as pessoas, nem um aviso perdido.
    async fn book(&self, new: &NewMeeting) -> Result<(Self::Meeting, Self::Pending), DomainError>;
    /// Gera as ocorrências, se se repete. Uma falha não derruba o pedido: a
    /// passagem diária volta a tentar.
    async fn fill_series(&self, meeting: &Self::Meeting);
    /// Avisa os sistemas integrados, os colegas e os endereços externos. Uma
    /// falha não derruba o pedido.
    async fn announce(&self, meeting: &Self::Meeting, new: &NewMeeting, pending: Self::Pending);
    async fn invite_by_sms(
        &self,
        org_id: Uuid,
        meeting: &Self::Meeting,
        invitees: &[Uuid],
    ) -> Result<Self::SmsDelivery, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reminder_has_limits_and_does_not_go_with_a_series() {
        assert!(ensure_sms_reminder(None, true).is_ok());
        assert!(ensure_sms_reminder(Some(5), false).is_ok());
        let code = |m, r| ensure_sms_reminder(Some(m), r).unwrap_err().code;
        assert_eq!(code(4, true), "invalid_argument");
        assert_eq!(code(1441, false), "invalid_argument");
        assert_eq!(code(60, true), "failed_precondition");
    }

    #[test]
    fn the_quota_closes_at_the_limit_and_none_is_unlimited() {
        let quota = |limit, used| Quota { limit, used }.ensure_one_more();
        assert!(quota(Some(2), 1).is_ok());
        assert_eq!(quota(Some(2), 2).unwrap_err().code, "conflict");
        assert!(quota(None, 9999).is_ok());
    }

    #[test]
    fn title_kind_and_duration_have_limits() {
        assert_eq!(title("  Direcção ").unwrap(), "Direcção");
        assert!(title("   ").is_err() && title(&"a".repeat(141)).is_err());
        assert!(ensure_kind("voice").is_ok() && ensure_kind("fax").is_err());
        assert!(ensure_duration(5).is_ok() && ensure_duration(1440).is_ok());
        assert!(ensure_duration(4).is_err() && ensure_duration(1441).is_err());
    }
}
