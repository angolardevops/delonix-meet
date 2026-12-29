//! As chamadas que uma organização faz para fora, pelo seu plano de marcação.

use super::{
    dial_plan::{Resolution, ResolutionOutcome},
    money::Money,
    ports::CallEvent,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Tempo máximo a tocar.
pub const ANSWER_TIMEOUT_SECS: u32 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallPurpose {
    QuickTest,
    RoomInvite { room_code: String },
}

impl CallPurpose {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::QuickTest => "quick_test",
            Self::RoomInvite { .. } => "room_invite",
        }
    }

    #[must_use]
    pub fn audit_operation(&self) -> &'static str {
        match self {
            Self::QuickTest => "telephony.test_call.placed",
            Self::RoomInvite { .. } => "telephony.call.placed",
        }
    }

    #[must_use]
    pub fn room_code(&self) -> Option<&str> {
        match self {
            Self::QuickTest => None,
            Self::RoomInvite { room_code } => Some(room_code),
        }
    }
}

/// O plano deixa esta chamada sair? O 112 nunca se liga por aqui: nem num
/// teste, nem para o convidar para uma reunião.
pub fn ensure_may_leave(plan: &Resolution, purpose: &CallPurpose) -> Result<(), DomainError> {
    let refuse = |code, message| Err(DomainError::precondition(code, message));
    if plan.emergency {
        return match purpose {
            CallPurpose::QuickTest => refuse(
                "telephony.test_call_emergency_refused",
                "um teste nunca liga para um número de emergência",
            ),
            CallPurpose::RoomInvite { .. } => refuse(
                "telephony.emergency_not_invitable",
                "um número de emergência não se convida para uma reunião",
            ),
        };
    }
    match plan.outcome {
        ResolutionOutcome::Route => Ok(()),
        ResolutionOutcome::Blocked => refuse(
            "telephony.number_blocked",
            "o plano de marcação bloqueia este número",
        ),
        ResolutionOutcome::NoMatch => refuse(
            "telephony.no_matching_rule",
            "nenhuma regra do plano de marcação casa este número",
        ),
        ResolutionOutcome::Internal => refuse(
            "telephony.destination_not_external",
            "este número é interno (sala por PIN ou ramal) — não sai por uma operadora",
        ),
        ResolutionOutcome::NoAvailableTrunk => refuse(
            "telephony.no_available_trunk",
            "nenhuma das operadoras desta regra está activa",
        ),
    }
}

/// Uma chamada gravada. O número vem inteiro: mascara-se ao mostrar.
#[derive(Debug, Clone)]
pub struct OutboundCallEntry {
    pub id: Uuid,
    pub purpose: String,
    pub room_code: Option<String>,
    pub to_number: String,
    pub status: String,
    pub trunk_ids: Vec<Uuid>,
    pub rule_position: Option<i32>,
    pub record: bool,
    pub emergency: bool,
    pub answer_latency_ms: Option<i64>,
    pub hangup_cause: Option<String>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
    pub billsec: Option<i32>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// Onde a página anterior acabou.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CallCursor {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

#[derive(Debug, Clone)]
pub struct NewOutboundCall {
    pub id: Uuid,
    pub org_id: Uuid,
    pub created_by: Uuid,
    pub purpose: CallPurpose,
    pub to_number: String,
    pub trunk_ids: Vec<Uuid>,
    pub rule_position: Option<i32>,
    pub record: bool,
}

/// O que um evento muda na chamada. Só avança (nunca volta atrás).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallStep {
    Ringing,
    Answered {
        latency_ms: i64,
    },
    Ended {
        status: &'static str,
        cause: String,
        billsec: Option<i32>,
    },
    /// Não chegou à operadora.
    Failed {
        error: String,
    },
}

impl CallStep {
    /// `None`: o evento não muda a linha.
    #[must_use]
    pub fn of(event: &CallEvent) -> Option<Self> {
        match event {
            CallEvent::Dialing { .. } | CallEvent::AttemptFailed { .. } => None,
            CallEvent::Ringing { .. } => Some(Self::Ringing),
            CallEvent::Answered { latency_ms, .. } => Some(Self::Answered {
                latency_ms: *latency_ms as i64,
            }),
            CallEvent::Ended {
                answered,
                cause,
                billsec,
            } => Some(Self::Ended {
                status: match (*answered, cause.as_str()) {
                    (true, _) => "answered",
                    (_, "USER_BUSY" | "CALL_REJECTED") => "busy",
                    (
                        _,
                        "NO_ANSWER" | "NO_USER_RESPONSE" | "ALLOTTED_TIMEOUT" | "ORIGINATOR_CANCEL",
                    ) => "no_answer",
                    _ => "failed",
                },
                cause: cause.clone(),
                billsec: billsec.map(|b| b as i32),
            }),
        }
    }
}

#[async_trait]
pub trait OutboundCallRepository: Send + Sync {
    async fn insert(&self, new: &NewOutboundCall) -> Result<OutboundCallEntry, DomainError>;
    async fn apply(&self, id: Uuid, step: &CallStep) -> Result<(), DomainError>;
    /// Fecha as chamadas por acabar há mais de 5 minutos (o processo que as
    /// seguia morreu), numa organização ou em todas.
    async fn finish_stale(&self, org: Option<Uuid>) -> Result<u64, DomainError>;
    /// Os testes, do mais recente para o mais antigo.
    async fn tests(
        &self,
        org: Uuid,
        after: Option<CallCursor>,
        limit: i64,
    ) -> Result<Vec<OutboundCallEntry>, DomainError>;
    async fn test(&self, org: Uuid, id: Uuid) -> Result<Option<OutboundCallEntry>, DomainError>;
    /// O que as chamadas de uma sala custaram desde `since`, por moeda.
    async fn room_costs(
        &self,
        org: Uuid,
        room_code: &str,
        since: DateTime<Utc>,
    ) -> Result<Vec<Money>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(outcome: ResolutionOutcome, emergency: bool) -> Resolution {
        Resolution {
            outcome,
            rule_position: None,
            action: None,
            legs: vec![],
            record: false,
            emergency,
            overridden_rule_position: None,
        }
    }

    #[test]
    fn only_a_routed_number_leaves_and_never_an_emergency() {
        let test = CallPurpose::QuickTest;
        let room_code = "alfa-1".to_string();
        let invite = CallPurpose::RoomInvite { room_code };
        assert!(ensure_may_leave(&plan(ResolutionOutcome::Route, false), &test).is_ok());
        let code = |outcome, emergency, purpose: &CallPurpose| {
            let refused = ensure_may_leave(&plan(outcome, emergency), purpose);
            refused.unwrap_err().code
        };
        let route = ResolutionOutcome::Route;
        assert!(code(route, true, &test).ends_with("test_call_emergency_refused"));
        assert!(code(ResolutionOutcome::Route, true, &invite).ends_with("emergency_not_invitable"));
        for (outcome, expected) in [
            (ResolutionOutcome::Blocked, "telephony.number_blocked"),
            (ResolutionOutcome::NoMatch, "telephony.no_matching_rule"),
            (
                ResolutionOutcome::Internal,
                "telephony.destination_not_external",
            ),
            (
                ResolutionOutcome::NoAvailableTrunk,
                "telephony.no_available_trunk",
            ),
        ] {
            assert_eq!(code(outcome, false, &test), expected);
        }
    }

    #[test]
    fn the_end_of_a_call_tells_busy_from_nobody_home() {
        let end = |answered, cause: &str| {
            let step = CallStep::of(&CallEvent::Ended {
                answered,
                cause: cause.into(),
                billsec: None,
            });
            match step {
                Some(CallStep::Ended { status, .. }) => status,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(end(true, "USER_BUSY"), "answered");
        assert_eq!(end(false, "CALL_REJECTED"), "busy");
        assert_eq!(end(false, "ALLOTTED_TIMEOUT"), "no_answer");
        assert_eq!(end(false, "NO_ROUTE_DESTINATION"), "failed");
        assert_eq!(CallStep::of(&CallEvent::Dialing { trunk_id: None }), None);
    }
}
