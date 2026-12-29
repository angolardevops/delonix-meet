//! Entrada dos registos de chamada que o FreeSWITCH entrega.

use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    cdr::{Billing, CallLedger, NewCallRecord, Stored},
    freeswitch_cdr::Envelope,
    ports::{CallDetail, Direction},
    routing::RoutingRepository,
};
use seiva_core::ports::IdGenerator;
use uuid::Uuid;

pub struct CallIntake<L, R, I> {
    pub ledger: L,
    pub routing: R,
    pub ids: I,
}

fn unresolved(message: &str) -> DomainError {
    DomainError::precondition("telephony.cdr_org_unresolved", message)
}

impl<L: CallLedger, R: RoutingRepository, I: IdGenerator> CallIntake<L, R, I> {
    /// `None` quando a chamada não é da telefonia: aceita-se e ignora-se, porque
    /// recusar fazia o módulo tentar outra vez e guardá-la em disco para sempre.
    pub async fn receive(&self, body: &[u8]) -> Result<Option<Stored>, DomainError> {
        let envelope = Envelope::open(body);
        if envelope.is_callers_leg() {
            return Ok(None);
        }
        let mut call = envelope
            .detail()
            .map_err(|e| DomainError::invalid("telephony.cdr_invalid", e.to_string()))?;
        if let (None, Some(room)) = (call.org_id, envelope.voice_room()) {
            call.org_id = self.ledger.org_of_voice_room(room).await?;
        }
        // Ramal para ramal, o IVR do dial-in, a perna para a ponte da sala: não
        // têm organização nem custo (R291). COM tronco e sem organização
        // recusa-se: é uma chamada de operadora que tem de ficar à vista. O
        // gateway lê-se em bruto: um que não seja nosso não dá `trunk_id`, e é
        // uma saída para a rede pública na mesma.
        if call.org_id.is_none() && call.trunk_id.is_none() && !envelope.left_by_gateway() {
            return Ok(None);
        }
        self.keep(&call).await.map(Some)
    }

    async fn keep(&self, call: &CallDetail) -> Result<Stored, DomainError> {
        let org_id = call.org_id.ok_or_else(|| {
            unresolved("CDR sem delonix_org_id — a chamada não passou pelo plano de marcação da plataforma")
        })?;
        if !self.ledger.org_exists(org_id).await? {
            return Err(unresolved(
                "delonix_org_id não corresponde a nenhuma organização",
            ));
        }
        let trunk_id = self.own_trunk(org_id, call.trunk_id).await?;
        let prices = match (call.direction, trunk_id) {
            (Direction::Outbound, Some(trunk)) => Some(self.routing.trunk_prices(trunk).await?),
            _ => None,
        };
        let record = NewCallRecord {
            id: Uuid::from_bytes(self.ids.new_id().0),
            org_id,
            trunk_id,
            call,
            billing: Billing::of(call, prices.as_deref()),
        };
        self.ledger.store(&record).await
    }

    /// Um tronco de OUTRA organização não se atribui a esta, nem ao custo dela.
    async fn own_trunk(&self, org: Uuid, trunk: Option<Uuid>) -> Result<Option<Uuid>, DomainError> {
        let Some(trunk) = trunk else {
            return Ok(None);
        };
        if self.ledger.trunk_belongs(org, trunk).await? {
            return Ok(Some(trunk));
        }
        tracing::warn!(%org, "CDR com tronco que não é da organização — ignorado o tronco");
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use delonix_meet_domain::telephony::{
        cost::PricePoint,
        dial_plan::DialRule,
        money::{Currency, Money},
        routing::{SavedPlan, Trunk},
    };
    use seiva_core::testing::SequenceIdGenerator;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(10);
    const TRUNK: Uuid = Uuid::from_u128(1);
    const ROOM: Uuid = Uuid::from_u128(20);

    #[derive(Default)]
    struct Books(Mutex<Vec<(String, Option<Uuid>, Billing)>>);

    #[async_trait::async_trait]
    impl CallLedger for &Books {
        async fn org_exists(&self, org: Uuid) -> Result<bool, DomainError> {
            Ok(org == ORG)
        }
        async fn org_of_voice_room(&self, room: Uuid) -> Result<Option<Uuid>, DomainError> {
            Ok((room == ROOM).then_some(ORG))
        }
        async fn trunk_belongs(&self, org: Uuid, trunk: Uuid) -> Result<bool, DomainError> {
            Ok((org, trunk) == (ORG, TRUNK))
        }
        async fn store(&self, r: &NewCallRecord<'_>) -> Result<Stored, DomainError> {
            let mut kept = self.0.lock().unwrap();
            let key = r.call.source_call_id.clone();
            let duplicate = kept.iter().any(|(k, ..)| *k == key);
            if !duplicate {
                kept.push((key, r.trunk_id, r.billing.clone()));
            }
            Ok(Stored {
                id: r.id,
                duplicate,
            })
        }
    }

    #[async_trait::async_trait]
    impl RoutingRepository for &Books {
        async fn trunks(&self, _: Uuid) -> Result<Vec<Trunk>, DomainError> {
            Ok(vec![])
        }
        async fn plan(&self, _: Uuid) -> Result<SavedPlan, DomainError> {
            Ok(SavedPlan::default())
        }
        async fn replace_plan(&self, _: Uuid, _: Uuid, _: &[DialRule]) -> Result<(), DomainError> {
            Ok(())
        }
        async fn trunk_prices(&self, _: Uuid) -> Result<Vec<PricePoint>, DomainError> {
            Ok(vec![PricePoint {
                id: Uuid::from_u128(99),
                valid_from: DateTime::<Utc>::UNIX_EPOCH,
                price_per_min: Money::new(60_000, Currency::Aoa),
            }])
        }
    }

    fn intake(books: &Books) -> CallIntake<&Books, &Books, SequenceIdGenerator> {
        CallIntake {
            ledger: books,
            routing: books,
            ids: SequenceIdGenerator::default(),
        }
    }

    fn cdr(extra: serde_json::Value) -> Vec<u8> {
        let mut variables = serde_json::json!({
            "uuid": "a1", "direction": "outbound", "start_epoch": "1789000000",
            "answer_epoch": "1789000003", "end_epoch": "1789000063",
            "duration": "63", "billsec": "60",
        });
        for (key, value) in extra.as_object().unwrap() {
            variables[key] = value.clone();
        }
        serde_json::json!({ "variables": variables })
            .to_string()
            .into_bytes()
    }

    fn gateway(trunk: Uuid) -> String {
        format!("dlx-{trunk}")
    }

    #[tokio::test]
    async fn an_outbound_call_is_billed_once_however_often_it_is_sent() {
        let books = Books::default();
        let intake = intake(&books);
        let body = cdr(serde_json::json!({
            "delonix_org_id": ORG.to_string(), "sip_gateway_name": gateway(TRUNK),
            // A marca de quem marcou não esconde uma perna de tronco (R292).
            "delonix_cdr_skip": "true",
        }));
        let first = intake.receive(&body).await.unwrap().unwrap();
        let again = intake.receive(&body).await.unwrap().unwrap();
        assert!(!first.duplicate && again.duplicate);
        let kept = books.0.lock().unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].2.cost.unwrap().amount_e4, 60_000);
    }

    #[tokio::test]
    async fn another_orgs_trunk_is_neither_kept_nor_charged() {
        let books = Books::default();
        let body = cdr(serde_json::json!({
            "delonix_org_id": ORG.to_string(),
            "sip_gateway_name": gateway(Uuid::from_u128(2)),
        }));
        intake(&books).receive(&body).await.unwrap();
        let kept = books.0.lock().unwrap();
        assert_eq!(kept[0].1, None);
        assert_eq!(kept[0].2, Billing::unbilled("no_trunk"));
    }

    #[tokio::test]
    async fn an_internal_call_is_ignored_but_a_carrier_one_without_owner_is_refused() {
        let books = Books::default();
        let intake = intake(&books);
        let internal = cdr(serde_json::json!({}));
        assert!(intake.receive(&internal).await.unwrap().is_none());
        for name in [gateway(TRUNK), "alheio".into()] {
            let orphan = cdr(serde_json::json!({ "sip_gateway_name": name }));
            let refused = intake.receive(&orphan).await.unwrap_err();
            assert_eq!(refused.code, "telephony.cdr_org_unresolved");
        }
        assert!(books.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_dial_in_belongs_to_the_org_of_its_voice_room() {
        let books = Books::default();
        let body = cdr(serde_json::json!({
            "direction": "inbound", "delonix_voice_room_id": ROOM.to_string(),
        }));
        assert!(intake(&books).receive(&body).await.unwrap().is_some());
        let kept = books.0.lock().unwrap();
        assert_eq!(kept[0].2, Billing::unbilled("inbound_not_billed"));
    }
}
