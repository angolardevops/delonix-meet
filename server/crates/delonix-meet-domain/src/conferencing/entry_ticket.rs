//! O bilhete com que outro produto deixa uma pessoa entrar numa sala
//! (ADR-0033).

use super::room::Room;
use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Quanto vive um bilhete: o tempo de a página que o pediu o entregar.
pub const TICKET_TTL_SECS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryTicket {
    pub org_id: Uuid,
    pub user_id: Uuid,
    pub room_id: Uuid,
}

/// A reunião marcada nesta sala, vista por uma organização.
#[derive(Debug, Clone, Copy)]
pub struct RoomBooking {
    pub has_meeting: bool,
    /// A reunião é desta organização.
    pub ours: bool,
}

#[async_trait]
pub trait EntryTickets: Send + Sync {
    /// Grava o bilhete; os vencidos saem aqui.
    async fn issue(
        &self,
        token_hash: &str,
        ticket: EntryTicket,
        origin: &str,
        ttl_secs: i64,
    ) -> Result<(), DomainError>;
    /// Gasta-o. Uma só instrução: dois pedidos com o mesmo bilhete dão uma
    /// entrada. `None`: inexistente, já usado, vencido ou de outra origem.
    async fn redeem(
        &self,
        token_hash: &str,
        origin: &str,
    ) -> Result<Option<EntryTicket>, DomainError>;
    async fn booking(&self, room_code: &str, org: Uuid) -> Result<RoomBooking, DomainError>;
    async fn room(&self, id: Uuid) -> Result<Option<Room>, DomainError>;
    /// Convidada só pelo endereço: tem por nome a parte antes do `@`.
    async fn has_placeholder_name(&self, user: Uuid) -> Result<bool, DomainError>;
    /// Só sobre o nome provisório.
    async fn replace_placeholder(&self, user: Uuid, username: &str) -> Result<(), DomainError>;
}

#[async_trait]
pub trait EntryPeople: Send + Sync {
    /// Membro ACTIVO.
    async fn is_member(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError>;
    /// A pessoa da organização com este email, criada se ainda não existir.
    async fn person(&self, org: Uuid, email: &str, name: Option<&str>)
        -> Result<Uuid, DomainError>;
    async fn free_username(&self, name: &str) -> String;
}
