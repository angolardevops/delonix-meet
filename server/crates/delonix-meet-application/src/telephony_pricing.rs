//! Casos de uso dos preços por minuto e das taxas de câmbio.

use crate::call_log::money_dto;
use chrono::Utc;
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::{
        cost::price_at,
        money::{format_e6, parse_amount_e4, parse_rate_e6, Currency, Money},
        pricing::{
            self as rules, foreign, starts_at, Cursor, NewPrice, NewRate, PricingRepository,
        },
        routing::RoutingRepository,
    },
};
use delonix_meet_facade::{
    telephony_pricing::{
        CreatePriceReq, CreateRateReq, ExchangeRate, ExchangeRatePage, Price, PriceInput,
        PricePage, TelephonyPricing,
    },
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink, IdGenerator};
use uuid::Uuid;

pub struct TelephonyPricingService<P, R, I, A> {
    pub pricing: P,
    pub routing: R,
    pub ids: I,
    pub audit: A,
}

pub fn parse_price(input: &PriceInput) -> Result<Money, DomainError> {
    Ok(Money::new(
        parse_amount_e4(&input.amount)?,
        Currency::parse(&input.currency)?,
    ))
}

fn in_words(price: Money) -> String {
    format!("{} {}", price.amount_string(), price.currency.as_str())
}

fn rate_dto(r: rules::ExchangeRate) -> ExchangeRate {
    ExchangeRate {
        id: r.id,
        currency: r.currency,
        aoa_per_unit: format_e6(r.aoa_per_unit_e6),
        valid_from: r.valid_from,
        created_at: r.created_at,
    }
}

impl<P, R, I, A> TelephonyPricingService<P, R, I, A>
where
    P: PricingRepository,
    I: IdGenerator,
    A: AuditSink,
{
    /// O tronco de outra organização responde como se não existisse.
    async fn ensure_trunk(&self, caller: &Caller, trunk: Uuid) -> Result<(), DomainError> {
        match self.pricing.trunk_exists(caller.org_id(), trunk).await? {
            true => Ok(()),
            false => Err(not_found()),
        }
    }

    fn new_id(&self) -> Uuid {
        Uuid::from_bytes(self.ids.new_id().0)
    }

    async fn record(&self, caller: &Caller, operation: &str, object: Uuid, summary: String) {
        let actor = caller.user_id().to_string();
        let entry = AuditEntry::new(actor, operation, object.to_string())
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<P, R, I, A> TelephonyPricing for TelephonyPricingService<P, R, I, A>
where
    P: PricingRepository,
    R: RoutingRepository,
    I: IdGenerator,
    A: AuditSink,
{
    async fn prices(
        &self,
        caller: &Caller,
        trunk_id: Uuid,
        page: PageRequest,
    ) -> Result<PricePage, DomainError> {
        self.ensure_trunk(caller, trunk_id).await?;
        let size = page.size();
        let after: Option<Cursor> = page.cursor()?;
        let limit = i64::from(size) + 1;
        let org = caller.org_id();
        let rows = self.pricing.prices(org, trunk_id, after.as_ref(), limit);
        let rows = rows.await?;
        let history = self.routing.trunk_prices(trunk_id).await?;
        let now = Utc::now();
        let started = history.iter().filter(|p| p.valid_from <= now);
        let in_force = started.max_by_key(|p| (p.valid_from, p.id)).map(|p| p.id);
        let page = Page::from_overfetch(rows, size, |p: &rules::Price| Cursor {
            at: p.valid_from,
            id: p.id,
        });
        let items = page.items.into_iter().map(|p| Price {
            id: p.id,
            trunk_id: p.trunk_id,
            price_per_min: money_dto(p.price_per_min),
            valid_from: p.valid_from,
            in_force: in_force == Some(p.id),
            created_at: p.created_at,
        });
        Ok(PricePage {
            items: items.collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn add_price(
        &self,
        caller: &Caller,
        trunk_id: Uuid,
        req: CreatePriceReq,
    ) -> Result<Price, DomainError> {
        self.ensure_trunk(caller, trunk_id).await?;
        let price = parse_price(&req.price_per_min)?;
        let valid_from = starts_at(req.valid_from, Utc::now())?;
        let before = self.routing.trunk_prices(trunk_id).await?;
        let new = NewPrice {
            id: self.new_id(),
            org_id: caller.org_id(),
            trunk_id,
            price_per_min: price,
            valid_from,
            created_by: caller.user_id(),
        };
        self.pricing.add_price(&new).await?;
        let old = price_at(&before, valid_from).map(|p| in_words(p.price_per_min));
        let summary = format!(
            "{trunk_id} {} → {} desde {valid_from}",
            old.as_deref().unwrap_or("sem preço"),
            in_words(price)
        );
        self.record(caller, "telephony.trunk_price.created", new.id, summary)
            .await;
        let now = Utc::now();
        Ok(Price {
            id: new.id,
            trunk_id,
            price_per_min: money_dto(price),
            valid_from,
            in_force: valid_from <= now,
            created_at: now,
        })
    }

    async fn rates(
        &self,
        caller: &Caller,
        page: PageRequest,
    ) -> Result<ExchangeRatePage, DomainError> {
        let size = page.size();
        let after: Option<Cursor> = page.cursor()?;
        let limit = i64::from(size) + 1;
        let rows = self.pricing.rates(caller.org_id(), after.as_ref(), limit);
        let page = Page::from_overfetch(rows.await?, size, |r: &rules::ExchangeRate| Cursor {
            at: r.valid_from,
            id: r.id,
        });
        Ok(ExchangeRatePage {
            items: page.items.into_iter().map(rate_dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn add_rate(
        &self,
        caller: &Caller,
        req: CreateRateReq,
    ) -> Result<ExchangeRate, DomainError> {
        let currency = foreign(&req.currency)?;
        let aoa_per_unit_e6 = parse_rate_e6(&req.aoa_per_unit)?;
        let valid_from = starts_at(req.valid_from, Utc::now())?;
        let new = NewRate {
            id: self.new_id(),
            org_id: caller.org_id(),
            currency,
            aoa_per_unit_e6,
            valid_from,
            created_by: caller.user_id(),
        };
        self.pricing.add_rate(&new).await?;
        let summary = format!(
            "{} {} = {} Kz desde {valid_from}",
            new.id,
            currency.as_str(),
            format_e6(aoa_per_unit_e6)
        );
        self.record(caller, "telephony.exchange_rate.created", new.id, summary)
            .await;
        Ok(rate_dto(rules::ExchangeRate {
            id: new.id,
            currency: currency.as_str().into(),
            aoa_per_unit_e6,
            valid_from,
            created_at: Utc::now(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use delonix_meet_domain::telephony::{
        cost::PricePoint,
        dial_plan::DialRule,
        routing::{SavedPlan, Trunk},
    };
    use seiva_core::testing::{RecordingAuditSink, SequenceIdGenerator};
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const TRUNK: Uuid = Uuid::from_u128(2);

    #[derive(Default)]
    struct Ledger(Mutex<Vec<NewPrice>>);

    #[async_trait::async_trait]
    impl PricingRepository for &Ledger {
        async fn trunk_exists(&self, org: Uuid, trunk: Uuid) -> Result<bool, DomainError> {
            Ok((org, trunk) == (ORG, TRUNK))
        }
        async fn prices(
            &self,
            _: Uuid,
            _: Uuid,
            _: Option<&Cursor>,
            _: i64,
        ) -> Result<Vec<rules::Price>, DomainError> {
            let all = self.0.lock().unwrap();
            let price = |p: &NewPrice| rules::Price {
                id: p.id,
                trunk_id: p.trunk_id,
                price_per_min: p.price_per_min,
                valid_from: p.valid_from,
                created_at: p.valid_from,
            };
            Ok(all.iter().rev().map(price).collect())
        }
        async fn add_price(&self, new: &NewPrice) -> Result<(), DomainError> {
            self.0.lock().unwrap().push(new.clone());
            Ok(())
        }
        async fn rates(
            &self,
            _: Uuid,
            _: Option<&Cursor>,
            _: i64,
        ) -> Result<Vec<rules::ExchangeRate>, DomainError> {
            Ok(vec![])
        }
        async fn add_rate(&self, _: &NewRate) -> Result<(), DomainError> {
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl RoutingRepository for &Ledger {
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
            let all = self.0.lock().unwrap();
            let point = |p: &NewPrice| PricePoint {
                id: p.id,
                valid_from: p.valid_from,
                price_per_min: p.price_per_min,
            };
            Ok(all.iter().map(point).collect())
        }
    }

    type Tested<'a> =
        TelephonyPricingService<&'a Ledger, &'a Ledger, SequenceIdGenerator, RecordingAuditSink>;

    fn service(ledger: &Ledger) -> Tested<'_> {
        TelephonyPricingService {
            pricing: ledger,
            routing: ledger,
            ids: SequenceIdGenerator::default(),
            audit: RecordingAuditSink::default(),
        }
    }

    fn admin(org: Uuid) -> Caller {
        Caller::verified(Uuid::from_u128(7), org)
    }

    fn price(amount: &str, in_days: i64) -> CreatePriceReq {
        CreatePriceReq {
            price_per_min: PriceInput {
                amount: amount.into(),
                currency: "AOA".into(),
            },
            valid_from: Some(Utc::now() + Duration::days(in_days)),
        }
    }

    #[tokio::test]
    async fn a_future_price_waits_and_only_one_is_in_force() {
        let ledger = Ledger::default();
        let svc = service(&ledger);
        let me = admin(ORG);
        let today = svc.add_price(&me, TRUNK, price("9.40", 0)).await.unwrap();
        let later = svc.add_price(&me, TRUNK, price("12", 3)).await.unwrap();
        assert!(!later.in_force);
        let page = PageRequest::default();
        let listed = svc.prices(&me, TRUNK, page).await.unwrap().items;
        let in_force: Vec<_> = listed.iter().filter(|p| p.in_force).collect();
        assert_eq!(in_force.len(), 1);
        assert_eq!(in_force[0].id, today.id);
        assert_eq!(svc.audit.entries().len(), 2);
    }

    #[tokio::test]
    async fn the_past_and_other_orgs_are_refused_without_a_trace() {
        let ledger = Ledger::default();
        let svc = service(&ledger);
        let past = svc.add_price(&admin(ORG), TRUNK, price("9", -1)).await;
        assert_eq!(past.unwrap_err().code, "telephony.price_backdated");
        let stranger = admin(Uuid::from_u128(66));
        assert!(svc
            .add_price(&stranger, TRUNK, price("9", 0))
            .await
            .is_err());
        let page = PageRequest::default();
        assert!(svc.prices(&stranger, TRUNK, page).await.is_err());
        let own = CreateRateReq {
            currency: "AOA".into(),
            aoa_per_unit: "1".into(),
            valid_from: None,
        };
        assert!(svc.add_rate(&admin(ORG), own).await.is_err());
        assert!(ledger.0.lock().unwrap().is_empty());
        assert!(svc.audit.entries().is_empty());
    }
}
