//! A entrada de uma pessoa COM conta numa sala.

use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::{
    room::Room,
    room_access::{EntryDesk, EntryPass, RoomAccess, RoomAccessRepository},
};
use uuid::Uuid;

pub struct RoomEntryService<R, D> {
    pub repository: R,
    pub desk: D,
}

/// Autorização de acesso a uma sala com distinção entre entrada direta (agenda/
/// co-anfitrião) e entrada por link (aguarda aprovação).
pub async fn room_access(
    repository: &impl RoomAccessRepository,
    user: Uuid,
    room: &Room,
) -> Result<RoomAccess, DomainError> {
    if room.owner_id == user {
        return Ok(RoomAccess::OWNER);
    }
    Ok(repository.standing(user, room).await?.into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entered {
    pub token: String,
    /// Há uma reunião agendada; senão é uma chamada instantânea, e o único
    /// artefacto que fica é a gravação.
    pub scheduled: bool,
}

impl<R: RoomAccessRepository, D: EntryDesk> RoomEntryService<R, D> {
    /// Um só sítio decide quem entra directo, quem espera e quem admite — pela
    /// sessão do Meet ou por um bilhete de outro produto (`embed`).
    ///
    /// Quem tem o código pode entrar, MAS só entra DIRETO quem é dono, está na
    /// agenda ou foi chamado. Um colega que apenas recebeu o link — ou um
    /// externo — vai para a SALA DE ESPERA.
    pub async fn enter(
        &self,
        user: Uuid,
        session: Option<Uuid>,
        embed: bool,
        room: &Room,
    ) -> Result<Entered, DomainError> {
        let access = room_access(&self.repository, user, room).await?;
        let access = access.when_called(self.desk.was_called(&room.code, user));
        let username = self.desk.username(user).await?;
        // Um convidado externo não ganha acesso ao histórico só por ter o link.
        if access.authorized {
            self.repository.record_participant(room.id, user).await?;
        }
        let origin = match access.authorized {
            false => "guest",
            true if self.desk.is_sso(user).await => "sso",
            true => "password",
        };
        let title = match access.authorized {
            true => self.desk.title(room.owner_id, user).await,
            false => None,
        };
        let pass = EntryPass {
            user_id: user,
            username,
            access,
            origin,
            title,
            session,
            embed,
        };
        let token = self.desk.sign(room, &pass)?;
        let scheduled = self.repository.is_scheduled(&room.code).await?;
        Ok(Entered { token, scheduled })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;
    use delonix_meet_domain::conferencing::room_access::{RoomOptions, Standing};
    use std::sync::Mutex;

    const OWNER: Uuid = Uuid::from_u128(1);
    const COLLEAGUE: Uuid = Uuid::from_u128(2);
    const INVITEE: Uuid = Uuid::from_u128(3);
    const OUTSIDER: Uuid = Uuid::from_u128(4);
    const CALLED: Uuid = Uuid::from_u128(5);

    #[derive(Default)]
    struct House {
        participants: Mutex<Vec<Uuid>>,
        signed: Mutex<Vec<EntryPass>>,
    }

    #[async_trait::async_trait]
    impl RoomAccessRepository for &House {
        async fn standing(&self, user: Uuid, _: &Room) -> Result<Standing, DomainError> {
            assert_ne!(user, OWNER, "o dono não precisa de consulta");
            Ok(Standing {
                colleague: user == COLLEAGUE || user == INVITEE,
                invitee: user == INVITEE,
                admitter: false,
            })
        }
        async fn set_admitter(
            &self,
            _: Uuid,
            _: Uuid,
            _: Uuid,
            _: bool,
        ) -> Result<(), DomainError> {
            Ok(())
        }
        async fn record_participant(&self, _: Uuid, user: Uuid) -> Result<(), DomainError> {
            self.participants.lock().unwrap().push(user);
            Ok(())
        }
        async fn is_scheduled(&self, _: &str) -> Result<bool, DomainError> {
            Ok(true)
        }
        async fn set_recording(
            &self,
            _: Uuid,
            _: bool,
            _: Option<&str>,
        ) -> Result<(), DomainError> {
            Ok(())
        }
        async fn apply_options(&self, _: &str, _: &RoomOptions) -> Result<(), DomainError> {
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl EntryDesk for &House {
        fn was_called(&self, _: &str, user: Uuid) -> bool {
            user == CALLED
        }
        async fn username(&self, _: Uuid) -> Result<String, DomainError> {
            Ok("ana".into())
        }
        async fn is_sso(&self, user: Uuid) -> bool {
            user == INVITEE || user == OUTSIDER
        }
        async fn title(&self, _: Uuid, _: Uuid) -> Option<String> {
            Some("Directora".into())
        }
        fn sign(&self, _: &Room, pass: &EntryPass) -> Result<String, DomainError> {
            self.signed.lock().unwrap().push(pass.clone());
            Ok("token".into())
        }
    }

    fn room() -> Room {
        Room {
            id: Uuid::from_u128(9),
            code: "alfa-1".into(),
            name: "Alfa".into(),
            owner_id: OWNER,
            topology: "sfu".into(),
            waiting_room: false,
            e2ee: false,
            format: "normal".into(),
            allow_guests: true,
            created_at: DateTime::UNIX_EPOCH,
        }
    }

    async fn enter(user: Uuid) -> (EntryPass, bool) {
        let house = House::default();
        let service = RoomEntryService {
            repository: &house,
            desk: &house,
        };
        let entered = service.enter(user, None, false, &room()).await.unwrap();
        assert!(entered.scheduled);
        let stays = !house.participants.lock().unwrap().is_empty();
        let pass = house.signed.lock().unwrap().remove(0);
        (pass, stays)
    }

    #[tokio::test]
    async fn the_token_says_who_waits_and_who_admits() {
        for (user, direct, admits, origin) in [
            (OWNER, true, true, "password"),
            (INVITEE, true, false, "sso"),
            (CALLED, true, false, "password"),
            (COLLEAGUE, false, false, "password"),
            (OUTSIDER, false, false, "guest"),
        ] {
            let (pass, _) = enter(user).await;
            let seen = (pass.access.direct, pass.access.admitter, pass.origin);
            assert_eq!(seen, (direct, admits, origin), "{user}");
        }
    }

    #[tokio::test]
    async fn an_outsider_leaves_no_trace_and_shows_no_title() {
        let (pass, stays) = enter(OUTSIDER).await;
        assert!(!stays && pass.title.is_none());
        let (pass, stays) = enter(COLLEAGUE).await;
        assert!(stays && pass.title.is_some());
    }
}
