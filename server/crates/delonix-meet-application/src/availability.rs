//! Caso de uso da verificação de sobreposições.

use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::availability::{AvailabilityReader, Busy, Overlap, Slot};
use delonix_meet_facade::availability::{
    Availability, ConflictCheckReq, Conflicts, ParticipantConflict, RoomConflict,
};
use uuid::Uuid;

pub struct AvailabilityService<R> {
    pub reader: R,
}

fn participant(b: Busy) -> ParticipantConflict {
    ParticipantConflict {
        user_id: b.user_id,
        username: b.username,
        meeting_id: b.overlap.meeting_id,
        meeting_title: b.overlap.meeting_title,
        starts_at: b.overlap.starts_at,
    }
}

fn room(o: Overlap) -> RoomConflict {
    RoomConflict {
        meeting_id: o.meeting_id,
        meeting_title: o.meeting_title,
        starts_at: o.starts_at,
    }
}

impl<R: AvailabilityReader> AvailabilityService<R> {
    /// A mesma conta para a pré-verificação e para a criação.
    pub async fn conflicts(&self, slot: &Slot) -> Result<Conflicts, DomainError> {
        let busy = self.reader.busy(slot).await?;
        let rooms = self.reader.room_overlaps(slot).await?;
        Ok(Conflicts {
            participants: busy.into_iter().map(participant).collect(),
            room: rooms.into_iter().map(room).collect(),
        })
    }
}

impl<R: AvailabilityReader> Availability for AvailabilityService<R> {
    async fn check(
        &self,
        user_id: Uuid,
        request: ConflictCheckReq,
    ) -> Result<Conflicts, DomainError> {
        self.conflicts(&Slot::new(
            user_id,
            &request.invitee_ids,
            request.starts_at,
            request.duration_min,
            request.room_ref,
        ))
        .await
    }
}

/// Uma sala física não acolhe duas reuniões em simultâneo: bloqueia. A
/// sobreposição de agenda de participantes só avisa; eles aceitam ou recusam.
pub fn ensure_room_is_free(conflicts: &Conflicts) -> Result<(), DomainError> {
    match conflicts.room.first() {
        None => Ok(()),
        Some(other) => Err(DomainError::conflict(
            "conflict",
            format!(
                "a sala presencial já está reservada por «{}» nesse horário",
                other.meeting_title
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    struct Full;

    fn overlap() -> Overlap {
        Overlap {
            meeting_id: Uuid::nil(),
            meeting_title: "Direcção".into(),
            starts_at: Utc::now(),
        }
    }

    #[async_trait::async_trait]
    impl AvailabilityReader for Full {
        async fn busy(&self, slot: &Slot) -> Result<Vec<Busy>, DomainError> {
            let busy = |user_id: &Uuid| Busy {
                user_id: *user_id,
                username: "ana".into(),
                overlap: overlap(),
            };
            Ok(slot.user_ids.iter().map(busy).collect())
        }
        async fn room_overlaps(&self, slot: &Slot) -> Result<Vec<Overlap>, DomainError> {
            Ok(slot.room_ref.map(|_| overlap()).into_iter().collect())
        }
    }

    #[tokio::test]
    async fn busy_people_only_warn_and_a_taken_room_blocks() {
        let service = AvailabilityService { reader: Full };
        let ask = |room_ref| ConflictCheckReq {
            starts_at: Utc::now(),
            duration_min: 30,
            invitee_ids: vec![Uuid::from_u128(2)],
            room_ref,
        };
        let host = Uuid::from_u128(1);
        let people = service.check(host, ask(None)).await.unwrap();
        assert_eq!(people.participants.len(), 2);
        assert!(ensure_room_is_free(&people).is_ok());
        let taken = service.check(host, ask(Some(Uuid::nil()))).await.unwrap();
        let refused = ensure_room_is_free(&taken).unwrap_err();
        assert_eq!(refused.code, "conflict");
        assert!(refused.message.contains("«Direcção»"));
    }
}
