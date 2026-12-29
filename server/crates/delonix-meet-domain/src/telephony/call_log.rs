//! O registo das chamadas externas de uma organização, e o consumo de um mês.

use super::{
    cost::{billed_minutes, sum_by_currency},
    money::{to_aoa, Currency, Money},
    ports::CallOutcome,
};
use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use delonix_meet_core::DomainError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Os meses do consumo contam-se neste fuso.
pub const USAGE_TZ: &str = "Africa/Luanda";

#[derive(Debug, Clone)]
pub struct CallRecord {
    pub id: Uuid,
    pub direction: String,
    /// Por mascarar, como o de destino.
    pub from_number: String,
    pub to_number: String,
    pub trunk_id: Option<Uuid>,
    pub trunk_name: Option<String>,
    pub room_code: Option<String>,
    pub destination_label: Option<String>,
    pub outcome: String,
    pub hangup_cause: Option<String>,
    pub started_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
    pub ended_at: DateTime<Utc>,
    pub duration_secs: i32,
    pub billsec: i32,
    pub recorded: bool,
    pub emergency: bool,
    pub cost: Option<Money>,
    /// Porque o custo é `None`.
    pub cost_reason: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RecordFilter {
    pub direction: Option<String>,
    pub trunk_id: Option<Uuid>,
    pub outcome: Option<String>,
    /// Inclusive.
    pub since: Option<DateTime<Utc>>,
    /// Exclusivo.
    pub until: Option<DateTime<Utc>>,
    pub room_code: Option<String>,
}

impl RecordFilter {
    pub fn validate(&self) -> Result<(), DomainError> {
        let bad = |message: &str| Err(DomainError::invalid("telephony.invalid_filter", message));
        match (self.direction.as_deref(), self.outcome.as_deref()) {
            (Some(d), _) if !matches!(d, "inbound" | "outbound") => {
                bad("direction: inbound | outbound")
            }
            (_, Some(o)) if CallOutcome::parse(o).is_none() => bad("outcome desconhecido"),
            _ => Ok(()),
        }
    }

    /// Identifica a pesquisa: um cursor não serve para outra.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        delonix_meet_core::crypto::sha256_hex(format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
            self.direction, self.trunk_id, self.outcome, self.since, self.until, self.room_code
        ))
    }
}

/// Descendente por `(started_at, id)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordCursor {
    pub at: DateTime<Utc>,
    pub id: Uuid,
    pub f: String,
}

/// Um mês `AAAA-MM`.
#[derive(Debug, Clone, PartialEq)]
pub struct Month(String);

impl Month {
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let bytes = raw.as_bytes();
        let digits = |b: &[u8]| b.iter().all(u8::is_ascii_digit);
        let shaped = bytes.len() == 7
            && bytes[4] == b'-'
            && digits(&bytes[..4])
            && digits(&bytes[5..])
            && !raw.starts_with("0000");
        match shaped && NaiveDate::parse_from_str(&format!("{raw}-01"), "%Y-%m-%d").is_ok() {
            true => Ok(Self(raw.into())),
            false => Err(DomainError::invalid(
                "telephony.invalid_month",
                "month: AAAA-MM",
            )),
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Uma chamada de saída atendida, com o custo congelado quando acabou.
#[derive(Debug, Clone)]
pub struct Billable {
    pub trunk_id: Option<Uuid>,
    pub started_at: DateTime<Utc>,
    pub billsec: i32,
    pub cost: Option<Money>,
}

/// Quantos Kz vale um dólar, e desde quando.
#[derive(Debug, Clone, Copy)]
pub struct DollarRate {
    pub valid_from: DateTime<Utc>,
    pub aoa_per_unit_e6: i64,
}

/// O que passou por um tronco, ou por nenhum.
#[derive(Debug, Clone)]
pub struct TrunkConsumption {
    pub trunk_id: Option<Uuid>,
    pub calls: i64,
    pub minutes: i64,
    pub cost: Vec<Money>,
    /// `None` quando falta uma taxa.
    pub aoa_e4: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Consumption {
    pub calls: i64,
    pub minutes: i64,
    pub totals: Vec<Money>,
    pub aoa_e4: Option<i64>,
    /// Atendidas sem preço em vigor: não entram nos totais.
    pub unpriced: i64,
    pub by_trunk: Vec<TrunkConsumption>,
}

impl Consumption {
    /// `rates` por ordem de `valid_from`.
    #[must_use]
    pub fn of(lines: &[Billable], rates: &[DollarRate]) -> Self {
        let rate_at = |at| {
            let in_force = rates.iter().rev().find(|r| r.valid_from <= at);
            in_force.map(|r| r.aoa_per_unit_e6)
        };
        let mut by_trunk: Vec<TrunkConsumption> = Vec::new();
        let mut unpriced = 0;
        for line in lines {
            let known = by_trunk.iter().position(|t| t.trunk_id == line.trunk_id);
            let at = known.unwrap_or_else(|| {
                by_trunk.push(TrunkConsumption {
                    trunk_id: line.trunk_id,
                    calls: 0,
                    minutes: 0,
                    cost: Vec::new(),
                    aoa_e4: Some(0),
                });
                by_trunk.len() - 1
            });
            let trunk = &mut by_trunk[at];
            trunk.calls += 1;
            trunk.minutes += billed_minutes(line.billsec.into());
            let Some(cost) = line.cost else {
                unpriced += 1;
                continue;
            };
            trunk.cost.push(cost);
            let kwanzas = to_aoa(cost, rate_at(line.started_at)).map(|m| m.amount_e4);
            trunk.aoa_e4 = trunk.aoa_e4.zip(kwanzas).map(|(sum, k)| sum + k);
        }
        let costs = by_trunk.iter().flat_map(|t| t.cost.clone());
        let totals = sum_by_currency(costs);
        for trunk in &mut by_trunk {
            trunk.cost = sum_by_currency(std::mem::take(&mut trunk.cost));
        }
        Self {
            calls: by_trunk.iter().map(|t| t.calls).sum(),
            minutes: by_trunk.iter().map(|t| t.minutes).sum(),
            totals,
            aoa_e4: by_trunk.iter().map(|t| t.aoa_e4).sum(),
            unpriced,
            by_trunk,
        }
    }

    /// Percentagem do total em Kz, com uma casa.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn share_pct(&self, trunk: &TrunkConsumption) -> Option<f64> {
        let (part, total) = trunk.aoa_e4.zip(self.aoa_e4)?;
        (total > 0).then(|| ((part as f64 / total as f64) * 1000.0).round() / 10.0)
    }
}

/// Um montante em Kz.
#[must_use]
pub fn kwanzas(amount_e4: i64) -> Money {
    Money::new(amount_e4, Currency::Aoa)
}

#[async_trait]
pub trait CallLog: Send + Sync {
    async fn records(
        &self,
        org: Uuid,
        filter: &RecordFilter,
        after: Option<&RecordCursor>,
        limit: i64,
    ) -> Result<Vec<CallRecord>, DomainError>;
    /// O mês corrente em [`USAGE_TZ`].
    async fn current_month(&self) -> Result<Month, DomainError>;
    async fn billable(&self, org: Uuid, month: &Month) -> Result<Vec<Billable>, DomainError>;
    /// Por ordem de `valid_from`.
    async fn dollar_rates(&self, org: Uuid) -> Result<Vec<DollarRate>, DomainError>;
    async fn trunk_names(&self, org: Uuid) -> Result<Vec<(Uuid, String)>, DomainError>;
}

/// Esconde parte de um número (`+244 923 ***108`).
pub trait NumberMask: Send + Sync {
    fn mask(&self, number: &str) -> String;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn a_month_is_four_digits_a_dash_and_two() {
        assert_eq!(Month::parse("2026-12").unwrap().as_str(), "2026-12");
        for bad in [
            "2026-13", "2026-00", "2026-+1", "0000-01", "26-12", "2026/12", "",
        ] {
            assert!(Month::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_filter_refuses_what_it_does_not_know_and_names_its_search() {
        let of = |direction: &str| RecordFilter {
            direction: Some(direction.into()),
            ..RecordFilter::default()
        };
        assert!(of("inbound").validate().is_ok());
        assert!(of("sideways").validate().is_err());
        assert_ne!(of("inbound").fingerprint(), of("outbound").fingerprint());
    }

    fn line(trunk: u128, at: DateTime<Utc>, cost: Option<Money>) -> Billable {
        Billable {
            trunk_id: Some(Uuid::from_u128(trunk)),
            started_at: at,
            billsec: 61,
            cost,
        }
    }

    #[test]
    fn each_call_uses_the_rate_of_its_day() {
        let now = Utc::now();
        let rate = |days, kz: i64| DollarRate {
            valid_from: now - Duration::days(days),
            aoa_per_unit_e6: kz * 1_000_000,
        };
        let dollar = Some(Money::new(10_000, Currency::Usd));
        let lines = [
            line(1, now - Duration::days(5), dollar),
            line(1, now, dollar),
            line(2, now, Some(kwanzas(10_000_000))),
            line(2, now, None),
        ];
        let c = Consumption::of(&lines, &[rate(10, 900), rate(1, 1_100)]);
        assert_eq!((c.calls, c.minutes, c.unpriced), (4, 8, 1));
        assert_eq!(c.aoa_e4, Some(30_000_000));
        assert_eq!(c.totals.len(), 2);
        assert_eq!(c.share_pct(&c.by_trunk[0]), Some(66.7));
    }

    #[test]
    fn without_a_rate_only_what_needs_it_has_no_total() {
        let now = Utc::now();
        let lines = [
            line(1, now, Some(Money::new(10_000, Currency::Usd))),
            line(2, now, Some(kwanzas(10_000))),
        ];
        let c = Consumption::of(&lines, &[]);
        assert_eq!(c.aoa_e4, None);
        assert_eq!(c.by_trunk[1].aoa_e4, Some(10_000));
        assert_eq!(c.share_pct(&c.by_trunk[1]), None);
        assert_eq!(Consumption::of(&[], &[]).aoa_e4, Some(0));
    }
}
