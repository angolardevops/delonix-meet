//! Casos de uso do acesso por telefone.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::dial_in::{
        estimate_cost, period_days, CallRecord, CallRecords, DialInNumber, DialInNumbers,
        DialInParticipant, DialInPeople, DialInRoom, DialInRooms, MediaBackend, NewCallRecord,
        NewDialInRoom, NewNumber, NumberChoice, PIN_ATTEMPTS,
    },
};
use delonix_meet_facade::{
    dial_in::{
        BillingSummary, CreateDidReq, CreateVoiceRoomReq, DialIn, VoiceCdr, VoiceDid,
        VoiceParticipant, VoiceRoom, VoiceRoomResp,
    },
    Caller,
};
use uuid::Uuid;

pub struct DialInService<R, P> {
    pub repo: R,
    pub people: P,
    /// O preço por minuto de uma chamada recebida.
    pub inbound_tariff: f64,
}

/// O que a camada de media conta no fim de uma chamada.
#[derive(Debug, Clone)]
pub struct EndedCall {
    pub voice_room_id: Uuid,
    pub direction: String,
    pub caller_number: String,
    pub did_e164: String,
    pub duration_secs: i64,
}

fn room_dto(d: DialInRoom) -> VoiceRoom {
    VoiceRoom {
        id: d.id,
        org_id: d.org_id,
        room_code: d.room_code,
        pin: d.pin,
        did_id: d.did_id,
        media_backend: d.media_backend,
        status: d.status,
        created_at: d.created_at,
    }
}

fn participant_dto(d: DialInParticipant) -> VoiceParticipant {
    VoiceParticipant {
        id: d.id,
        channel: d.channel,
        caller_number: d.caller_number,
        joined_at: d.joined_at,
        left_at: d.left_at,
    }
}

fn number_dto(d: DialInNumber) -> VoiceDid {
    VoiceDid {
        id: d.id,
        org_id: d.org_id,
        e164: d.e164,
        market: d.market,
        model: d.model,
        provider: d.provider,
        active: d.active,
        created_at: d.created_at,
        extension_id: d.extension_id,
    }
}

fn record_dto(c: CallRecord) -> VoiceCdr {
    VoiceCdr {
        id: c.id,
        direction: c.direction,
        caller_number: c.caller_number,
        did_e164: c.did_e164,
        duration_secs: c.duration_secs,
        cost_estimate: c.cost_estimate,
        started_at: c.started_at,
        ended_at: c.ended_at,
    }
}

impl<R, P> DialInService<R, P>
where
    R: DialInRooms + DialInNumbers + CallRecords,
    P: DialInPeople,
{
    /// A sala de conferência `room_code` é da organização `org_id`: o DONO da sala
    /// é membro ACTIVO dela.
    ///
    /// Sem isto, o admin de uma org ligava um DID+PIN seu ao código da sala de
    /// OUTRA org, e o IVR (HTTP e gRPC partilham `validate_pin`) punha chamadores
    /// PSTN dentro dessa reunião (R140). Regra escolhida por ser a mais restritiva
    /// das que o `rooms::room_access` conhece: «colega do dono». O convite na
    /// agenda e o co-anfitrião NÃO contam — dão acesso a uma pessoa, não fazem da
    /// sala um recurso da org. Inexistente e alheia dão a mesma resposta.
    async fn ensure_room_in_org(&self, org: Uuid, code: &str) -> Result<(), DomainError> {
        let unknown = || DomainError::not_found("voice.room_not_found");
        let owner = self.repo.conference_owner(code).await?;
        let owner = owner.ok_or_else(unknown)?;
        match self.people.is_member(org, owner).await? {
            true => Ok(()),
            false => Err(unknown()),
        }
    }

    /// Regista uma chamada terminada; devolve o registo e o custo estimado.
    pub async fn record_call(&self, call: &EndedCall) -> Result<(Uuid, f64), DomainError> {
        let org = self.repo.org_of_room(call.voice_room_id).await?;
        let new = NewCallRecord {
            org_id: org.ok_or_else(not_found)?,
            voice_room_id: call.voice_room_id,
            direction: call.direction.clone(),
            caller_number: call.caller_number.trim().into(),
            did_e164: call.did_e164.trim().into(),
            duration_secs: call.duration_secs as i32,
            cost_estimate: estimate_cost(call.duration_secs, self.inbound_tariff),
        };
        Ok((CallRecords::add(&self.repo, &new).await?, new.cost_estimate))
    }
}

impl<R, P> DialIn for DialInService<R, P>
where
    R: DialInRooms + DialInNumbers + CallRecords,
    P: DialInPeople,
{
    async fn open_room(
        &self,
        caller: &Caller,
        req: CreateVoiceRoomReq,
    ) -> Result<VoiceRoomResp, DomainError> {
        let org = caller.org_id();
        let code = req.room_code.trim().to_lowercase();
        if code.is_empty() {
            let message = "room_code em falta";
            return Err(DomainError::invalid("invalid_argument", message));
        }
        self.ensure_room_in_org(org, &code).await?;
        let settings = self.repo.settings(org).await?;
        let choice = match (req.did_id, settings.number_model.as_str()) {
            (Some(id), _) => NumberChoice::Chosen(id),
            (None, "dedicated") => NumberChoice::Dedicated,
            (None, _) => NumberChoice::Shared,
        };
        let number = self.repo.free_number(org, choice).await?.ok_or_else(|| {
            let message = "sem DID disponível para dial-in nesta organização";
            DomainError::conflict("conflict", message)
        })?;
        for _ in 0..PIN_ATTEMPTS {
            let new = NewDialInRoom {
                org_id: org,
                room_code: code.clone(),
                pin: self.people.new_pin(),
                number_id: number.id,
                media_backend: MediaBackend::parse(&settings.media_backend).as_str(),
                created_by: caller.user_id(),
            };
            if let Some(room) = self.repo.open(&new).await? {
                return Ok(VoiceRoomResp {
                    id: room.id,
                    room_code: room.room_code,
                    pin: room.pin,
                    dial_in_number: Some(number.e164),
                    media_backend: room.media_backend,
                });
            }
        }
        Err(DomainError::internal("não foi possível gerar PIN"))
    }

    async fn room(&self, caller: &Caller, id: Uuid) -> Result<VoiceRoom, DomainError> {
        let room = self.repo.room(caller.org_id(), id).await?;
        room.map(room_dto).ok_or_else(not_found)
    }

    async fn participants(
        &self,
        caller: &Caller,
        id: Uuid,
    ) -> Result<Vec<VoiceParticipant>, DomainError> {
        let room = self.repo.room(caller.org_id(), id).await?;
        let all = self.repo.participants(room.ok_or_else(not_found)?.id);
        Ok(all.await?.into_iter().map(participant_dto).collect())
    }

    async fn close_room(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError> {
        let (org, user) = (caller.org_id(), caller.user_id());
        let room = self.repo.room(org, id).await?.ok_or_else(not_found)?;
        room.ensure_may_close(user, self.people.is_admin(org, user).await?)?;
        self.repo.close(id).await
    }

    async fn add_number(
        &self,
        caller: &Caller,
        req: CreateDidReq,
    ) -> Result<VoiceDid, DomainError> {
        let new = NewNumber::plan(
            caller.org_id(),
            &req.e164,
            &req.market,
            &req.model,
            &req.provider,
            req.org_scoped,
        )?;
        // O pool partilhado serve o dial-in de TODAS as organizações: um número
        // lá posto por um inquilino passava a atender chamadas de outros. Só a
        // plataforma o gere (R141).
        if new.org_id.is_none() && !self.people.runs_the_platform(caller.user_id()) {
            let code = "voice.shared_did_requires_platform_admin";
            return Err(DomainError::forbidden(code));
        }
        let added = DialInNumbers::add(&self.repo, &new).await?;
        added
            .map(number_dto)
            .ok_or_else(|| DomainError::conflict("conflict", "esse número já existe no inventário"))
    }

    async fn numbers(&self, caller: &Caller) -> Result<Vec<VoiceDid>, DomainError> {
        let all = self.repo.visible_to(caller.org_id()).await?;
        Ok(all.into_iter().map(number_dto).collect())
    }

    async fn call_records(&self, caller: &Caller) -> Result<Vec<VoiceCdr>, DomainError> {
        let all = self.repo.latest(caller.org_id()).await?;
        Ok(all.into_iter().map(record_dto).collect())
    }

    async fn billing(
        &self,
        caller: &Caller,
        period: String,
    ) -> Result<BillingSummary, DomainError> {
        let days = period_days(&period);
        let totals = self.repo.totals(caller.org_id(), days).await?;
        Ok(BillingSummary {
            period,
            calls: totals.calls,
            total_minutes: totals.minutes,
            total_cost: totals.cost,
            currency_note: "custo estimado à tarifa VOICE_TARIFF_INBOUND; billing recalcula".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;
    use delonix_meet_core::ErrorKind;
    use delonix_meet_domain::telephony::dial_in::{CallTotals, DialInSettings};
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const ANA: Uuid = Uuid::from_u128(7);
    const RUI: Uuid = Uuid::from_u128(8);
    const BOSS: Uuid = Uuid::from_u128(9);
    const STRANGER: Uuid = Uuid::from_u128(66);
    const NUMBER: Uuid = Uuid::from_u128(5);

    /// Uma central com um número e os PIN que já estão a uso.
    #[derive(Default)]
    struct Switchboard {
        taken: Vec<&'static str>,
        draws: Mutex<Vec<&'static str>>,
        rooms: Mutex<Vec<DialInRoom>>,
        numbers: Mutex<Vec<NewNumber>>,
        calls: Mutex<Vec<NewCallRecord>>,
        asked: Mutex<Vec<NumberChoice>>,
        dedicated: bool,
    }

    fn number(new: &NewNumber) -> DialInNumber {
        DialInNumber {
            id: NUMBER,
            org_id: new.org_id,
            e164: new.e164.clone(),
            market: new.market.clone(),
            model: new.model.into(),
            provider: new.provider.clone(),
            active: true,
            created_at: DateTime::UNIX_EPOCH,
            extension_id: None,
        }
    }

    #[async_trait::async_trait]
    impl DialInRooms for &Switchboard {
        async fn conference_owner(&self, code: &str) -> Result<Option<Uuid>, DomainError> {
            Ok(match code {
                "da-casa" => Some(ANA),
                "de-fora" => Some(STRANGER),
                _ => None,
            })
        }
        async fn settings(&self, _: Uuid) -> Result<DialInSettings, DomainError> {
            Ok(DialInSettings {
                media_backend: "outro".into(),
                number_model: if self.dedicated {
                    "dedicated"
                } else {
                    "shared"
                }
                .into(),
            })
        }
        async fn free_number(
            &self,
            org: Uuid,
            choice: NumberChoice,
        ) -> Result<Option<DialInNumber>, DomainError> {
            self.asked.lock().unwrap().push(choice);
            let new = NewNumber::plan(org, "+244222000111", "AO", "shared", "", None)?;
            Ok((choice != NumberChoice::Dedicated).then(|| number(&new)))
        }
        async fn open(&self, new: &NewDialInRoom) -> Result<Option<DialInRoom>, DomainError> {
            if self.taken.contains(&new.pin.as_str()) {
                return Ok(None);
            }
            let room = DialInRoom {
                id: Uuid::from_u128(3),
                org_id: new.org_id,
                room_code: new.room_code.clone(),
                pin: new.pin.clone(),
                did_id: Some(new.number_id),
                media_backend: new.media_backend.into(),
                status: "active".into(),
                created_at: DateTime::UNIX_EPOCH,
                created_by: new.created_by,
            };
            self.rooms.lock().unwrap().push(room.clone());
            Ok(Some(room))
        }
        async fn room(&self, org: Uuid, id: Uuid) -> Result<Option<DialInRoom>, DomainError> {
            let rooms = self.rooms.lock().unwrap();
            let mine = rooms.iter().find(|r| r.org_id == org && r.id == id);
            Ok(mine.cloned())
        }
        async fn participants(&self, _: Uuid) -> Result<Vec<DialInParticipant>, DomainError> {
            Ok(vec![])
        }
        async fn close(&self, id: Uuid) -> Result<(), DomainError> {
            self.rooms.lock().unwrap().retain(|r| r.id != id);
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl DialInNumbers for &Switchboard {
        async fn add(&self, new: &NewNumber) -> Result<Option<DialInNumber>, DomainError> {
            let mut numbers = self.numbers.lock().unwrap();
            if numbers.iter().any(|n| n.e164 == new.e164) {
                return Ok(None);
            }
            numbers.push(new.clone());
            Ok(Some(number(new)))
        }
        async fn visible_to(&self, _: Uuid) -> Result<Vec<DialInNumber>, DomainError> {
            Ok(vec![])
        }
    }

    #[async_trait::async_trait]
    impl CallRecords for &Switchboard {
        async fn latest(&self, _: Uuid) -> Result<Vec<CallRecord>, DomainError> {
            Ok(vec![])
        }
        async fn totals(&self, _: Uuid, _: i32) -> Result<CallTotals, DomainError> {
            Ok(CallTotals::default())
        }
        async fn org_of_room(&self, id: Uuid) -> Result<Option<Uuid>, DomainError> {
            Ok((id == Uuid::from_u128(3)).then_some(ORG))
        }
        async fn add(&self, new: &NewCallRecord) -> Result<Uuid, DomainError> {
            self.calls.lock().unwrap().push(new.clone());
            Ok(Uuid::from_u128(4))
        }
    }

    #[async_trait::async_trait]
    impl DialInPeople for &Switchboard {
        async fn is_member(&self, _: Uuid, user: Uuid) -> Result<bool, DomainError> {
            Ok(user != STRANGER)
        }
        async fn is_admin(&self, _: Uuid, user: Uuid) -> Result<bool, DomainError> {
            Ok(user == BOSS)
        }
        fn runs_the_platform(&self, user: Uuid) -> bool {
            user == ANA
        }
        fn new_pin(&self) -> String {
            let drawn = self.draws.lock().unwrap().pop();
            drawn.unwrap_or("482913").into()
        }
    }

    fn service(board: &Switchboard) -> DialInService<&Switchboard, &Switchboard> {
        DialInService {
            repo: board,
            people: board,
            inbound_tariff: 10.0,
        }
    }

    fn caller(user: Uuid) -> Caller {
        Caller::verified(user, ORG)
    }

    fn wanting(code: &str, did_id: Option<Uuid>) -> CreateVoiceRoomReq {
        CreateVoiceRoomReq {
            room_code: code.into(),
            did_id,
        }
    }

    #[tokio::test]
    async fn only_a_room_of_the_house_gets_a_phone_number() {
        let board = Switchboard::default();
        let svc = service(&board);
        let ana = caller(ANA);
        for code in ["de-fora", "nenhuma"] {
            let refused = svc.open_room(&ana, wanting(code, None)).await;
            assert_eq!(refused.err().unwrap().code, "voice.room_not_found");
        }
        let blank = svc.open_room(&ana, wanting("  ", None)).await;
        assert_eq!(blank.err().unwrap().kind, ErrorKind::InvalidArgument);
        let open = svc.open_room(&ana, wanting(" DA-Casa ", None)).await;
        let open = open.ok().unwrap();
        assert_eq!(open.dial_in_number.as_deref(), Some("+244222000111"));
        assert_eq!(open.media_backend, "freeswitch");
        assert_eq!(*board.asked.lock().unwrap(), [NumberChoice::Shared]);
    }

    #[tokio::test]
    async fn a_pin_in_use_is_drawn_again_but_not_forever() {
        let board = Switchboard {
            taken: vec!["111222"],
            draws: Mutex::new(vec!["111222"; 7]),
            ..Switchboard::default()
        };
        let svc = service(&board);
        let ana = caller(ANA);
        let open = svc.open_room(&ana, wanting("da-casa", Some(NUMBER))).await;
        assert_eq!(open.ok().unwrap().pin, "482913");
        *board.draws.lock().unwrap() = vec!["111222"; 8];
        let tired = svc.open_room(&ana, wanting("da-casa", None)).await;
        assert_eq!(tired.err().unwrap().kind, ErrorKind::Internal);
    }

    #[tokio::test]
    async fn a_company_with_its_own_numbers_never_uses_the_shared_ones() {
        let board = Switchboard {
            dedicated: true,
            ..Switchboard::default()
        };
        let ana = caller(ANA);
        let svc = service(&board);
        let none = svc.open_room(&ana, wanting("da-casa", None)).await;
        assert_eq!(none.err().unwrap().code, "conflict");
    }

    #[tokio::test]
    async fn only_who_opened_it_or_an_admin_hangs_everyone_up() {
        let board = Switchboard::default();
        let svc = service(&board);
        for (who, may) in [(RUI, false), (BOSS, true), (ANA, true)] {
            let ana = caller(ANA);
            let room = svc.open_room(&ana, wanting("da-casa", None)).await;
            let id = room.ok().unwrap().id;
            let who = caller(who);
            assert_eq!(svc.close_room(&who, id).await.is_ok(), may);
            board.rooms.lock().unwrap().clear();
        }
        let ana = caller(ANA);
        let gone = svc.close_room(&ana, Uuid::nil()).await;
        assert_eq!(gone.unwrap_err().kind, ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn a_shared_number_is_the_platforms_to_add() {
        let board = Switchboard::default();
        let svc = service(&board);
        let req = |org_scoped| CreateDidReq {
            e164: "+244222000111".into(),
            market: "AO".into(),
            model: "shared".into(),
            provider: String::new(),
            org_scoped,
        };
        let (boss, ana) = (caller(BOSS), caller(ANA));
        let refused = svc.add_number(&boss, req(None)).await.err().unwrap();
        assert_eq!(refused.code, "voice.shared_did_requires_platform_admin");
        assert!(board.numbers.lock().unwrap().is_empty());
        let own = svc.add_number(&boss, req(Some(true))).await;
        assert_eq!(own.ok().unwrap().org_id, Some(ORG));
        let twice = svc.add_number(&ana, req(None)).await.err().unwrap();
        assert_eq!(twice.code, "conflict");
    }

    #[tokio::test]
    async fn a_call_is_charged_by_the_started_minute() {
        let board = Switchboard::default();
        let svc = service(&board);
        let mut call = EndedCall {
            voice_room_id: Uuid::from_u128(3),
            direction: "inbound".into(),
            caller_number: " +244923000111 ".into(),
            did_e164: "+244222000111".into(),
            duration_secs: 61,
        };
        assert_eq!(svc.record_call(&call).await.unwrap().1, 20.0);
        assert_eq!(
            board.calls.lock().unwrap()[0].caller_number,
            "+244923000111"
        );
        call.voice_room_id = Uuid::nil();
        let lost = svc.record_call(&call).await.unwrap_err();
        assert_eq!(lost.kind, ErrorKind::NotFound);
    }
}
