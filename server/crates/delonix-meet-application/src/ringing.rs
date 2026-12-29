//! Casos de uso do toque.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    conferencing::ringing::{
        is_call_kind, MissedCallEntry, RingCall, RingGate, RingRepository, Rung,
        MAX_INVITED_AT_ONCE,
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::ringing::{InviteReq, InviteResp, MissedCall, MissedCallsAck};
use std::collections::HashSet;
use uuid::Uuid;

pub struct RingService<R, G> {
    pub repository: R,
    pub gate: G,
}

fn view(c: MissedCallEntry) -> MissedCall {
    MissedCall {
        id: c.id,
        room_code: c.room_code,
        caller_id: c.caller_id,
        caller_name: c.caller_name,
        kind: c.kind,
        created_at: c.created_at,
    }
}

impl<R: RingRepository, G: RingGate> RingService<R, G> {
    /// Só se toca em colegas de alguma organização em comum: sem isto
    /// ligava-se a estranhos.
    pub async fn only_colleagues(
        &self,
        caller: Uuid,
        targets: impl IntoIterator<Item = Uuid>,
    ) -> HashSet<Uuid> {
        let colleagues = self.gate.colleagues(caller).await;
        let targets = targets.into_iter();
        targets
            .filter(|u| *u != caller && colleagues.contains(u))
            .collect()
    }

    /// Os convidados que faltam na sala: nem quem já lá está, nem quem recusou,
    /// nem o anfitrião.
    pub async fn invitees_to_ring(
        &self,
        meeting: Uuid,
        owner: Uuid,
        room_code: &str,
    ) -> HashSet<Uuid> {
        let room = self.repository.room_id(room_code).await.ok().flatten();
        let already_in = room.map(|r| self.gate.in_room(r)).unwrap_or_default();
        let invitees = self.repository.invitees(meeting).await.unwrap_or_default();
        let missing = invitees.into_iter();
        missing
            .filter(|u| !already_in.contains(u) && *u != owner)
            .collect()
    }

    /// Regista a chamada e toca. Quem tem uma ligação aberta recebe-a; os
    /// outros ficam com chamada perdida, mesmo avisados pelo browser: receber
    /// não é atender.
    pub async fn ring(&self, call: &RingCall, targets: HashSet<Uuid>) -> Rung {
        self.gate
            .register(&call.room_code, call.caller, targets.clone());
        let (mut rung, mut unreached) = (Rung::default(), Vec::new());
        for user in targets.into_iter().filter(|u| *u != call.caller) {
            match self.gate.ring_connected(user, call).await {
                true => rung.ringing.push(user),
                false => unreached.push(user),
            }
        }
        // Um aviso ACEITE por um serviço de push conta como «a tocar»: é o que
        // o servidor pode saber.
        let pushed = self.gate.push(&unreached, &call.room_code).await;
        for user in unreached {
            match pushed.contains(&user) {
                true => rung.ringing.push(user),
                false => rung.offline.push(user),
            }
            let _ = self.repository.record_missed(user, call).await;
            self.gate.notify_missed(user, call).await;
        }
        rung
    }

    /// Chama colegas para uma sala em curso. Quem chega aqui já tem acesso à
    /// sala.
    pub async fn invite(
        &self,
        caller: Uuid,
        room_code: &str,
        req: InviteReq,
    ) -> Result<InviteResp, DomainError> {
        let invalid = |message| Err(DomainError::invalid("invalid_argument", message));
        let kind = req.kind.unwrap_or_else(|| "video".into());
        if !is_call_kind(&kind) {
            return invalid("kind must be 'video' or 'voice'");
        }
        if req.targets.is_empty() || req.targets.len() > MAX_INVITED_AT_ONCE {
            return invalid("targets must be 1–50 users");
        }
        let name = self.repository.username(caller).await?;
        let caller_name = name.ok_or_else(not_found)?;
        let targets = self.only_colleagues(caller, req.targets).await;
        if targets.is_empty() {
            return invalid("sem destinatários válidos");
        }
        let call = RingCall {
            room_code: room_code.into(),
            kind,
            caller,
            title: format!("Convite de {caller_name} para a reunião"),
            caller_name,
        };
        let rung = self.ring(&call, targets).await;
        Ok(InviteResp {
            ringing: rung.ringing,
            offline: rung.offline,
        })
    }

    /// Toca aos convidados das reuniões que começam no próximo minuto.
    pub async fn ring_upcoming(&self) {
        for meeting in self.repository.starting().await.unwrap_or_default() {
            let targets = self
                .invitees_to_ring(meeting.id, meeting.owner_id, &meeting.room_code)
                .await;
            if targets.is_empty() {
                continue;
            }
            self.gate.notify_starting(&meeting, &targets).await;
            let id = meeting.id;
            let call = RingCall {
                room_code: meeting.room_code,
                kind: meeting.kind,
                caller: meeting.owner_id,
                caller_name: meeting.owner_name,
                title: meeting.title,
            };
            let rung = self.ring(&call, targets).await;
            tracing::info!(
                meeting = %id,
                ringing = rung.ringing.len(),
                offline = rung.offline.len(),
                "auto-ring de reunião agendada"
            );
        }
    }

    pub async fn missed(&self, user: Uuid) -> Result<Vec<MissedCall>, DomainError> {
        let calls = self.repository.missed(user).await?;
        Ok(calls.into_iter().map(view).collect())
    }

    pub async fn acknowledge(&self, user: Uuid) -> Result<MissedCallsAck, DomainError> {
        let updated = self.repository.acknowledge(user).await?;
        Ok(MissedCallsAck { updated })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::conferencing::ringing::StartingMeeting;
    use std::sync::Mutex;

    const HOST: Uuid = Uuid::from_u128(1);
    const ONLINE: Uuid = Uuid::from_u128(2);
    const PUSHED: Uuid = Uuid::from_u128(3);
    const AWAY: Uuid = Uuid::from_u128(4);
    const INSIDE: Uuid = Uuid::from_u128(5);
    const STRANGER: Uuid = Uuid::from_u128(9);
    const MEETING: Uuid = Uuid::from_u128(20);

    #[derive(Default)]
    struct House {
        registered: Mutex<Vec<HashSet<Uuid>>>,
        missed: Mutex<Vec<Uuid>>,
        told: Mutex<Vec<Uuid>>,
        announced: Mutex<usize>,
    }

    #[async_trait::async_trait]
    impl RingRepository for &House {
        async fn room_id(&self, _: &str) -> Result<Option<Uuid>, DomainError> {
            Ok(Some(MEETING))
        }
        async fn invitees(&self, _: Uuid) -> Result<Vec<Uuid>, DomainError> {
            Ok(vec![HOST, ONLINE, PUSHED, AWAY, INSIDE])
        }
        async fn starting(&self) -> Result<Vec<StartingMeeting>, DomainError> {
            Ok(vec![StartingMeeting {
                id: MEETING,
                title: "Direcção".into(),
                kind: "video".into(),
                room_code: "alfa-1".into(),
                owner_id: HOST,
                owner_name: "ana".into(),
            }])
        }
        async fn username(&self, user: Uuid) -> Result<Option<String>, DomainError> {
            Ok((user == HOST).then(|| "ana".into()))
        }
        async fn record_missed(&self, user: Uuid, _: &RingCall) -> Result<(), DomainError> {
            self.missed.lock().unwrap().push(user);
            Ok(())
        }
        async fn missed(&self, _: Uuid) -> Result<Vec<MissedCallEntry>, DomainError> {
            Ok(vec![])
        }
        async fn acknowledge(&self, _: Uuid) -> Result<u64, DomainError> {
            Ok(0)
        }
    }

    #[async_trait::async_trait]
    impl RingGate for &House {
        fn in_room(&self, _: Uuid) -> HashSet<Uuid> {
            [INSIDE].into()
        }
        async fn colleagues(&self, _: Uuid) -> HashSet<Uuid> {
            [HOST, ONLINE, PUSHED, AWAY, INSIDE].into()
        }
        fn register(&self, _: &str, _: Uuid, targets: HashSet<Uuid>) {
            self.registered.lock().unwrap().push(targets);
        }
        async fn ring_connected(&self, user: Uuid, _: &RingCall) -> bool {
            user == ONLINE
        }
        async fn push(&self, users: &[Uuid], _: &str) -> HashSet<Uuid> {
            assert!(!users.contains(&ONLINE), "já toca no ecrã");
            [PUSHED].into()
        }
        async fn notify_missed(&self, user: Uuid, _: &RingCall) {
            self.told.lock().unwrap().push(user);
        }
        async fn notify_starting(&self, _: &StartingMeeting, targets: &HashSet<Uuid>) {
            *self.announced.lock().unwrap() += targets.len();
        }
    }

    fn service(house: &House) -> RingService<&House, &House> {
        RingService {
            repository: house,
            gate: house,
        }
    }

    fn invite(targets: &[Uuid], kind: Option<&str>) -> InviteReq {
        InviteReq {
            targets: targets.to_vec(),
            kind: kind.map(Into::into),
        }
    }

    #[tokio::test]
    async fn a_meeting_wakes_only_who_is_missing() {
        let house = House::default();
        service(&house).ring_upcoming().await;
        let expected: HashSet<Uuid> = [ONLINE, PUSHED, AWAY].into();
        assert_eq!(*house.registered.lock().unwrap(), [expected]);
        assert_eq!(*house.announced.lock().unwrap(), 3);
    }

    #[tokio::test]
    async fn being_told_by_the_browser_still_counts_as_a_missed_call() {
        let house = House::default();
        let svc = service(&house);
        let req = invite(&[ONLINE, PUSHED, AWAY, HOST], None);
        let rung = svc.invite(HOST, "alfa-1", req).await.unwrap();
        assert_eq!(rung.offline, [AWAY]);
        let ringing: HashSet<Uuid> = rung.ringing.into_iter().collect();
        assert_eq!(ringing, [ONLINE, PUSHED].into());
        let missed: HashSet<Uuid> = house.missed.lock().unwrap().iter().copied().collect();
        assert_eq!(missed, [PUSHED, AWAY].into());
        assert_eq!(house.told.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_stranger_is_never_called() {
        let house = House::default();
        let svc = service(&house);
        for (req, message) in [
            (invite(&[STRANGER, HOST], None), "sem destinatários válidos"),
            (invite(&[], None), "targets must be 1–50 users"),
            (invite(&[AWAY; 51], None), "targets must be 1–50 users"),
            (
                invite(&[AWAY], Some("fax")),
                "kind must be 'video' or 'voice'",
            ),
        ] {
            let refused = svc.invite(HOST, "alfa-1", req).await.err().unwrap();
            assert_eq!(refused.message, message);
        }
        assert!(house.registered.lock().unwrap().is_empty());
        let mixed = svc.only_colleagues(HOST, [STRANGER, AWAY]).await;
        assert_eq!(mixed, [AWAY].into());
    }
}
