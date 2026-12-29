//! Casos de uso das chamadas para fora. Quem chega aqui já administra a
//! organização; quem liga ao telefone é quem chama.

use crate::dial_plan::{resolve_number, ResolvedNumber};
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError, ErrorKind,
};
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::{
        number::mask,
        outbound_calls::{
            ensure_may_leave, CallCursor, CallPurpose, CallStep, NewOutboundCall,
            OutboundCallEntry, OutboundCallRepository, ANSWER_TIMEOUT_SECS,
        },
        ports::{gateway_name, AfterAnswer, DialLeg, OriginateRequest, SipControl},
        routing::{Numbering, RoutingRepository},
    },
};
use delonix_meet_facade::outbound_calls::{OutboundCall, OutboundCallPage};
use seiva_core::ports::{AuditEntry, AuditSink};
use std::sync::Arc;
use uuid::Uuid;

/// O limite de chamadas de cada organização: uma chamada custa dinheiro.
pub trait CallAllowance: Send + Sync {
    /// Conta mais uma; `Err`: os segundos a esperar.
    fn count_call(&self, org: Uuid) -> Result<(), u64>;
}

pub struct OutboundCallService<R, P, L, A> {
    pub calls: R,
    pub routing: P,
    pub allowance: L,
    pub audit: A,
    pub numbering: Numbering,
    /// Para medir os canais em uso. `None`: não se mede.
    pub sip: Option<Arc<dyn SipControl>>,
}

/// O número como a operadora o quer: E.164 sem `+` quando é público.
fn wire_number(resolved: &ResolvedNumber) -> String {
    let public = resolved.dialed.e164.as_deref();
    public.map_or_else(
        || resolved.dialed.digits.clone(),
        |e| e.trim_start_matches('+').to_string(),
    )
}

impl<R, P, L, A> OutboundCallService<R, P, L, A>
where
    R: OutboundCallRepository,
    P: RoutingRepository,
    L: CallAllowance,
    A: AuditSink,
{
    fn view(&self, c: OutboundCallEntry) -> OutboundCall {
        OutboundCall {
            id: c.id,
            purpose: c.purpose,
            room_code: c.room_code,
            to_masked: mask(&c.to_number, &self.numbering.country_code),
            status: c.status,
            trunk_ids: c.trunk_ids,
            rule_position: c.rule_position,
            record: c.record,
            emergency: c.emergency,
            answer_latency_ms: c.answer_latency_ms,
            hangup_cause: c.hangup_cause,
            error: c.error,
            created_at: c.created_at,
            answered_at: c.answered_at,
            billsec: c.billsec,
            finished_at: c.finished_at,
        }
    }

    /// Tira os troncos cheios, medidos agora. Sem medida não se inventa: segue,
    /// e o servidor de media recusa se estiver cheio.
    async fn free_legs(&self, resolved: &ResolvedNumber) -> Result<Vec<Uuid>, DomainError> {
        let mut legs = resolved.resolution.legs.clone();
        let Some(sip) = &self.sip else {
            return Ok(legs);
        };
        let names: Vec<String> = legs.iter().map(|t| gateway_name(*t)).collect();
        let Ok(measured) = sip.snapshot(&names).await else {
            return Ok(legs);
        };
        legs.retain(|id| {
            let trunk = resolved.trunks.iter().find(|t| t.id == *id);
            let max = trunk.map_or(0, |t| i64::from(t.max_channels));
            let name = gateway_name(*id);
            let gateway = measured.gateways.iter().find(|g| g.name == name);
            let used = gateway.and_then(|g| g.channels_in_use);
            used.is_none_or(|used| i64::from(used) < max)
        });
        if legs.is_empty() {
            return Err(DomainError::precondition(
                "telephony.channels_exhausted",
                "todas as operadoras desta regra estão sem canais livres",
            ));
        }
        Ok(legs)
    }

    /// Aceita uma chamada pelo plano de marcação; quem chama é que a origina.
    pub async fn place(
        &self,
        org: Uuid,
        actor: Uuid,
        number: &str,
        purpose: CallPurpose,
        after_answer: AfterAnswer,
    ) -> Result<(OutboundCall, OriginateRequest), DomainError> {
        let resolved = resolve_number(&self.routing, &self.numbering, org, number).await?;
        ensure_may_leave(&resolved.resolution, &purpose)?;
        self.allowance.count_call(org).map_err(|secs| {
            let message = format!("demasiadas chamadas desta organização; tenta daqui a {secs} s");
            DomainError::new(
                ErrorKind::ResourceExhausted,
                "telephony.call_rate_limited",
                message,
            )
        })?;
        let legs = self.free_legs(&resolved).await?;
        let wire = wire_number(&resolved);
        let dialed = resolved.dialed;
        let new = NewOutboundCall {
            id: Uuid::new_v4(),
            org_id: org,
            created_by: actor,
            to_number: dialed.e164.unwrap_or(dialed.digits),
            trunk_ids: legs.clone(),
            rule_position: resolved.resolution.rule_position.map(|p| p as i32),
            record: resolved.resolution.record,
            purpose,
        };
        let placed = self.calls.insert(&new).await?;
        // O alvo é o id: o número é dado pessoal e a auditoria é imutável.
        let operation = new.purpose.audit_operation();
        let entry = AuditEntry::new(actor.to_string(), operation, new.id.to_string())
            .in_tenant(Some(org.to_string()))
            .with_detail("summary", new.id.to_string())
            .redacted();
        let _ = self.audit.record(&entry).await;
        let leg = |trunk_id: Uuid| DialLeg {
            trunk_id,
            gateway_name: gateway_name(trunk_id),
            number: wire.clone(),
        };
        let request = OriginateRequest {
            call_id: new.id,
            org_id: org,
            legs: legs.into_iter().map(leg).collect(),
            internal: None,
            caller_id: None,
            record: new.record,
            emergency: false,
            rule_position: resolved.resolution.rule_position,
            answer_timeout_secs: ANSWER_TIMEOUT_SECS,
            after_answer,
        };
        Ok((self.view(placed), request))
    }

    pub async fn tests(
        &self,
        org: Uuid,
        page: PageRequest,
    ) -> Result<OutboundCallPage, DomainError> {
        self.calls.finish_stale(Some(org)).await?;
        let size = page.size();
        let after: Option<CallCursor> = page.cursor()?;
        let rows = self.calls.tests(org, after, i64::from(size) + 1).await?;
        let page = Page::from_overfetch(rows, size, |c| CallCursor {
            at: c.created_at,
            id: c.id,
        });
        Ok(OutboundCallPage {
            items: page.items.into_iter().map(|c| self.view(c)).collect(),
            next_page_token: page.next_page_token,
        })
    }

    pub async fn test(&self, org: Uuid, id: Uuid) -> Result<OutboundCall, DomainError> {
        self.calls.finish_stale(Some(org)).await?;
        let call = self.calls.test(org, id).await?.ok_or_else(not_found)?;
        Ok(self.view(call))
    }
}

/// A chamada não chegou à operadora (o servidor de media em baixo).
pub async fn never_left(calls: &impl OutboundCallRepository, id: Uuid, error: String) {
    let _ = calls.apply(id, &CallStep::Failed { error }).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use delonix_meet_domain::telephony::{
        cost::PricePoint,
        dial_plan::{DialRule, DialRuleInput},
        money::Money,
        ports::{GatewayStatus, PortError, SipSnapshot},
        routing::{SavedPlan, Trunk},
        trunk::RegistrationState,
    };
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const ANA: Uuid = Uuid::from_u128(7);
    const MAIN: Uuid = Uuid::from_u128(10);
    const SPARE: Uuid = Uuid::from_u128(11);

    #[derive(Default)]
    struct Desk {
        rows: Mutex<Vec<NewOutboundCall>>,
        waiting: Option<u64>,
    }

    #[async_trait::async_trait]
    impl OutboundCallRepository for &Desk {
        async fn insert(&self, new: &NewOutboundCall) -> Result<OutboundCallEntry, DomainError> {
            self.rows.lock().unwrap().push(new.clone());
            Ok(OutboundCallEntry {
                id: new.id,
                purpose: new.purpose.as_str().into(),
                room_code: None,
                to_number: new.to_number.clone(),
                status: "dialing".into(),
                trunk_ids: new.trunk_ids.clone(),
                rule_position: new.rule_position,
                record: new.record,
                emergency: false,
                answer_latency_ms: None,
                hangup_cause: None,
                error: None,
                created_at: DateTime::UNIX_EPOCH,
                answered_at: None,
                billsec: None,
                finished_at: None,
            })
        }
        async fn apply(&self, _: Uuid, _: &CallStep) -> Result<(), DomainError> {
            Ok(())
        }
        async fn finish_stale(&self, _: Option<Uuid>) -> Result<u64, DomainError> {
            Ok(0)
        }
        async fn tests(
            &self,
            _: Uuid,
            _: Option<CallCursor>,
            _: i64,
        ) -> Result<Vec<OutboundCallEntry>, DomainError> {
            Ok(vec![])
        }
        async fn test(&self, _: Uuid, _: Uuid) -> Result<Option<OutboundCallEntry>, DomainError> {
            Ok(None)
        }
        async fn room_costs(
            &self,
            _: Uuid,
            _: &str,
            _: DateTime<Utc>,
        ) -> Result<Vec<Money>, DomainError> {
            Ok(vec![])
        }
    }

    impl CallAllowance for &Desk {
        fn count_call(&self, _: Uuid) -> Result<(), u64> {
            self.waiting.map_or(Ok(()), Err)
        }
    }

    #[async_trait::async_trait]
    impl RoutingRepository for &Desk {
        async fn trunks(&self, _: Uuid) -> Result<Vec<Trunk>, DomainError> {
            let trunk = |id| Trunk {
                id,
                name: "x".into(),
                short_code: "x".into(),
                max_channels: 2,
                enabled: true,
            };
            Ok(vec![trunk(MAIN), trunk(SPARE)])
        }
        async fn plan(&self, _: Uuid) -> Result<SavedPlan, DomainError> {
            let rule = DialRuleInput {
                pattern: "9XXXXXXXX".into(),
                description: String::new(),
                action: "external".into(),
                trunk_id: Some(MAIN),
                fallback_trunk_id: Some(SPARE),
                record: false,
                emergency: false,
            };
            Ok(SavedPlan {
                rules: vec![rule],
                version: 1,
                updated_at: None,
            })
        }
        async fn replace_plan(&self, _: Uuid, _: Uuid, _: &[DialRule]) -> Result<(), DomainError> {
            Ok(())
        }
        async fn trunk_prices(&self, _: Uuid) -> Result<Vec<PricePoint>, DomainError> {
            Ok(vec![])
        }
    }

    /// Canais em uso no tronco principal e no de reserva.
    struct Gauge([u32; 2]);

    #[async_trait::async_trait]
    impl SipControl for Gauge {
        async fn snapshot(&self, _: &[String]) -> Result<SipSnapshot, PortError> {
            let gateways = [MAIN, SPARE].iter().zip(self.0);
            let gateways = gateways.map(|(id, used)| GatewayStatus {
                name: gateway_name(*id),
                registration: RegistrationState::Unknown,
                up: None,
                ping_ms: None,
                channels_in_use: Some(used),
            });
            Ok(SipSnapshot {
                measured_at: DateTime::UNIX_EPOCH,
                media: None,
                media_error: None,
                sbc: None,
                sbc_error: None,
                gateways: gateways.collect(),
            })
        }
        async fn restart_registration(&self, _: &[String]) -> Result<(), PortError> {
            Ok(())
        }
        async fn extension_registered(&self, _: &str, _: &str) -> Result<bool, PortError> {
            Ok(false)
        }
    }

    type Service<'a> = OutboundCallService<&'a Desk, &'a Desk, &'a Desk, RecordingAuditSink>;

    fn service(desk: &Desk, used: Option<[u32; 2]>) -> Service<'_> {
        OutboundCallService {
            calls: desk,
            routing: desk,
            allowance: desk,
            audit: RecordingAuditSink::default(),
            numbering: Numbering {
                country_code: "244".into(),
                national_len: 9,
                emergency_numbers: vec!["112".into()],
            },
            sip: used.map(|used| Arc::new(Gauge(used)) as Arc<dyn SipControl>),
        }
    }

    async fn call(svc: &Service<'_>, number: &str) -> Result<OriginateRequest, DomainError> {
        let tone = AfterAnswer::TestTone { secs: 3 };
        let placed = svc.place(ORG, ANA, number, CallPurpose::QuickTest, tone);
        let (view, request) = placed.await?;
        assert!(!view.to_masked.contains("923447108"), "{}", view.to_masked);
        Ok(request)
    }

    #[tokio::test]
    async fn a_call_skips_the_full_operator_and_never_shows_the_number() {
        let desk = Desk::default();
        let svc = service(&desk, Some([2, 0]));
        let request = call(&svc, "923447108").await.unwrap();
        let legs: Vec<Uuid> = request.legs.iter().map(|l| l.trunk_id).collect();
        assert_eq!(legs, [SPARE]);
        assert_eq!(request.legs[0].number, "244923447108");
        assert!(!format!("{:?}", svc.audit.entries()).contains("923447108"));
        let unmeasured = service(&desk, None);
        assert_eq!(call(&unmeasured, "923447108").await.unwrap().legs.len(), 2);
    }

    #[tokio::test]
    async fn a_refused_call_leaves_nothing_behind() {
        for (number, waiting, used, code) in [
            ("112", None, None, "telephony.test_call_emergency_refused"),
            ("222000111", None, None, "telephony.no_matching_rule"),
            ("923447108", Some(9), None, "telephony.call_rate_limited"),
            (
                "923447108",
                None,
                Some([2, 2]),
                "telephony.channels_exhausted",
            ),
        ] {
            let rows = Mutex::default();
            let desk = Desk { rows, waiting };
            let svc = service(&desk, used);
            assert_eq!(call(&svc, number).await.unwrap_err().code, code);
            assert!(desk.rows.lock().unwrap().is_empty());
            assert!(svc.audit.entries().is_empty());
        }
    }
}
