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
        meeting_title: b.overlap.meeting_title.unwrap_or_default(),
        starts_at: b.overlap.starts_at,
    }
}

fn room(o: Overlap) -> RoomConflict {
    RoomConflict {
        meeting_id: o.meeting_id,
        meeting_title: o.meeting_title.unwrap_or_default(),
        starts_at: o.starts_at,
    }
}

impl<R: AvailabilityReader> AvailabilityService<R> {
    async fn participants(&self, slot: &Slot) -> Result<Vec<ParticipantConflict>, DomainError> {
        let busy = self.reader.busy(slot).await?;
        Ok(busy.into_iter().map(participant).collect())
    }

    /// Para marcar. Uma sala física não acolhe duas reuniões em simultâneo:
    /// bloqueia, seja de quem for. A sobreposição de agenda de participantes só
    /// avisa; eles aceitam ou recusam.
    pub async fn for_booking(&self, slot: &Slot) -> Result<Conflicts, DomainError> {
        ensure_room_is_free(&self.reader.room_overlaps(slot).await?)?;
        Ok(Conflicts {
            participants: self.participants(slot).await?,
            room: vec![],
        })
    }
}

impl<R: AvailabilityReader> Availability for AvailabilityService<R> {
    async fn check(
        &self,
        user_id: Uuid,
        request: ConflictCheckReq,
    ) -> Result<Conflicts, DomainError> {
        let slot = Slot::new(
            user_id,
            &request.invitee_ids,
            request.starts_at,
            request.duration_min,
            request.room_ref,
        );
        let shared = match slot.room_ref {
            Some(room) => self.reader.room_is_shared(room, user_id).await?,
            None => false,
        };
        // A ocupação da sala de outra organização não se mostra.
        let rooms = match shared {
            true => self.reader.room_overlaps(&slot).await?,
            false => vec![],
        };
        Ok(Conflicts {
            participants: self.participants(&slot).await?,
            room: rooms.into_iter().map(room).collect(),
        })
    }
}

fn ensure_room_is_free(overlaps: &[Overlap]) -> Result<(), DomainError> {
    let Some(other) = overlaps.first() else {
        return Ok(());
    };
    let by = other.meeting_title.as_ref();
    let by = by.map(|t| format!(" por «{t}»")).unwrap_or_default();
    Err(DomainError::conflict(
        "conflict",
        format!("a sala presencial já está reservada{by} nesse horário"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    const HOST: Uuid = Uuid::from_u128(1);
    const OUR_ROOM: Uuid = Uuid::from_u128(5);
    const THEIR_ROOM: Uuid = Uuid::from_u128(6);

    /// Tudo ocupado. A sala da casa, com uma reunião de quem pergunta.
    struct Full;

    fn overlap(title: Option<&str>) -> Overlap {
        Overlap {
            meeting_id: Uuid::nil(),
            meeting_title: title.map(Into::into),
            starts_at: Utc::now(),
        }
    }

    #[async_trait::async_trait]
    impl AvailabilityReader for Full {
        async fn busy(&self, slot: &Slot) -> Result<Vec<Busy>, DomainError> {
            let busy = |user_id: &Uuid| Busy {
                user_id: *user_id,
                username: "ana".into(),
                overlap: overlap((*user_id == slot.host).then_some("Minha")),
            };
            Ok(slot.user_ids.iter().map(busy).collect())
        }
        async fn room_overlaps(&self, slot: &Slot) -> Result<Vec<Overlap>, DomainError> {
            let title = |r| (r == OUR_ROOM).then_some("Direcção");
            let taken = slot.room_ref.map(|r| overlap(title(r)));
            Ok(taken.into_iter().collect())
        }
        async fn room_is_shared(&self, room: Uuid, _: Uuid) -> Result<bool, DomainError> {
            Ok(room == OUR_ROOM)
        }
    }

    const SERVICE: AvailabilityService<Full> = AvailabilityService { reader: Full };

    fn book(room: Option<Uuid>) -> Slot {
        Slot::new(HOST, &[Uuid::from_u128(2)], Utc::now(), 30, room)
    }

    async fn ask(room_ref: Option<Uuid>) -> Conflicts {
        let request = ConflictCheckReq {
            starts_at: Utc::now(),
            duration_min: 30,
            invitee_ids: vec![Uuid::from_u128(2)],
            room_ref,
        };
        SERVICE.check(HOST, request).await.unwrap()
    }

    #[tokio::test]
    async fn busy_people_only_warn_and_a_hidden_title_comes_empty() {
        let booked = SERVICE.for_booking(&book(None)).await.unwrap();
        let titles = |c: &Conflicts| -> Vec<String> {
            c.participants
                .iter()
                .map(|p| p.meeting_title.clone())
                .collect()
        };
        assert_eq!(titles(&booked), ["", "Minha"]);
        assert_eq!(titles(&ask(None).await), ["", "Minha"]);
    }

    #[tokio::test]
    async fn a_taken_room_blocks_and_only_ours_is_shown_before() {
        assert_eq!(ask(Some(OUR_ROOM)).await.room[0].meeting_title, "Direcção");
        assert!(ask(Some(THEIR_ROOM)).await.room.is_empty());
        let refused = |room| async move {
            let refused = SERVICE.for_booking(&book(Some(room))).await.unwrap_err();
            assert_eq!(refused.code, "conflict");
            refused.message
        };
        assert!(refused(OUR_ROOM).await.contains("por «Direcção» nesse"));
        assert!(refused(THEIR_ROOM)
            .await
            .contains("reservada nesse horário"));
    }
}
