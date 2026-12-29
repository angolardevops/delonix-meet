//! Quem entra numa sala: directo, pela sala de espera, e quem admite.

use super::room::Room;
use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// O que liga uma pessoa a uma sala de que não é dona.
#[derive(Debug, Clone, Copy, Default)]
pub struct Standing {
    /// Membro ACTIVO de uma organização de que o dono também é membro activo.
    pub colleague: bool,
    /// Na agenda da reunião desta sala.
    pub invitee: bool,
    /// Co-anfitrião de admissões, gravado pelo anfitrião.
    pub admitter: bool,
}

/// Resultado da verificação de acesso a uma sala.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoomAccess {
    /// Pode aceder à sala (metadados, participação, gravações) — dono, colega
    /// de organização do dono, ou convidado explícito de uma reunião.
    pub authorized: bool,
    /// Entra DIRETO, sem sala de espera — o dono, quem está na agenda da
    /// reunião (meeting_invitees) para este código, ou um co-anfitrião de
    /// admissões persistido. Um colega de org que só recebeu o link (sem estar
    /// na agenda) é `authorized` mas NÃO `direct`: aguarda admissão.
    pub direct: bool,
    /// Pode admitir convidados: o dono ou um co-anfitrião persistido em
    /// `room_admitters`. Vai no token (`adm`) e habilita a sala de espera.
    pub admitter: bool,
}

impl RoomAccess {
    pub const OWNER: Self = Self {
        authorized: true,
        direct: true,
        admitter: true,
    };

    /// Quem foi chamado para a sala entra directo, mas não passa a admitir.
    #[must_use]
    pub fn when_called(self, called: bool) -> Self {
        Self {
            authorized: self.authorized || called,
            direct: self.direct || called,
            ..self
        }
    }
}

impl From<Standing> for RoomAccess {
    fn from(s: Standing) -> Self {
        Self {
            authorized: s.colleague || s.invitee || s.admitter,
            direct: s.invitee || s.admitter,
            admitter: s.admitter,
        }
    }
}

/// O que se assina no token de sala. Decide-se tudo no servidor: o cliente não
/// tem como se declarar «sso» nem inventar um cargo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryPass {
    pub user_id: Uuid,
    pub username: String,
    pub access: RoomAccess,
    /// `guest` | `sso` | `password`.
    pub origin: &'static str,
    pub title: Option<String>,
    /// A sessão de onde se entra: terminá-la fecha também a ligação à sala.
    pub session: Option<Uuid>,
    /// Entra pela página de outro produto.
    pub embed: bool,
}

/// As opções de sessão que uma reunião passa à sala dela (R184).
#[derive(Debug, Clone)]
pub struct RoomOptions {
    pub waiting_room: bool,
    pub format: String,
    pub auto_record: bool,
    pub record_quality: String,
}

#[async_trait]
pub trait RoomAccessRepository: Send + Sync {
    async fn standing(&self, user: Uuid, room: &Room) -> Result<Standing, DomainError>;
    /// Concede ou retira o estatuto de co-anfitrião de admissões. Idempotente.
    async fn set_admitter(
        &self,
        room: Uuid,
        user: Uuid,
        granted_by: Uuid,
        allowed: bool,
    ) -> Result<(), DomainError>;
    /// A participação é o que dá acesso ao histórico da sala.
    async fn record_participant(&self, room: Uuid, user: Uuid) -> Result<(), DomainError>;
    /// Há uma reunião agendada nesta sala.
    async fn is_scheduled(&self, room_code: &str) -> Result<bool, DomainError>;
    async fn set_recording(
        &self,
        room: Uuid,
        auto_record: bool,
        quality: Option<&str>,
    ) -> Result<(), DomainError>;
    async fn apply_options(&self, room_code: &str, o: &RoomOptions) -> Result<(), DomainError>;
}

/// Quem é a pessoa que entra, e a assinatura do token.
#[async_trait]
pub trait EntryDesk: Send + Sync {
    /// Está a ser chamada para esta sala.
    fn was_called(&self, room_code: &str, user: Uuid) -> bool;
    async fn username(&self, user: Uuid) -> Result<String, DomainError>;
    async fn is_sso(&self, user: Uuid) -> bool;
    /// O cargo na organização que partilha com o dono.
    async fn title(&self, owner: Uuid, user: Uuid) -> Option<String>;
    fn sign(&self, room: &Room, pass: &EntryPass) -> Result<String, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colleague_with_the_link_still_waits() {
        let colleague = RoomAccess::from(Standing {
            colleague: true,
            ..Standing::default()
        });
        assert!(colleague.authorized && !colleague.direct && !colleague.admitter);
        let invitee = RoomAccess::from(Standing {
            invitee: true,
            ..Standing::default()
        });
        assert!(invitee.direct && !invitee.admitter);
        let co_host = RoomAccess::from(Standing {
            admitter: true,
            ..Standing::default()
        });
        assert_eq!(co_host, RoomAccess::OWNER);
    }

    #[test]
    fn being_called_opens_the_door_but_not_the_waiting_room() {
        let stranger = RoomAccess::from(Standing::default());
        assert!(!stranger.authorized && !stranger.direct);
        assert_eq!(stranger.when_called(false), stranger);
        let called = stranger.when_called(true);
        assert!(called.authorized && called.direct && !called.admitter);
    }
}
