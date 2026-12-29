//! Casos de uso do que se passa numa sala: a conversa e as medições da chamada.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    conferencing::{
        call_quality::{CallMeasurements, CallMeter, Sample, Timings},
        room::{Room, RoomRepository},
        room_chat::{ChatHistory, RoomDoor},
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::room_activity::{ChatMessage, QosSample, RoomActivity, TimingsReq};
use uuid::Uuid;

pub struct RoomActivityService<R, D, C, Q, M> {
    pub rooms: R,
    pub door: D,
    pub chat: C,
    pub measurements: Q,
    pub meter: M,
}

impl<R: RoomRepository, D: RoomDoor, C, Q, M> RoomActivityService<R, D, C, Q, M> {
    async fn open(&self, code: &str) -> Result<Room, DomainError> {
        let room = self.rooms.by_code(code).await?.ok_or_else(not_found)?;
        self.door.ensure_open(&room).await?;
        Ok(room)
    }
}

impl<R, D, C, Q, M> RoomActivity for RoomActivityService<R, D, C, Q, M>
where
    R: RoomRepository,
    D: RoomDoor,
    C: ChatHistory,
    Q: CallMeasurements,
    M: CallMeter,
{
    async fn chat(&self, reader: Uuid, room_code: &str) -> Result<Vec<ChatMessage>, DomainError> {
        let room = self.open(room_code).await?;
        let messages = self.chat.seen_by(room.id, reader).await?;
        let messages = messages.into_iter().map(|m| ChatMessage {
            id: m.id,
            user_id: m.user_id,
            username: m.username,
            message: m.message,
            created_at: m.created_at,
            parent_id: m.parent_id,
            reactions: m.reactions,
            to_user_id: m.to_user_id,
            to_username: m.to_username,
        });
        Ok(messages.collect())
    }

    async fn report_timings(
        &self,
        user: Uuid,
        room_code: &str,
        t: TimingsReq,
    ) -> Result<(), DomainError> {
        let room = self.open(room_code).await?;
        let timings = Timings {
            join_ms: t.join_ms,
            ws_ms: t.ws_ms,
            ice_gathering_ms: t.ice_gathering_ms,
            first_audio_ms: t.first_audio_ms,
            first_video_ms: t.first_video_ms,
            ice_restarts: t.ice_restarts,
            reconnects: t.reconnects,
        }
        .plausible();
        self.measurements
            .save_timings(room.id, user, &timings)
            .await?;
        if let Some(ms) = timings.join_ms {
            self.meter.joined(ms);
        }
        Ok(())
    }

    async fn report_quality(
        &self,
        user: Uuid,
        room_code: &str,
        s: QosSample,
    ) -> Result<(), DomainError> {
        let room = self.open(room_code).await?;
        let sample = Sample {
            rtt_ms: s.rtt_ms,
            loss_pct: s.loss_pct,
            up_kbps: s.up_kbps,
            down_kbps: s.down_kbps,
            jitter_ms: s.jitter_ms,
            score: s.score,
            freeze_ms: s.freeze_ms,
            concealment_pct: s.concealment_pct,
            frames_dropped: s.frames_dropped,
            nack: s.nack,
            pli: s.pli,
            fir: s.fir,
            turn_relay: s.turn_relay,
            candidate_pair: s.candidate_pair,
            limited_by: s.limited_by,
        }
        .plausible();
        self.measurements
            .save_sample(room.id, user, &sample)
            .await?;
        self.meter.sampled(sample.score);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::conferencing::{
        room::{Attached, Booking, Cursor, NewRoom},
        room_chat::Message,
    };
    use std::sync::Mutex;

    /// Uma sala; `open` diz se quem pede pode entrar.
    struct House {
        open: bool,
        log: Mutex<Vec<String>>,
    }

    impl House {
        fn note(&self, what: String) {
            self.log.lock().unwrap().push(what);
        }
    }

    #[async_trait::async_trait]
    impl RoomRepository for &House {
        async fn by_code(&self, code: &str) -> Result<Option<Room>, DomainError> {
            Ok((code == "abc").then(|| Room {
                id: Uuid::nil(),
                code: "abc".into(),
                name: "Sala".into(),
                owner_id: Uuid::nil(),
                topology: "sfu".into(),
                waiting_room: false,
                e2ee: false,
                format: "normal".into(),
                allow_guests: true,
                created_at: Default::default(),
            }))
        }
        async fn owned_by(
            &self,
            _: Uuid,
            _: Option<&Cursor>,
            _: i64,
        ) -> Result<Vec<Room>, DomainError> {
            unreachable!()
        }
        async fn create(&self, _: &NewRoom) -> Result<Room, DomainError> {
            unreachable!()
        }
        async fn set_allow_guests(&self, _: Uuid, _: bool) -> Result<Room, DomainError> {
            unreachable!()
        }
        async fn delete_if_bare(&self, _: &Room) -> Result<Attached, DomainError> {
            unreachable!()
        }
        async fn next_booking(&self, _: &str) -> Result<Option<Booking>, DomainError> {
            unreachable!()
        }
    }

    #[async_trait::async_trait]
    impl RoomDoor for &House {
        async fn ensure_open(&self, _: &Room) -> Result<(), DomainError> {
            match self.open {
                true => Ok(()),
                false => Err(DomainError::forbidden("permission_denied")),
            }
        }
    }

    #[async_trait::async_trait]
    impl ChatHistory for &House {
        async fn seen_by(&self, _: Uuid, _: Uuid) -> Result<Vec<Message>, DomainError> {
            self.note("chat".into());
            Ok(vec![])
        }
    }

    #[async_trait::async_trait]
    impl CallMeasurements for &House {
        async fn save_timings(&self, _: Uuid, _: Uuid, t: &Timings) -> Result<(), DomainError> {
            self.note(format!("timings {:?}", t.join_ms));
            Ok(())
        }
        async fn save_sample(&self, _: Uuid, _: Uuid, s: &Sample) -> Result<(), DomainError> {
            self.note(format!("sample {:?} {}", s.score, s.loss_pct));
            Ok(())
        }
    }

    impl CallMeter for &House {
        fn joined(&self, join_ms: i32) {
            self.note(format!("joined {join_ms}"));
        }
        fn sampled(&self, score: Option<i32>) {
            self.note(format!("sampled {score:?}"));
        }
    }

    type Service<'a> = RoomActivityService<&'a House, &'a House, &'a House, &'a House, &'a House>;

    fn service(house: &House) -> Service<'_> {
        RoomActivityService {
            rooms: house,
            door: house,
            chat: house,
            measurements: house,
            meter: house,
        }
    }

    fn house(open: bool) -> House {
        House {
            open,
            log: Mutex::default(),
        }
    }

    fn timings(join_ms: Option<i32>) -> TimingsReq {
        serde_json::from_value(serde_json::json!({ "join_ms": join_ms })).unwrap()
    }

    fn sample() -> QosSample {
        let raw = serde_json::json!({"loss_pct": 900.0, "up_kbps": -3, "score": 40_000});
        serde_json::from_value(raw).unwrap()
    }

    #[tokio::test]
    async fn who_may_not_enter_reads_nothing_and_writes_nothing() {
        let house = house(false);
        let s = service(&house);
        let who = Uuid::from_u128(1);
        assert!(s.chat(who, "abc").await.is_err());
        assert!(s
            .report_timings(who, "abc", timings(Some(1)))
            .await
            .is_err());
        assert!(s.report_quality(who, "abc", sample()).await.is_err());
        assert_eq!(s.chat(who, "xyz").await.err().unwrap().code, "not_found");
        assert!(house.log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn what_is_stored_and_counted_is_the_plausible_value() {
        let house = house(true);
        let s = service(&house);
        let who = Uuid::from_u128(1);
        let absurd = timings(Some(i32::MAX));
        s.report_timings(who, "abc", absurd).await.unwrap();
        s.report_timings(who, "abc", timings(None)).await.unwrap();
        s.report_quality(who, "abc", sample()).await.unwrap();
        assert_eq!(
            *house.log.lock().unwrap(),
            [
                "timings Some(600000)",
                "joined 600000",
                "timings None",
                "sample Some(100) 100",
                "sampled Some(100)",
            ]
        );
    }
}
