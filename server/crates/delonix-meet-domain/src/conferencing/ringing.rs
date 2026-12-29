//! Fazer tocar: chamadas directas, convites para uma sala em curso e reuniões
//! que começam.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use std::collections::HashSet;
use uuid::Uuid;

pub const MAX_INVITED_AT_ONCE: usize = 50;

#[must_use]
pub fn is_call_kind(kind: &str) -> bool {
    matches!(kind, "video" | "voice")
}

/// Uma chamada a tocar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingCall {
    pub room_code: String,
    pub kind: String,
    pub caller: Uuid,
    pub caller_name: String,
    pub title: String,
}

/// Uma reunião com sala, prestes a começar.
#[derive(Debug, Clone)]
pub struct StartingMeeting {
    pub id: Uuid,
    pub title: String,
    pub kind: String,
    pub room_code: String,
    pub owner_id: Uuid,
    pub owner_name: String,
}

#[derive(Debug, Clone)]
pub struct MissedCallEntry {
    pub id: Uuid,
    pub room_code: String,
    pub caller_id: Uuid,
    pub caller_name: String,
    pub kind: String,
    pub created_at: DateTime<Utc>,
}

/// Quem ficou a tocar e quem só fica a saber depois.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rung {
    pub ringing: Vec<Uuid>,
    pub offline: Vec<Uuid>,
}

#[async_trait]
pub trait RingRepository: Send + Sync {
    async fn room_id(&self, code: &str) -> Result<Option<Uuid>, DomainError>;
    /// Os convidados que não recusaram.
    async fn invitees(&self, meeting: Uuid) -> Result<Vec<Uuid>, DomainError>;
    /// As reuniões com sala que começam no próximo minuto.
    async fn starting(&self) -> Result<Vec<StartingMeeting>, DomainError>;
    async fn username(&self, user: Uuid) -> Result<Option<String>, DomainError>;
    async fn record_missed(&self, user: Uuid, call: &RingCall) -> Result<(), DomainError>;
    /// As que ainda não viu, da mais recente para a mais antiga.
    async fn missed(&self, user: Uuid) -> Result<Vec<MissedCallEntry>, DomainError>;
    async fn acknowledge(&self, user: Uuid) -> Result<u64, DomainError>;
}

/// O que só o servidor em execução sabe: quem está ligado e onde.
#[async_trait]
pub trait RingGate: Send + Sync {
    fn in_room(&self, room: Uuid) -> HashSet<Uuid>;
    /// Os colegas activos de alguma organização em comum.
    async fn colleagues(&self, user: Uuid) -> HashSet<Uuid>;
    /// Regista quem foi chamado: é o que faz quem atende entrar directo, em vez
    /// de cair na sala de espera.
    fn register(&self, room_code: &str, caller: Uuid, targets: HashSet<Uuid>);
    /// Toca pela ligação aberta. `false`: não tem nenhuma.
    async fn ring_connected(&self, user: Uuid, call: &RingCall) -> bool;
    /// Avisa os browsers fechados; devolve quem algum serviço aceitou avisar.
    async fn push(&self, users: &[Uuid], room_code: &str) -> HashSet<Uuid>;
    async fn notify_missed(&self, user: Uuid, call: &RingCall);
    async fn notify_starting(&self, meeting: &StartingMeeting, targets: &HashSet<Uuid>);
}
