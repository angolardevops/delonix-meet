//! Casos de uso do registo das chamadas externas e do consumo de um mês.

use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::telephony::{
    call_log::{
        self as rules, kwanzas, CallLog, Consumption, Month, NumberMask, RecordCursor,
        RecordFilter, USAGE_TZ,
    },
    money::Money,
};
use delonix_meet_facade::{
    call_log::{
        CallHistory, CallRecord, CallRecordPage, CallRecordSearch, MoneyDto, Usage, UsageByTrunk,
    },
    Caller,
};
use std::collections::HashMap;
use uuid::Uuid;

pub struct CallHistoryService<L, M> {
    pub log: L,
    pub mask: M,
}

#[must_use]
pub fn money_dto(m: Money) -> MoneyDto {
    MoneyDto {
        amount: m.amount_string(),
        currency: m.currency.as_str().into(),
    }
}

impl<L, M: NumberMask> CallHistoryService<L, M> {
    fn to_dto(&self, r: rules::CallRecord) -> CallRecord {
        CallRecord {
            id: r.id,
            direction: r.direction,
            from_number: self.mask.mask(&r.from_number),
            to_number: self.mask.mask(&r.to_number),
            trunk_id: r.trunk_id,
            trunk_name: r.trunk_name,
            room_code: r.room_code,
            destination_label: r.destination_label,
            outcome: r.outcome,
            hangup_cause: r.hangup_cause,
            started_at: r.started_at,
            answered_at: r.answered_at,
            ended_at: r.ended_at,
            duration_secs: r.duration_secs,
            billsec: r.billsec,
            recorded: r.recorded,
            emergency: r.emergency,
            cost: r.cost.map(money_dto),
            cost_reason: r.cost_reason,
        }
    }
}

impl<L: CallLog, M: NumberMask> CallHistory for CallHistoryService<L, M> {
    async fn records(
        &self,
        caller: &Caller,
        search: CallRecordSearch,
        page: PageRequest,
    ) -> Result<CallRecordPage, DomainError> {
        let filter = RecordFilter {
            direction: search.direction,
            trunk_id: search.trunk_id,
            outcome: search.outcome,
            since: search.since,
            until: search.until,
            room_code: search.room_code,
        };
        filter.validate()?;
        let fingerprint = filter.fingerprint();
        let size = page.size();
        let after: Option<RecordCursor> = page.cursor()?;
        if after.as_ref().is_some_and(|c| c.f != fingerprint) {
            return Err(DomainError::invalid(
                "search.page_token_mismatch",
                "o page_token é de outra pesquisa",
            ));
        }
        let limit = i64::from(size) + 1;
        let rows = self
            .log
            .records(caller.org_id(), &filter, after.as_ref(), limit)
            .await?;
        let page = Page::from_overfetch(rows, size, |r: &rules::CallRecord| RecordCursor {
            at: r.started_at,
            id: r.id,
            f: fingerprint.clone(),
        });
        Ok(CallRecordPage {
            items: page.items.into_iter().map(|r| self.to_dto(r)).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn usage(&self, caller: &Caller, month: Option<String>) -> Result<Usage, DomainError> {
        let org = caller.org_id();
        let month = match month {
            Some(raw) => Month::parse(&raw)?,
            None => self.log.current_month().await?,
        };
        let lines = self.log.billable(org, &month).await?;
        let rates = self.log.dollar_rates(org).await?;
        let mut names: HashMap<Uuid, String> =
            self.log.trunk_names(org).await?.into_iter().collect();
        let used = Consumption::of(&lines, &rates);
        let by_trunk = used.by_trunk.iter().map(|t| UsageByTrunk {
            trunk_id: t.trunk_id,
            trunk_name: t.trunk_id.and_then(|id| names.remove(&id)),
            calls: t.calls,
            minutes: t.minutes,
            cost: t.cost.iter().copied().map(money_dto).collect(),
            cost_aoa: t.aoa_e4.map(|v| money_dto(kwanzas(v))),
            share_pct: used.share_pct(t),
        });
        Ok(Usage {
            by_trunk: by_trunk.collect(),
            month: month.as_str().into(),
            timezone: USAGE_TZ.into(),
            calls: used.calls,
            minutes: used.minutes,
            totals: used.totals.iter().copied().map(money_dto).collect(),
            total_aoa: used.aoa_e4.map(|v| money_dto(kwanzas(v))),
            total_aoa_reason: used
                .aoa_e4
                .is_none()
                .then(|| "missing_exchange_rate".into()),
            unpriced_calls: used.unpriced,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::telephony::{
        call_log::{Billable, DollarRate},
        money::Currency,
    };

    const TRUNK: Uuid = Uuid::from_u128(5);

    struct Book;

    #[async_trait::async_trait]
    impl CallLog for Book {
        async fn records(
            &self,
            _: Uuid,
            _: &RecordFilter,
            _: Option<&RecordCursor>,
            limit: i64,
        ) -> Result<Vec<rules::CallRecord>, DomainError> {
            let now = Utc::now();
            let record = |_| rules::CallRecord {
                id: Uuid::nil(),
                direction: "outbound".into(),
                from_number: "+244222000000".into(),
                to_number: "+244923447108".into(),
                trunk_id: None,
                trunk_name: None,
                room_code: None,
                destination_label: None,
                outcome: "answered".into(),
                hangup_cause: None,
                started_at: now,
                answered_at: None,
                ended_at: now,
                duration_secs: 1,
                billsec: 1,
                recorded: false,
                emergency: false,
                cost: None,
                cost_reason: None,
            };
            Ok((0..limit).map(record).collect())
        }
        async fn current_month(&self) -> Result<Month, DomainError> {
            Month::parse("2026-12")
        }
        async fn billable(&self, _: Uuid, _: &Month) -> Result<Vec<Billable>, DomainError> {
            Ok(vec![Billable {
                trunk_id: Some(TRUNK),
                started_at: Utc::now(),
                billsec: 61,
                cost: Some(Money::new(10_000, Currency::Usd)),
            }])
        }
        async fn dollar_rates(&self, _: Uuid) -> Result<Vec<DollarRate>, DomainError> {
            Ok(vec![])
        }
        async fn trunk_names(&self, _: Uuid) -> Result<Vec<(Uuid, String)>, DomainError> {
            Ok(vec![(TRUNK, "Unitel".into())])
        }
    }

    impl NumberMask for Book {
        fn mask(&self, number: &str) -> String {
            format!("***{}", &number[number.len() - 3..])
        }
    }

    fn service() -> CallHistoryService<Book, Book> {
        CallHistoryService {
            log: Book,
            mask: Book,
        }
    }

    fn admin() -> Caller {
        Caller::verified(Uuid::from_u128(1), Uuid::from_u128(7))
    }

    #[tokio::test]
    async fn numbers_leave_masked_and_a_token_serves_one_search_only() {
        let page = |token| PageRequest {
            page_size: Some(1),
            page_token: token,
        };
        let any = CallRecordSearch::default;
        let first = service()
            .records(&admin(), any(), page(None))
            .await
            .unwrap();
        assert_eq!(first.items[0].to_number, "***108");
        let token = first.next_page_token;
        assert!(token.is_some());
        let same = service()
            .records(&admin(), any(), page(token.clone()))
            .await;
        assert!(same.is_ok());
        let other = CallRecordSearch {
            direction: Some("inbound".into()),
            ..any()
        };
        let refused = service().records(&admin(), other, page(token)).await;
        assert_eq!(refused.err().unwrap().code, "search.page_token_mismatch");
    }

    #[tokio::test]
    async fn usage_says_why_there_is_no_total_in_kwanzas() {
        let usage = service().usage(&admin(), None).await.unwrap();
        assert_eq!(usage.month, "2026-12");
        assert_eq!(usage.by_trunk[0].trunk_name.as_deref(), Some("Unitel"));
        assert!(usage.total_aoa.is_none());
        let why = usage.total_aoa_reason.as_deref();
        assert_eq!(why, Some("missing_exchange_rate"));
        let wrong = service().usage(&admin(), Some("2026-+1".into())).await;
        assert_eq!(wrong.err().unwrap().code, "telephony.invalid_month");
    }
}
