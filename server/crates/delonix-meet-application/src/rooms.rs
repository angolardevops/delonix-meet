//! Casos de uso das salas de cada pessoa.

use chrono::Utc;
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::{
    conferencing::room::{self, Cursor, NewRoom, RoomRepository, RoomRights},
    identity::own_account::not_found,
};
use delonix_meet_facade::rooms::{
    CreateRoomReq, PatchRoomReq, Room, RoomEntrance, RoomPage, Rooms,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct RoomsService<R, H, A> {
    pub rooms: R,
    pub rights: H,
    pub audit: A,
}

#[must_use]
pub fn to_dto(r: room::Room) -> Room {
    Room {
        id: r.id,
        code: r.code,
        name: r.name,
        owner_id: r.owner_id,
        topology: r.topology,
        waiting_room: r.waiting_room,
        e2ee: r.e2ee,
        format: r.format,
        allow_guests: r.allow_guests,
        created_at: r.created_at,
    }
}

#[must_use]
pub fn from_dto(r: &Room) -> room::Room {
    room::Room {
        id: r.id,
        code: r.code.clone(),
        name: r.name.clone(),
        owner_id: r.owner_id,
        topology: r.topology.clone(),
        waiting_room: r.waiting_room,
        e2ee: r.e2ee,
        format: r.format.clone(),
        allow_guests: r.allow_guests,
        created_at: r.created_at,
    }
}

impl<R: RoomRepository, H, A> RoomsService<R, H, A> {
    async fn find(&self, code: &str) -> Result<room::Room, DomainError> {
        self.rooms.by_code(code).await?.ok_or_else(not_found)
    }
}

impl<R: RoomRepository, H: RoomRights, A: AuditSink> Rooms for RoomsService<R, H, A> {
    async fn mine(&self, owner: Uuid, page: PageRequest) -> Result<RoomPage, DomainError> {
        let size = page.size();
        let after: Option<Cursor> = page.cursor()?;
        let limit = i64::from(size) + 1;
        let rows = self.rooms.owned_by(owner, after.as_ref(), limit).await?;
        let page = Page::from_overfetch(rows, size, |r: &room::Room| Cursor {
            at: r.created_at,
            id: r.id,
        });
        Ok(RoomPage {
            items: page.items.into_iter().map(to_dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn show(&self, room_code: &str) -> Result<Room, DomainError> {
        Ok(to_dto(self.find(room_code).await?))
    }

    async fn entrance(&self, room_code: &str) -> Result<RoomEntrance, DomainError> {
        let room = self.find(room_code).await?;
        let booking = self.rooms.next_booking(&room.code).await?;
        Ok(RoomEntrance {
            code: room.code,
            name: room.name,
            allow_guests: room.allow_guests,
            waiting_room: room.waiting_room,
            e2ee: room.e2ee,
            starts_at: booking.map(|b| b.starts_at),
            duration_min: booking.map(|b| b.duration_min),
            // Sem reunião por acabar, a sala está sempre aberta.
            open: booking.is_none_or(|b| b.is_open(Utc::now())),
        })
    }

    async fn create(&self, owner: Uuid, request: CreateRoomReq) -> Result<Room, DomainError> {
        let new = NewRoom {
            owner_id: owner,
            name: request.name,
            topology: request.topology.unwrap_or_else(|| "sfu".into()),
            waiting_room: request.waiting_room,
            e2ee: request.e2ee,
            format: request.format.unwrap_or_else(|| "normal".into()),
        };
        let new = new.checked()?;
        self.rights.ensure_may_create(owner).await?;
        let room = self.rooms.create(&new).await?;
        let room = match request.allow_guests {
            Some(allow) if allow != room.allow_guests => {
                self.rooms.set_allow_guests(room.id, allow).await?
            }
            _ => room,
        };
        Ok(to_dto(room))
    }

    async fn change(
        &self,
        user: Uuid,
        room_code: &str,
        change: PatchRoomReq,
    ) -> Result<Room, DomainError> {
        let room = self.find(room_code).await?;
        room.ensure_owner(user)?;
        let changed = self.rooms.set_allow_guests(room.id, change.allow_guests);
        Ok(to_dto(changed.await?))
    }

    async fn delete(&self, user: Uuid, room_code: &str) -> Result<(), DomainError> {
        let room = self.find(room_code).await?;
        room.ensure_owner(user)?;
        self.rooms.delete_if_bare(&room).await?.ensure_nothing()?;
        let entry = AuditEntry::new(user.to_string(), "room.deleted", "ok")
            .with_detail("summary", room.code)
            .redacted();
        let _ = self.audit.record(&entry).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::conferencing::room::{Attached, Booking};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ANA: Uuid = Uuid::from_u128(1);
    const RUI: Uuid = Uuid::from_u128(2);

    #[derive(Default)]
    struct House {
        may_not_create: bool,
        attached: Attached,
        done: Mutex<Vec<String>>,
    }

    fn room(allow_guests: bool) -> room::Room {
        room::Room {
            id: Uuid::nil(),
            code: "abc".into(),
            name: "Sala".into(),
            owner_id: ANA,
            topology: "sfu".into(),
            waiting_room: false,
            e2ee: false,
            format: "normal".into(),
            allow_guests,
            created_at: Utc::now(),
        }
    }

    #[async_trait::async_trait]
    impl RoomRepository for &House {
        async fn by_code(&self, code: &str) -> Result<Option<room::Room>, DomainError> {
            Ok((code == "abc").then(|| room(true)))
        }
        async fn owned_by(
            &self,
            _: Uuid,
            _: Option<&Cursor>,
            limit: i64,
        ) -> Result<Vec<room::Room>, DomainError> {
            Ok((0..limit).map(|_| room(true)).collect())
        }
        async fn create(&self, _: &NewRoom) -> Result<room::Room, DomainError> {
            self.done.lock().unwrap().push("create".into());
            Ok(room(true))
        }
        async fn set_allow_guests(&self, _: Uuid, allow: bool) -> Result<room::Room, DomainError> {
            self.done.lock().unwrap().push(format!("guests {allow}"));
            Ok(room(allow))
        }
        async fn delete_if_bare(&self, _: &room::Room) -> Result<Attached, DomainError> {
            Ok(self.attached)
        }
        async fn next_booking(&self, _: &str) -> Result<Option<Booking>, DomainError> {
            Ok(None)
        }
    }

    #[async_trait::async_trait]
    impl RoomRights for &House {
        async fn ensure_may_create(&self, _: Uuid) -> Result<(), DomainError> {
            match self.may_not_create {
                true => Err(DomainError::forbidden("permission_denied")),
                false => Ok(()),
            }
        }
    }

    fn service(house: &House) -> RoomsService<&House, &House, RecordingAuditSink> {
        RoomsService {
            rooms: house,
            rights: house,
            audit: RecordingAuditSink::default(),
        }
    }

    fn request(allow_guests: Option<bool>) -> CreateRoomReq {
        CreateRoomReq {
            name: "Sala".into(),
            topology: None,
            waiting_room: false,
            e2ee: false,
            format: None,
            allow_guests,
        }
    }

    #[tokio::test]
    async fn only_the_owner_changes_or_deletes() {
        let house = House::default();
        let s = service(&house);
        let change = || PatchRoomReq {
            allow_guests: false,
        };
        assert!(s.change(RUI, "abc", change()).await.is_err());
        assert!(s.delete(RUI, "abc").await.is_err());
        assert_eq!(s.delete(ANA, "xyz").await.unwrap_err().code, "not_found");
        assert!(house.done.lock().unwrap().is_empty() && s.audit.entries().is_empty());

        assert!(!s.change(ANA, "abc", change()).await.unwrap().allow_guests);
        s.delete(ANA, "abc").await.unwrap();
        assert_eq!(s.audit.entries()[0].operation, "room.deleted");
    }

    #[tokio::test]
    async fn a_room_with_a_studio_stays_and_no_deletion_is_recorded() {
        let house = House {
            attached: Attached {
                studio: true,
                ..Attached::default()
            },
            ..House::default()
        };
        let s = service(&house);
        let refused = s.delete(ANA, "abc").await.unwrap_err();
        assert_eq!(refused.code, "room.has_studio");
        assert!(s.audit.entries().is_empty());
    }

    #[tokio::test]
    async fn creating_needs_the_right_and_keeps_the_guest_choice() {
        let house = House::default();
        let made = service(&house).create(ANA, request(Some(false))).await;
        assert!(!made.unwrap().allow_guests);
        assert_eq!(*house.done.lock().unwrap(), ["create", "guests false"]);

        let barred = House {
            may_not_create: true,
            ..House::default()
        };
        assert!(service(&barred).create(ANA, request(None)).await.is_err());
        assert!(barred.done.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_page_says_when_there_is_more() {
        let house = House::default();
        let page = PageRequest {
            page_size: Some(2),
            page_token: None,
        };
        let page = service(&house).mine(ANA, page).await.unwrap();
        assert_eq!(page.items.len(), 2);
        assert!(page.next_page_token.is_some());
        let door = service(&house).entrance("abc").await.unwrap();
        assert!(door.open && door.starts_at.is_none());
    }
}
