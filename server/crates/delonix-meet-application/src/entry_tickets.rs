//! Casos de uso dos bilhetes de entrada.

use crate::rooms::to_dto;
use delonix_meet_core::{crypto, DomainError, ErrorKind};
use delonix_meet_domain::{
    conferencing::{
        entry_ticket::{EntryPeople, EntryTicket, EntryTickets, TICKET_TTL_SECS},
        room::{self, RoomRepository},
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::{
    entry_tickets::{EntryReq, EntryTicketReq, EntryTicketResp},
    rooms::Room,
};
use uuid::Uuid;

pub struct EntryTicketService<T, R, P> {
    pub tickets: T,
    pub rooms: R,
    pub people: P,
}

/// Inexistente, usado, vencido, de outra origem ou de quem já saiu da
/// organização: a mesma resposta.
fn refused() -> DomainError {
    DomainError::new(
        ErrorKind::Unauthenticated,
        "auth.unauthenticated",
        "unauthorized",
    )
}

impl<T: EntryTickets, R: RoomRepository, P: EntryPeople> EntryTicketService<T, R, P> {
    /// A sala é da organização da chave: a reunião dela é, ou, numa sala sem
    /// reunião (as salas simultâneas), o dono é membro activo.
    async fn room_of_org(&self, org: Uuid, code: &str) -> Result<room::Room, DomainError> {
        let room = self.rooms.by_code(code).await?.ok_or_else(not_found)?;
        let booking = self.tickets.booking(&room.code, org).await?;
        let owned = !booking.has_meeting && self.people.is_member(org, room.owner_id).await?;
        match booking.ours || owned {
            true => Ok(room),
            false => Err(not_found()),
        }
    }

    /// O produto que pede o bilhete sabe como a pessoa se chama: o nome entra
    /// no lugar do provisório, e nunca de um que a pessoa ou a organização
    /// tenham escolhido.
    async fn give_name(&self, user: Uuid, name: &str) -> Result<(), DomainError> {
        let placeholder = self.tickets.has_placeholder_name(user).await?;
        if !placeholder || name.trim().is_empty() {
            return Ok(());
        }
        let username = self.people.free_username(name).await;
        // Se falhar, a pessoa entra na mesma, com o nome de antes.
        if let Err(e) = self.tickets.replace_placeholder(user, &username).await {
            tracing::warn!(user_id = %user, "nome por dar a quem entra por bilhete: {e}");
        }
        Ok(())
    }

    /// Quem chama já verificou o âmbito da chave e a origem.
    pub async fn issue(
        &self,
        org: Uuid,
        room_code: &str,
        req: EntryTicketReq,
    ) -> Result<EntryTicketResp, DomainError> {
        let room = self.room_of_org(org, room_code).await?;
        let name = req.name.as_deref();
        let user = self.people.person(org, &req.email, name).await?;
        if let Some(name) = name {
            self.give_name(user, name).await?;
        }
        let ticket = crypto::random_hex(32);
        let grants = EntryTicket {
            org_id: org,
            user_id: user,
            room_id: room.id,
        };
        let hash = crypto::sha256_hex(&ticket);
        self.tickets
            .issue(&hash, grants, &req.origin, TICKET_TTL_SECS)
            .await?;
        Ok(EntryTicketResp {
            ticket,
            expires_in: TICKET_TTL_SECS,
        })
    }

    /// Gasta o bilhete e diz quem entra, e onde.
    pub async fn redeem(&self, req: &EntryReq) -> Result<(Uuid, Room), DomainError> {
        let hash = crypto::sha256_hex(&req.ticket);
        let found = self.tickets.redeem(&hash, &req.origin).await?;
        let ticket = found.ok_or_else(refused)?;
        // A pertença volta a ler-se aqui: quem foi arquivado entretanto não entra.
        if !self.people.is_member(ticket.org_id, ticket.user_id).await? {
            return Err(refused());
        }
        let room = self.tickets.room(ticket.room_id).await?;
        Ok((ticket.user_id, to_dto(room.ok_or_else(refused)?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;
    use delonix_meet_domain::conferencing::{
        entry_ticket::RoomBooking,
        room::{Attached, Booking, Cursor, NewRoom},
    };
    use std::sync::Mutex;

    const ALFA: Uuid = Uuid::from_u128(1);
    const BETA: Uuid = Uuid::from_u128(2);
    const ANA: Uuid = Uuid::from_u128(7);
    const PAGE: &str = "https://360.exemplo.ao";

    /// `booked`: a reunião da sala é da Alfa; senão a sala não tem reunião e é
    /// da Ana.
    struct House {
        booked: bool,
        archived: Mutex<bool>,
        issued: Mutex<Vec<(String, EntryTicket, String)>>,
        named: Mutex<Vec<String>>,
        placeholder: bool,
    }

    fn house(booked: bool) -> House {
        House {
            booked,
            archived: Mutex::new(false),
            issued: Mutex::default(),
            named: Mutex::default(),
            placeholder: true,
        }
    }

    fn a_room() -> room::Room {
        room::Room {
            id: Uuid::from_u128(9),
            code: "alfa-1".into(),
            name: "Alfa".into(),
            owner_id: ANA,
            topology: "sfu".into(),
            waiting_room: false,
            e2ee: false,
            format: "normal".into(),
            allow_guests: true,
            created_at: DateTime::UNIX_EPOCH,
        }
    }

    #[async_trait::async_trait]
    impl EntryTickets for &House {
        async fn issue(
            &self,
            hash: &str,
            ticket: EntryTicket,
            origin: &str,
            _: i64,
        ) -> Result<(), DomainError> {
            let row = (hash.to_string(), ticket, origin.to_string());
            self.issued.lock().unwrap().push(row);
            Ok(())
        }
        async fn redeem(
            &self,
            hash: &str,
            origin: &str,
        ) -> Result<Option<EntryTicket>, DomainError> {
            let mut issued = self.issued.lock().unwrap();
            let at = issued.iter().position(|(h, _, o)| h == hash && o == origin);
            Ok(at.map(|i| issued.remove(i).1))
        }
        async fn booking(&self, _: &str, org: Uuid) -> Result<RoomBooking, DomainError> {
            Ok(RoomBooking {
                has_meeting: self.booked,
                ours: self.booked && org == ALFA,
            })
        }
        async fn room(&self, _: Uuid) -> Result<Option<room::Room>, DomainError> {
            Ok(Some(a_room()))
        }
        async fn has_placeholder_name(&self, _: Uuid) -> Result<bool, DomainError> {
            Ok(self.placeholder)
        }
        async fn replace_placeholder(&self, _: Uuid, name: &str) -> Result<(), DomainError> {
            self.named.lock().unwrap().push(name.into());
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl EntryPeople for &House {
        async fn is_member(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError> {
            Ok((org, user) == (ALFA, ANA) && !*self.archived.lock().unwrap())
        }
        async fn person(&self, _: Uuid, _: &str, _: Option<&str>) -> Result<Uuid, DomainError> {
            Ok(ANA)
        }
        async fn free_username(&self, name: &str) -> String {
            name.to_string()
        }
    }

    #[async_trait::async_trait]
    impl RoomRepository for &House {
        async fn by_code(&self, code: &str) -> Result<Option<room::Room>, DomainError> {
            Ok((code == "alfa-1").then(a_room))
        }
        async fn owned_by(
            &self,
            _: Uuid,
            _: Option<&Cursor>,
            _: i64,
        ) -> Result<Vec<room::Room>, DomainError> {
            unreachable!()
        }
        async fn create(&self, _: &NewRoom) -> Result<room::Room, DomainError> {
            unreachable!()
        }
        async fn set_allow_guests(&self, _: Uuid, _: bool) -> Result<room::Room, DomainError> {
            unreachable!()
        }
        async fn delete_if_bare(&self, _: &room::Room) -> Result<Attached, DomainError> {
            unreachable!()
        }
        async fn next_booking(&self, _: &str) -> Result<Option<Booking>, DomainError> {
            unreachable!()
        }
    }

    fn service(house: &House) -> EntryTicketService<&House, &House, &House> {
        EntryTicketService {
            tickets: house,
            rooms: house,
            people: house,
        }
    }

    fn ask(name: Option<&str>) -> EntryTicketReq {
        EntryTicketReq {
            email: "ana@exemplo.ao".into(),
            name: name.map(Into::into),
            origin: PAGE.into(),
        }
    }

    fn show(ticket: &str, origin: &str) -> EntryReq {
        EntryReq {
            ticket: ticket.into(),
            origin: origin.into(),
        }
    }

    #[tokio::test]
    async fn a_ticket_opens_one_room_once_and_only_from_its_page() {
        let house = house(true);
        let svc = service(&house);
        let ticket = svc.issue(ALFA, "alfa-1", ask(None)).await.unwrap().ticket;
        assert_ne!(house.issued.lock().unwrap()[0].0, ticket, "só o hash fica");
        let elsewhere = show(&ticket, "https://outro.exemplo.ao");
        assert!(svc.redeem(&elsewhere).await.is_err());
        let (user, room) = svc.redeem(&show(&ticket, PAGE)).await.unwrap();
        assert_eq!((user, room.code.as_str()), (ANA, "alfa-1"));
        let again = svc.redeem(&show(&ticket, PAGE)).await.err().unwrap();
        assert_eq!(again.kind, ErrorKind::Unauthenticated);
    }

    #[tokio::test]
    async fn who_left_the_organization_does_not_enter() {
        let house = house(true);
        let svc = service(&house);
        let ticket = svc.issue(ALFA, "alfa-1", ask(None)).await.unwrap().ticket;
        *house.archived.lock().unwrap() = true;
        let refused = svc.redeem(&show(&ticket, PAGE)).await.err().unwrap();
        assert_eq!(refused.kind, ErrorKind::Unauthenticated);
    }

    #[tokio::test]
    async fn another_organization_does_not_learn_the_room_exists() {
        for booked in [true, false] {
            let house = house(booked);
            let svc = service(&house);
            assert!(svc.issue(ALFA, "alfa-1", ask(None)).await.is_ok());
            let foreign = svc.issue(BETA, "alfa-1", ask(None)).await.err().unwrap();
            let unknown = svc.issue(ALFA, "nada", ask(None)).await.err().unwrap();
            assert_eq!((foreign.kind, foreign.code), (unknown.kind, unknown.code));
        }
    }

    #[tokio::test]
    async fn a_name_replaces_only_the_provisional_one() {
        let provisional = house(true);
        let svc = service(&provisional);
        for name in ["Ana Maria", "  "] {
            svc.issue(ALFA, "alfa-1", ask(Some(name))).await.unwrap();
        }
        assert_eq!(*provisional.named.lock().unwrap(), ["Ana Maria"]);
        let chosen = House {
            placeholder: false,
            ..house(true)
        };
        let svc = service(&chosen);
        svc.issue(ALFA, "alfa-1", ask(Some("Outra"))).await.unwrap();
        assert!(chosen.named.lock().unwrap().is_empty());
    }
}
