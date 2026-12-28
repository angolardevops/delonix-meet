//! Casos de uso das filiais, dos grupos e das salas físicas.

use delonix_meet_core::DomainError;
use delonix_meet_domain::organization::structure as rules;
use delonix_meet_facade::structure::{
    Branch, CreateBranchReq, CreateGroupReq, CreateMeetingRoomReq, Group, MeetingRoom, Structure,
};
use delonix_meet_facade::Caller;

pub struct StructureService<R, M> {
    pub repository: R,
    pub membership: M,
}

fn branch(r: rules::Branch) -> Branch {
    Branch {
        id: r.id,
        org_id: r.org_id,
        name: r.name,
        location: r.location,
        created_at: r.created_at,
    }
}

fn group(r: rules::Group) -> Group {
    Group {
        id: r.id,
        org_id: r.org_id,
        name: r.name,
        member_count: r.member_count,
    }
}

fn meeting_room(r: rules::MeetingRoom) -> MeetingRoom {
    MeetingRoom {
        id: r.id,
        org_id: r.org_id,
        name: r.name,
        location: r.location,
        capacity: r.capacity,
    }
}

impl<R: rules::StructureRepository, M: rules::Membership> Structure for StructureService<R, M> {
    async fn branches(&self, caller: &Caller) -> Result<Vec<Branch>, DomainError> {
        let found = self.repository.branches(caller.org_id()).await?;
        Ok(found.into_iter().map(branch).collect())
    }

    async fn create_branch(
        &self,
        caller: &Caller,
        cmd: CreateBranchReq,
    ) -> Result<Branch, DomainError> {
        let name = rules::validate_name(&cmd.name, "da filial")?;
        let location = cmd.location.trim();
        let made = self
            .repository
            .insert_branch(caller.org_id(), name, location);
        made.await.map(branch)
    }

    async fn groups(&self, caller: &Caller) -> Result<Vec<Group>, DomainError> {
        let found = self
            .repository
            .groups(caller.org_id(), caller.user_id())
            .await?;
        Ok(found.into_iter().map(group).collect())
    }

    async fn create_group(
        &self,
        caller: &Caller,
        cmd: CreateGroupReq,
    ) -> Result<Group, DomainError> {
        let (org_id, creator) = (caller.org_id(), caller.user_id());
        let name = rules::validate_name(&cmd.name, "do grupo")?;
        let asked = rules::group_members(cmd.member_ids, creator);
        let members = self.membership.active_among(org_id, &asked).await?;
        self.repository
            .insert_group(org_id, creator, name, &members)
            .await
            .map(group)
    }

    async fn meeting_rooms(&self, caller: &Caller) -> Result<Vec<MeetingRoom>, DomainError> {
        let found = self.repository.meeting_rooms(caller.org_id()).await?;
        Ok(found.into_iter().map(meeting_room).collect())
    }

    async fn create_meeting_room(
        &self,
        caller: &Caller,
        cmd: CreateMeetingRoomReq,
    ) -> Result<MeetingRoom, DomainError> {
        let name = rules::validate_name(&cmd.name, "da sala")?;
        let (location, capacity) = (cmd.location.trim(), cmd.capacity.max(0));
        self.repository
            .insert_meeting_room(caller.org_id(), name, location, capacity)
            .await
            .map(meeting_room)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::sync::Mutex;
    use uuid::Uuid;

    const STRANGER: Uuid = Uuid::from_u128(9);

    /// Guarda os membros do último grupo.
    #[derive(Default)]
    struct World(Mutex<Vec<Uuid>>);

    #[async_trait::async_trait]
    impl rules::Membership for &World {
        async fn active_among(&self, _: Uuid, ids: &[Uuid]) -> Result<Vec<Uuid>, DomainError> {
            Ok(ids.iter().copied().filter(|id| *id != STRANGER).collect())
        }
    }

    #[async_trait::async_trait]
    impl rules::StructureRepository for &World {
        async fn branches(&self, _: Uuid) -> Result<Vec<rules::Branch>, DomainError> {
            Ok(vec![])
        }
        async fn insert_branch(
            &self,
            org_id: Uuid,
            name: &str,
            location: &str,
        ) -> Result<rules::Branch, DomainError> {
            Ok(rules::Branch {
                id: Uuid::new_v4(),
                org_id,
                name: name.into(),
                location: location.into(),
                created_at: Utc::now(),
            })
        }
        async fn groups(&self, _: Uuid, _: Uuid) -> Result<Vec<rules::Group>, DomainError> {
            Ok(vec![])
        }
        async fn insert_group(
            &self,
            org_id: Uuid,
            _: Uuid,
            name: &str,
            members: &[Uuid],
        ) -> Result<rules::Group, DomainError> {
            *self.0.lock().unwrap() = members.to_vec();
            Ok(rules::Group {
                id: Uuid::new_v4(),
                org_id,
                name: name.into(),
                member_count: members.len() as i64,
            })
        }
        async fn meeting_rooms(&self, _: Uuid) -> Result<Vec<rules::MeetingRoom>, DomainError> {
            Ok(vec![])
        }
        async fn insert_meeting_room(
            &self,
            org_id: Uuid,
            name: &str,
            location: &str,
            capacity: i32,
        ) -> Result<rules::MeetingRoom, DomainError> {
            Ok(rules::MeetingRoom {
                id: Uuid::new_v4(),
                org_id,
                name: name.into(),
                location: location.into(),
                capacity,
            })
        }
    }

    #[tokio::test]
    async fn a_group_has_its_creator_once_and_no_strangers() {
        let world = World::default();
        let service = StructureService {
            repository: &world,
            membership: &world,
        };
        let who = Caller::verified(Uuid::from_u128(1), Uuid::from_u128(2));
        let colleague = Uuid::from_u128(3);
        let cmd = CreateGroupReq {
            name: " Direcção ".into(),
            member_ids: vec![colleague, STRANGER, who.user_id(), colleague],
        };
        let made = service.create_group(&who, cmd).await.unwrap();
        assert_eq!((made.name.as_str(), made.member_count), ("Direcção", 2));
        assert_eq!(*world.0.lock().unwrap(), [who.user_id(), colleague]);
    }

    #[tokio::test]
    async fn names_are_trimmed_and_checked_and_a_room_never_has_negative_seats() {
        let world = World::default();
        let service = StructureService {
            repository: &world,
            membership: &world,
        };
        let who = Caller::verified(Uuid::from_u128(1), Uuid::from_u128(2));
        for name in ["  ".to_string(), "x".repeat(121)] {
            let location = String::new();
            let cmd = CreateBranchReq { name, location };
            let refused = service.create_branch(&who, cmd).await;
            assert_eq!(refused.err().unwrap().code, "invalid_argument");
        }
        let cmd = CreateMeetingRoomReq {
            name: " Sala A ".into(),
            location: " Piso 2 ".into(),
            capacity: -3,
        };
        let room = service.create_meeting_room(&who, cmd).await.unwrap();
        let got = (room.name.as_str(), room.location.as_str(), room.capacity);
        assert_eq!(got, ("Sala A", "Piso 2", 0));
    }

    #[test]
    fn the_quota_refuses_at_the_limit() {
        assert!(rules::ensure_quota(1, Some(2)).is_ok());
        assert!(rules::ensure_quota(9, None).is_ok());
        let full = rules::ensure_quota(2, Some(2)).unwrap_err();
        assert_eq!(full.code, "conflict");
    }
}
