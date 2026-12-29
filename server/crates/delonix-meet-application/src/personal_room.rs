//! Casos de uso de «a minha sala».

use crate::rooms::to_dto;
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::{
    personal_room::{default_name, validate_name, DialIns, PersonalRooms, RoomLinks},
    room::Room,
};
use delonix_meet_facade::personal_room::{DialIn, MyRoom, PersonalRoom, UpdatePersonalRoomReq};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct MyRoomService<R, D, L, A> {
    pub rooms: R,
    pub dial_ins: D,
    pub links: L,
    pub audit: A,
}

impl<R: PersonalRooms, D: DialIns, L: RoomLinks, A: AuditSink> MyRoomService<R, D, L, A> {
    async fn ensure(&self, owner: Uuid) -> Result<Room, DomainError> {
        let name = default_name(&self.rooms.owner_name(owner).await?);
        self.rooms.ensure(owner, &name).await
    }

    async fn view(&self, room: Room) -> Result<PersonalRoom, DomainError> {
        let orgs = self.links.orgs_of(room.owner_id).await;
        let join_url = self.links.link(orgs.first().copied(), &room.code).await;
        let dial_in = self.dial_ins.of_room(&orgs, &room.code).await?;
        Ok(PersonalRoom {
            room: to_dto(room),
            join_url,
            dial_in: dial_in.map(|d| DialIn {
                number: d.number,
                pin: d.pin,
            }),
        })
    }

    async fn record(&self, org: Option<Uuid>, operation: &str, room: &Room) {
        let entry = AuditEntry::new(room.owner_id.to_string(), operation, "ok")
            .in_tenant(org.map(|o| o.to_string()))
            .with_detail("summary", room.id.to_string())
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R: PersonalRooms, D: DialIns, L: RoomLinks, A: AuditSink> MyRoom
    for MyRoomService<R, D, L, A>
{
    async fn show(&self, owner: Uuid) -> Result<PersonalRoom, DomainError> {
        self.view(self.ensure(owner).await?).await
    }

    async fn change(
        &self,
        owner: Uuid,
        change: UpdatePersonalRoomReq,
    ) -> Result<PersonalRoom, DomainError> {
        let name = change.name.as_deref().map(validate_name).transpose()?;
        self.ensure(owner).await?;
        let changed = self
            .rooms
            .change(owner, name.as_deref(), change.waiting_room);
        self.view(changed.await?).await
    }

    async fn rotate_code(&self, owner: Uuid) -> Result<PersonalRoom, DomainError> {
        self.ensure(owner).await?;
        let room = self.rooms.rotate_code(owner).await?;
        self.record(None, "personal_room.code_rotated", &room).await;
        self.view(room).await
    }

    async fn rotate_pin(&self, owner: Uuid) -> Result<PersonalRoom, DomainError> {
        let room = self.ensure(owner).await?;
        let orgs = self.links.orgs_of(owner).await;
        let Some(org) = self.dial_ins.rotate_pin(&orgs, &room.code).await? else {
            return Err(DomainError::conflict(
                "personal_room.no_dial_in",
                "a sua sala pessoal não tem número de dial-in: peça a um administrador que o ligue",
            ));
        };
        self.record(Some(org), "personal_room.pin_rotated", &room)
            .await;
        self.view(room).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::conferencing::personal_room;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ANA: Uuid = Uuid::from_u128(1);
    const ORG: Uuid = Uuid::from_u128(7);

    /// A casa da Ana; `pin` é o do dial-in, se houver.
    struct House {
        room: Mutex<Room>,
        pin: Mutex<Option<String>>,
    }

    fn house(pin: Option<&str>) -> House {
        House {
            room: Mutex::new(Room {
                id: Uuid::nil(),
                code: "old".into(),
                name: "Sala de ana".into(),
                owner_id: ANA,
                topology: "sfu".into(),
                waiting_room: true,
                e2ee: false,
                format: "normal".into(),
                allow_guests: true,
                created_at: Default::default(),
            }),
            pin: Mutex::new(pin.map(Into::into)),
        }
    }

    #[async_trait::async_trait]
    impl PersonalRooms for &House {
        async fn owner_name(&self, _: Uuid) -> Result<String, DomainError> {
            Ok("ana".into())
        }
        async fn ensure(&self, _: Uuid, name: &str) -> Result<Room, DomainError> {
            assert_eq!(name, "Sala de ana");
            Ok(self.room.lock().unwrap().clone())
        }
        async fn change(
            &self,
            _: Uuid,
            name: Option<&str>,
            _: Option<bool>,
        ) -> Result<Room, DomainError> {
            let mut room = self.room.lock().unwrap();
            room.name = name.map_or(room.name.clone(), Into::into);
            Ok(room.clone())
        }
        async fn rotate_code(&self, _: Uuid) -> Result<Room, DomainError> {
            let mut room = self.room.lock().unwrap();
            room.code = "new".into();
            Ok(room.clone())
        }
    }

    #[async_trait::async_trait]
    impl DialIns for &House {
        async fn of_room(
            &self,
            orgs: &[Uuid],
            code: &str,
        ) -> Result<Option<personal_room::DialIn>, DomainError> {
            assert_eq!(orgs, [ORG]);
            let pin = self.pin.lock().unwrap().clone();
            Ok(pin
                .filter(|_| code == "old")
                .map(|pin| personal_room::DialIn {
                    number: "+244900000001".into(),
                    pin,
                }))
        }
        async fn rotate_pin(&self, _: &[Uuid], _: &str) -> Result<Option<Uuid>, DomainError> {
            let mut pin = self.pin.lock().unwrap();
            Ok(pin.as_mut().map(|pin| {
                *pin = "222222".into();
                ORG
            }))
        }
    }

    #[async_trait::async_trait]
    impl RoomLinks for &House {
        async fn orgs_of(&self, _: Uuid) -> Vec<Uuid> {
            vec![ORG]
        }
        async fn link(&self, _: Option<Uuid>, code: &str) -> String {
            format!("/#/r/{code}")
        }
    }

    fn service(h: &House) -> MyRoomService<&House, &House, &House, RecordingAuditSink> {
        MyRoomService {
            rooms: h,
            dial_ins: h,
            links: h,
            audit: RecordingAuditSink::default(),
        }
    }

    #[tokio::test]
    async fn a_new_code_leaves_the_phone_behind() {
        let h = house(Some("111111"));
        let s = service(&h);
        assert!(s.show(ANA).await.unwrap().dial_in.is_some());
        let rotated = s.rotate_code(ANA).await.unwrap();
        assert_eq!(rotated.join_url, "/#/r/new");
        assert!(rotated.dial_in.is_none());
        let entries = s.audit.entries();
        assert_eq!(entries[0].operation, "personal_room.code_rotated");
    }

    #[tokio::test]
    async fn a_new_pin_needs_a_number_and_belongs_to_its_org() {
        let h = house(None);
        let refused = service(&h).rotate_pin(ANA).await.unwrap_err();
        assert_eq!(refused.code, "personal_room.no_dial_in");

        let h = house(Some("111111"));
        let s = service(&h);
        let pin = s.rotate_pin(ANA).await.unwrap().dial_in.unwrap().pin;
        assert_eq!(pin, "222222");
        assert_eq!(s.audit.entries()[0].tenant, Some(ORG.to_string()));
    }

    #[tokio::test]
    async fn a_bad_name_changes_nothing() {
        let h = house(None);
        let change = |name: &str| UpdatePersonalRoomReq {
            name: Some(name.into()),
            waiting_room: Some(false),
        };
        assert!(service(&h).change(ANA, change("  ")).await.is_err());
        assert_eq!(h.room.lock().unwrap().name, "Sala de ana");
        let changed = service(&h).change(ANA, change(" Direcção ")).await.unwrap();
        assert_eq!(changed.room.name, "Direcção");
    }
}
