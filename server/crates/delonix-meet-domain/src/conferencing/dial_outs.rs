//! «Ligar a…» a partir da sala: um ramal da organização toca e, se atender,
//! entra na sala (`docs/ligar-a-partir-da-sala.md`).

use super::channels::DialOutStatus;
use crate::telephony::ports::PortError;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Pedidos vivos ao mesmo tempo numa sala.
pub const MAX_LIVE_PER_ROOM: i64 = 5;
/// Tempo máximo a tocar.
pub const ANSWER_TIMEOUT_SECS: u32 = 30;
/// Um pedido que não saiu de `queued`/`dialing`/`ringing` neste tempo falhou:
/// o processo pode ter parado a meio e a linha ficaria viva para sempre,
/// bloqueando um novo pedido para o mesmo ramal.
pub const STALE_SECS: i64 = 90;

#[derive(Debug, Clone)]
pub struct DialOut {
    pub id: Uuid,
    pub room_code: String,
    pub extension_id: Option<Uuid>,
    pub extension: Option<String>,
    pub display_name: Option<String>,
    pub status: String,
    pub failure_code: Option<String>,
    pub created_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub billsec: Option<i32>,
}

/// Onde a página anterior acabou.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DialOutCursor {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

/// O ramal que a sala quer fazer tocar.
#[derive(Debug, Clone)]
pub struct DialTarget {
    pub org_id: Uuid,
    pub sip_username: String,
    pub extension: String,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct NewDialOut {
    pub id: Uuid,
    pub org_id: Uuid,
    pub room_id: Uuid,
    pub room_code: String,
    pub extension_id: Uuid,
    /// O nome, se o ramal não tiver etiqueta.
    pub extension: String,
    pub call_id: Uuid,
    pub requested_by: Uuid,
}

/// Um pedido, por quem o quer desligar.
#[derive(Debug, Clone, Copy)]
pub struct LiveDialOut {
    pub status: DialOutStatus,
    pub call_id: Option<Uuid>,
    pub org_id: Uuid,
}

/// O que muda na linha com um evento da chamada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub to: DialOutStatus,
    pub failure_code: Option<String>,
    pub billsec: Option<i64>,
}

impl Transition {
    #[must_use]
    pub fn to(to: DialOutStatus) -> Self {
        Self {
            to,
            failure_code: None,
            billsec: None,
        }
    }

    #[must_use]
    pub fn failed(code: &str) -> Self {
        Self {
            failure_code: Some(code.into()),
            ..Self::to(DialOutStatus::Failed)
        }
    }

    /// De onde se pode vir: um evento fora de ordem ou repetido não faz nada.
    #[must_use]
    pub fn from(&self) -> Vec<&'static str> {
        [
            DialOutStatus::Queued,
            DialOutStatus::Dialing,
            DialOutStatus::Ringing,
            DialOutStatus::InCall,
        ]
        .into_iter()
        .filter(|s| s.can_go(self.to))
        .map(DialOutStatus::as_str)
        .collect()
    }
}

#[async_trait]
pub trait DialOutRepository: Send + Sync {
    async fn target(&self, extension: Uuid) -> Result<Option<DialTarget>, DomainError>;
    /// Fecha o que ficou a tocar sem fim (`STALE_SECS`), numa sala ou em todas.
    /// É um `UPDATE` idempotente, não uma reivindicação: dois nós ao mesmo
    /// tempo fecham as mesmas linhas com o mesmo resultado.
    async fn finish_stale(&self, room: Option<Uuid>) -> Result<u64, DomainError>;
    async fn live(&self, room: Uuid) -> Result<i64, DomainError>;
    /// `false` se este ramal já está a ser chamado a partir desta sala.
    async fn insert(&self, new: &NewDialOut) -> Result<bool, DomainError>;
    /// `false` se o estado actual não o permite.
    async fn apply(&self, id: Uuid, change: &Transition) -> Result<bool, DomainError>;
    async fn status(&self, id: Uuid) -> Result<Option<DialOutStatus>, DomainError>;
    async fn in_room(&self, room: Uuid, id: Uuid) -> Result<Option<LiveDialOut>, DomainError>;
    async fn one(&self, room: Uuid, id: Uuid) -> Result<Option<DialOut>, DomainError>;
    /// Do mais recente para o mais antigo.
    async fn page(
        &self,
        room: Uuid,
        after: Option<DialOutCursor>,
        limit: i64,
    ) -> Result<Vec<DialOut>, DomainError>;
    /// O nome e a pessoa do ramal que esta sala fez tocar nesta chamada.
    async fn callee(
        &self,
        call_id: Uuid,
        room_code: &str,
    ) -> Result<Option<(String, Option<Uuid>)>, DomainError>;
}

/// O que a sala e a instalação dizem antes de se ligar a alguém.
#[async_trait]
pub trait DialOutGate: Send + Sync {
    async fn is_recording(&self, room: Uuid) -> bool;
    /// Há servidor de media e uma ponte para a sala.
    fn ready(&self) -> Result<(), DomainError>;
    /// Quem pede pode ligar a partir desta organização.
    async fn may_dial(&self, org: Uuid, user: Uuid) -> Result<(), DomainError>;
    /// Conta mais uma chamada da organização; `Err`: os segundos a esperar.
    fn count_call(&self, org: Uuid) -> Result<(), u64>;
    async fn sip_domain(&self, org: Uuid) -> Result<String, DomainError>;
    /// Desliga a perna. `None`: não há servidor de media.
    async fn drop_leg(&self, call_id: Uuid) -> Option<Result<(), PortError>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_call_never_comes_back() {
        assert_eq!(Transition::to(DialOutStatus::Dialing).from(), ["queued"]);
        for to in [DialOutStatus::InCall, DialOutStatus::Failed] {
            let from = Transition::to(to).from();
            assert!(!from.contains(&"cancelled") && !from.contains(&"ended"));
        }
        let lost = Transition::failed("esl_lost");
        assert_eq!(lost.failure_code.as_deref(), Some("esl_lost"));
    }
}
