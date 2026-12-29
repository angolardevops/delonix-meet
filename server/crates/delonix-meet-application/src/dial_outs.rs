//! Casos de uso das chamadas que uma sala faz sair.
//!
//! Quem chega aqui já gere a sala. O estado escreve-o este serviço a partir dos
//! eventos da chamada, nunca o navegador.

use crate::telephony_sip::plane_error;
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError, ErrorKind,
};
use delonix_meet_domain::{
    conferencing::{
        channels::{status_from_hangup_cause, DialOutStatus},
        dial_outs::{
            DialOut, DialOutCursor, DialOutGate, DialOutRepository, NewDialOut, Transition,
            MAX_LIVE_PER_ROOM,
        },
    },
    identity::own_account::not_found,
    telephony::ports::CallEvent,
};
use delonix_meet_facade::dial_outs::{DialOutPage, DialOutView};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct DialOutService<R, G, A> {
    pub calls: R,
    pub gate: G,
    pub audit: A,
}

/// A sala de onde se liga.
#[derive(Debug, Clone)]
pub struct DialRoom {
    pub id: Uuid,
    pub code: String,
    pub e2ee: bool,
}

/// Uma chamada aceite, por originar.
#[derive(Debug, Clone)]
pub struct PlacedCall {
    pub id: Uuid,
    pub call_id: Uuid,
    pub org_id: Uuid,
    pub extension_id: Uuid,
    pub extension: String,
    pub sip_username: String,
    pub sip_domain: String,
}

fn view(d: DialOut) -> DialOutView {
    DialOutView {
        id: d.id,
        room_code: d.room_code,
        extension_id: d.extension_id,
        extension: d.extension,
        display_name: d.display_name,
        status: d.status,
        failure_code: d.failure_code,
        created_at: d.created_at,
        answered_at: d.answered_at,
        ended_at: d.ended_at,
        billsec: d.billsec,
    }
}

fn exhausted(code: &'static str, message: String) -> DomainError {
    DomainError::new(ErrorKind::ResourceExhausted, code, message)
}

impl<R: DialOutRepository, G: DialOutGate, A: AuditSink> DialOutService<R, G, A> {
    /// O alvo é o id: nem o número nem o nome entram numa auditoria imutável.
    async fn record(&self, org: Uuid, user: Uuid, operation: &str, id: Uuid) {
        let entry = AuditEntry::new(user.to_string(), operation, id.to_string())
            .in_tenant(Some(org.to_string()))
            .with_detail("summary", id.to_string())
            .redacted();
        let _ = self.audit.record(&entry).await;
    }

    async fn ensure_room_takes_phones(&self, room: &DialRoom) -> Result<(), DomainError> {
        if room.e2ee {
            return Err(DomainError::precondition(
                "dial_out.room_e2ee",
                "uma sala cifrada de ponta a ponta não aceita um telefone: a ponte não decifra",
            ));
        }
        // Quem atende entra na sala com o microfone aberto, sem aviso: numa sala
        // a gravar seria uma gravação sem consentimento. Até haver o aviso ao
        // chamado (D3), recusa-se.
        if self.gate.is_recording(room.id).await {
            return Err(DomainError::precondition(
                "dial_out.room_recording",
                "a sala está a gravar e o chamado não seria avisado: pára a gravação para ligar a um ramal",
            ));
        }
        self.gate.ready()
    }

    async fn ensure_capacity(&self, room: Uuid, org: Uuid) -> Result<(), DomainError> {
        self.calls.finish_stale(Some(room)).await?;
        if self.calls.live(room).await? >= MAX_LIVE_PER_ROOM {
            let message = format!("já há {MAX_LIVE_PER_ROOM} chamadas a sair desta sala");
            return Err(exhausted("dial_out.too_many", message));
        }
        self.gate.count_call(org).map_err(|secs| {
            let message = format!("demasiadas chamadas desta organização; tenta daqui a {secs} s");
            exhausted("dial_out.rate_limited", message)
        })
    }

    /// Aceita uma chamada a um ramal; quem chama é que a origina.
    pub async fn place(
        &self,
        room: &DialRoom,
        user: Uuid,
        extension_id: Uuid,
    ) -> Result<PlacedCall, DomainError> {
        self.ensure_room_takes_phones(room).await?;
        // Um ramal de outra organização, ou onde quem pede não está, é um «não
        // encontrado» — nunca se confirma que existe.
        let target = self.calls.target(extension_id).await?;
        let target = target.ok_or_else(not_found)?;
        self.gate.may_dial(target.org_id, user).await?;
        if !target.active {
            return Err(DomainError::precondition(
                "dial_out.extension_inactive",
                "este ramal está desactivado",
            ));
        }
        self.ensure_capacity(room.id, target.org_id).await?;
        let call = PlacedCall {
            id: Uuid::new_v4(),
            call_id: Uuid::new_v4(),
            org_id: target.org_id,
            extension_id,
            sip_domain: self.gate.sip_domain(target.org_id).await?,
            extension: target.extension,
            sip_username: target.sip_username,
        };
        let new = NewDialOut {
            id: call.id,
            org_id: call.org_id,
            room_id: room.id,
            room_code: room.code.clone(),
            extension_id,
            extension: call.extension.clone(),
            call_id: call.call_id,
            requested_by: user,
        };
        if !self.calls.insert(&new).await? {
            return Err(DomainError::conflict(
                "dial_out.already_active",
                "este ramal já está a ser chamado a partir desta sala",
            ));
        }
        self.record(call.org_id, user, "room.dial_out.requested", call.id)
            .await;
        Ok(call)
    }

    pub async fn one(&self, room: Uuid, id: Uuid) -> Result<DialOutView, DomainError> {
        let found = self.calls.one(room, id).await?;
        found.map(view).ok_or_else(not_found)
    }

    pub async fn list(&self, room: Uuid, page: PageRequest) -> Result<DialOutPage, DomainError> {
        self.calls.finish_stale(Some(room)).await?;
        let size = page.size();
        let after: Option<DialOutCursor> = page.cursor()?;
        let rows = self.calls.page(room, after, i64::from(size) + 1).await?;
        let page = Page::from_overfetch(rows, size, |d| DialOutCursor {
            at: d.created_at,
            id: d.id,
        });
        Ok(DialOutPage {
            items: page.items.into_iter().map(view).collect(),
            next_page_token: page.next_page_token,
        })
    }

    /// Cancela enquanto toca, ou desliga em chamada. Um pedido já terminado
    /// devolve-se como está.
    pub async fn hangup(
        &self,
        room: Uuid,
        user: Uuid,
        id: Uuid,
        media_ready: bool,
    ) -> Result<DialOutView, DomainError> {
        let live = self.calls.in_room(room, id).await?.ok_or_else(not_found)?;
        if live.status.is_final() {
            return self.one(room, id).await;
        }
        if !media_ready {
            return Err(DomainError::precondition(
                "dial_out.not_configured",
                "sem servidor de media (TELEPHONY_ESL_ADDR)",
            ));
        }
        // Ainda a tocar: fica `cancelled` já (um `ORIGINATOR_CANCEL` tardio é
        // ignorado por já ser final). Em chamada, quem fecha é o evento de fim.
        if live.status.cancellable() {
            let cancelled = Transition::to(DialOutStatus::Cancelled);
            self.calls.apply(id, &cancelled).await?;
        }
        if let Some(call_id) = live.call_id {
            if let Some(Err(e)) = self.gate.drop_leg(call_id).await {
                return Err(plane_error(e));
            }
        }
        self.record(live.org_id, user, "room.dial_out.hangup", id)
            .await;
        self.one(room, id).await
    }

    /// Grava o que um evento da chamada quer dizer.
    pub async fn on_event(&self, call: &PlacedCall, event: &CallEvent) -> Result<(), DomainError> {
        let (change, alive) = match event {
            CallEvent::AttemptFailed { .. } => return Ok(()),
            CallEvent::Dialing { .. } => (Transition::to(DialOutStatus::Dialing), true),
            CallEvent::Ringing { .. } => (Transition::to(DialOutStatus::Ringing), true),
            CallEvent::Answered { .. } => (Transition::to(DialOutStatus::InCall), true),
            CallEvent::Ended {
                answered,
                cause,
                billsec,
            } => {
                let to = status_from_hangup_cause(cause, *answered);
                let change = Transition {
                    to,
                    // A causa só interessa a quem não chegou a atender e falhou.
                    failure_code: (to == DialOutStatus::Failed).then(|| cause.clone()),
                    billsec: *billsec,
                };
                (change, false)
            }
        };
        let changed = self.calls.apply(call.id, &change).await?;
        // O anfitrião cancelou antes de o canal existir: o desligar do
        // cancelamento não apanhou nada e o ramal tocou na mesma. Um sinal de
        // vida de uma linha já `cancelled` desliga-o agora (e, se atendeu, a
        // perna sai da sala).
        let cancelled = Some(DialOutStatus::Cancelled);
        if alive && !changed && self.calls.status(call.id).await? == cancelled {
            if let Some(Err(e)) = self.gate.drop_leg(call.call_id).await {
                tracing::warn!(dial_out = %call.id, "não consegui desligar uma perna cancelada: {e}");
            }
        }
        Ok(())
    }

    /// A chamada acabou sem um evento que o dissesse: a linha não pode ficar
    /// viva, a bloquear o ramal e a contar para o limite.
    pub async fn give_up(&self, call: &PlacedCall, code: &str) {
        let _ = self.calls.apply(call.id, &Transition::failed(code)).await;
    }

    /// `false` se foi cancelada antes de arrancar: nem se origina.
    pub async fn start(&self, call: &PlacedCall) -> bool {
        let dialing = Transition::to(DialOutStatus::Dialing);
        self.calls.apply(call.id, &dialing).await.unwrap_or(false)
    }

    /// Ainda se espera que alguém atenda. Na dúvida, sim.
    pub async fn still_dialing(&self, call: &PlacedCall) -> bool {
        match self.calls.status(call.id).await {
            Ok(status) => status == Some(DialOutStatus::Dialing),
            Err(_) => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;
    use delonix_meet_domain::{
        conferencing::dial_outs::{DialTarget, LiveDialOut},
        telephony::ports::PortError,
    };
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const ROOM: Uuid = Uuid::from_u128(2);
    const ANA: Uuid = Uuid::from_u128(7);
    const EXT: Uuid = Uuid::from_u128(5);
    const OFF: Uuid = Uuid::from_u128(6);

    #[derive(Default)]
    struct Desk {
        rows: Mutex<Vec<(NewDialOut, DialOutStatus, Option<String>)>>,
        hung: Mutex<Vec<Uuid>>,
        recording: bool,
        busy: i64,
        waiting: Option<u64>,
    }

    fn entity((new, status, code): &(NewDialOut, DialOutStatus, Option<String>)) -> DialOut {
        DialOut {
            id: new.id,
            room_code: new.room_code.clone(),
            extension_id: Some(new.extension_id),
            extension: Some(new.extension.clone()),
            display_name: None,
            status: status.as_str().into(),
            failure_code: code.clone(),
            created_at: DateTime::UNIX_EPOCH,
            answered_at: None,
            ended_at: None,
            billsec: None,
        }
    }

    #[async_trait::async_trait]
    impl DialOutRepository for &Desk {
        async fn target(&self, id: Uuid) -> Result<Option<DialTarget>, DomainError> {
            Ok([EXT, OFF].contains(&id).then(|| DialTarget {
                org_id: ORG,
                sip_username: "alfa-1001".into(),
                extension: "1001".into(),
                active: id == EXT,
            }))
        }
        async fn finish_stale(&self, _: Option<Uuid>) -> Result<u64, DomainError> {
            Ok(0)
        }
        async fn live(&self, _: Uuid) -> Result<i64, DomainError> {
            Ok(self.busy)
        }
        async fn insert(&self, new: &NewDialOut) -> Result<bool, DomainError> {
            let mut rows = self.rows.lock().unwrap();
            let same = |r: &&(NewDialOut, DialOutStatus, _)| {
                r.0.extension_id == new.extension_id && !r.1.is_final()
            };
            if rows.iter().find(same).is_some() {
                return Ok(false);
            }
            rows.push((new.clone(), DialOutStatus::Queued, None));
            Ok(true)
        }
        async fn apply(&self, id: Uuid, change: &Transition) -> Result<bool, DomainError> {
            let mut rows = self.rows.lock().unwrap();
            let row = rows.iter_mut().find(|r| r.0.id == id).unwrap();
            let may = change.from().contains(&row.1.as_str());
            if may {
                row.1 = change.to;
                row.2 = change.failure_code.clone();
            }
            Ok(may)
        }
        async fn status(&self, id: Uuid) -> Result<Option<DialOutStatus>, DomainError> {
            let rows = self.rows.lock().unwrap();
            Ok(rows.iter().find(|r| r.0.id == id).map(|r| r.1))
        }
        async fn in_room(&self, room: Uuid, id: Uuid) -> Result<Option<LiveDialOut>, DomainError> {
            let rows = self.rows.lock().unwrap();
            let mine = rows.iter().find(|r| r.0.id == id && r.0.room_id == room);
            Ok(mine.map(|r| LiveDialOut {
                status: r.1,
                call_id: Some(r.0.call_id),
                org_id: r.0.org_id,
            }))
        }
        async fn one(&self, _: Uuid, id: Uuid) -> Result<Option<DialOut>, DomainError> {
            let rows = self.rows.lock().unwrap();
            Ok(rows.iter().find(|r| r.0.id == id).map(entity))
        }
        async fn page(
            &self,
            _: Uuid,
            _: Option<DialOutCursor>,
            _: i64,
        ) -> Result<Vec<DialOut>, DomainError> {
            Ok(self.rows.lock().unwrap().iter().map(entity).collect())
        }
        async fn callee(
            &self,
            _: Uuid,
            _: &str,
        ) -> Result<Option<(String, Option<Uuid>)>, DomainError> {
            Ok(None)
        }
    }

    #[async_trait::async_trait]
    impl DialOutGate for &Desk {
        async fn is_recording(&self, _: Uuid) -> bool {
            self.recording
        }
        fn ready(&self) -> Result<(), DomainError> {
            Ok(())
        }
        async fn may_dial(&self, _: Uuid, user: Uuid) -> Result<(), DomainError> {
            match user == ANA {
                true => Ok(()),
                false => Err(DomainError::forbidden("authz.missing_capability")),
            }
        }
        fn count_call(&self, _: Uuid) -> Result<(), u64> {
            self.waiting.map_or(Ok(()), Err)
        }
        async fn sip_domain(&self, _: Uuid) -> Result<String, DomainError> {
            Ok("alfa.voz.ao".into())
        }
        async fn drop_leg(&self, call_id: Uuid) -> Option<Result<(), PortError>> {
            self.hung.lock().unwrap().push(call_id);
            Some(Ok(()))
        }
    }

    type Service<'a> = DialOutService<&'a Desk, &'a Desk, RecordingAuditSink>;

    fn service(desk: &Desk) -> Service<'_> {
        DialOutService {
            calls: desk,
            gate: desk,
            audit: RecordingAuditSink::default(),
        }
    }

    fn room(e2ee: bool) -> DialRoom {
        DialRoom {
            id: ROOM,
            code: "alfa-1".into(),
            e2ee,
        }
    }

    async fn refused(desk: Desk, e2ee: bool, user: Uuid, ext: Uuid) -> &'static str {
        let room = room(e2ee);
        let code = service(&desk).place(&room, user, ext).await;
        let code = code.unwrap_err().code;
        assert!(desk.rows.lock().unwrap().is_empty(), "{code} deixou linha");
        code
    }

    #[tokio::test]
    async fn a_room_calls_only_when_nobody_is_caught_by_surprise() {
        let recording = Desk {
            recording: true,
            ..Desk::default()
        };
        let full = Desk {
            busy: 5,
            ..Desk::default()
        };
        let throttled = Desk {
            waiting: Some(30),
            ..Desk::default()
        };
        for (desk, e2ee, user, ext, code) in [
            (Desk::default(), true, ANA, EXT, "dial_out.room_e2ee"),
            (recording, false, ANA, EXT, "dial_out.room_recording"),
            (Desk::default(), false, ANA, ORG, "not_found"),
            (Desk::default(), false, ORG, EXT, "authz.missing_capability"),
            (Desk::default(), false, ORG, OFF, "authz.missing_capability"),
            (
                Desk::default(),
                false,
                ANA,
                OFF,
                "dial_out.extension_inactive",
            ),
            (full, false, ANA, EXT, "dial_out.too_many"),
            (throttled, false, ANA, EXT, "dial_out.rate_limited"),
        ] {
            assert_eq!(refused(desk, e2ee, user, ext).await, code);
        }
    }

    #[tokio::test]
    async fn an_extension_rings_once_at_a_time_and_the_trail_has_no_number() {
        let desk = Desk::default();
        let svc = service(&desk);
        let room = room(false);
        let call = svc.place(&room, ANA, EXT).await.unwrap();
        let again = svc.place(&room, ANA, EXT).await.unwrap_err();
        assert_eq!(again.code, "dial_out.already_active");
        let trail = format!("{:?}", svc.audit.entries());
        assert!(trail.contains(&call.id.to_string()) && !trail.contains("1001"));
    }

    #[tokio::test]
    async fn a_call_cancelled_too_early_is_hung_up_when_it_shows_signs_of_life() {
        let desk = Desk::default();
        let svc = service(&desk);
        let call = svc.place(&room(false), ANA, EXT).await.unwrap();
        let cancelled = svc.hangup(ROOM, ANA, call.id, true).await.unwrap();
        assert_eq!(cancelled.status, "cancelled");
        assert!(!svc.start(&call).await, "cancelada não arranca");
        let answered = CallEvent::Answered {
            trunk_id: None,
            latency_ms: 10,
        };
        svc.on_event(&call, &answered).await.unwrap();
        assert_eq!(*desk.hung.lock().unwrap(), [call.call_id, call.call_id]);
        // Já terminada: desligar outra vez não chama ninguém.
        svc.hangup(ROOM, ANA, call.id, false).await.unwrap();
        assert_eq!(desk.hung.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn the_end_of_the_call_says_why_only_when_it_failed() {
        for (answered, cause, status, code) in [
            (true, "NORMAL_CLEARING", "ended", None),
            (
                false,
                "USER_NOT_REGISTERED",
                "failed",
                Some("USER_NOT_REGISTERED"),
            ),
        ] {
            let desk = Desk::default();
            let svc = service(&desk);
            let call = svc.place(&room(false), ANA, EXT).await.unwrap();
            assert!(svc.start(&call).await && svc.still_dialing(&call).await);
            if answered {
                let up = CallEvent::Answered {
                    trunk_id: None,
                    latency_ms: 10,
                };
                svc.on_event(&call, &up).await.unwrap();
            }
            let end = CallEvent::Ended {
                answered,
                cause: cause.into(),
                billsec: None,
            };
            svc.on_event(&call, &end).await.unwrap();
            // O ESL a cair depois do fim não reescreve a história.
            svc.give_up(&call, "esl_lost").await;
            let seen = svc.one(ROOM, call.id).await.unwrap();
            assert_eq!(
                (seen.status.as_str(), seen.failure_code.as_deref()),
                (status, code)
            );
        }
    }
}
