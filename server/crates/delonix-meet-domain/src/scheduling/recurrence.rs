//! As ocorrências de uma reunião recorrente.

use async_trait::async_trait;
use chrono::{DateTime, Datelike, Duration, Months, NaiveDate, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Dias da semana, na forma em que `recurrence_byday` os guarda.
const WEEKDAYS: [&str; 7] = ["MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN"];
const WORKING_DAYS: &str = "MON,TUE,WED,THU,FRI";

#[derive(Debug, Clone)]
pub struct Rule<'a> {
    /// `daily` | `weekly` | `monthly` | `yearly`. Outro valor conta como diário.
    pub freq: &'a str,
    pub interval: i16,
    pub until: Option<NaiveDate>,
    pub count: Option<i16>,
    /// `MON,WED,FRI`, para a semanal.
    pub byday: Option<&'a str>,
}

impl Rule<'_> {
    fn months_per_step(&self) -> Option<u32> {
        let interval = u32::from(self.interval.max(1).unsigned_abs());
        match self.freq {
            "monthly" => Some(interval),
            "yearly" => Some(interval * 12),
            _ => None,
        }
    }

    /// Avança dia a dia até ao próximo dia da semana permitido.
    fn next_weekday(&self, from: DateTime<Utc>) -> DateTime<Utc> {
        let days: Vec<&str> = self.byday.unwrap_or(WORKING_DAYS).split(',').collect();
        let mut next = from + Duration::days(1);
        for _ in 0..=7 * i64::from(self.interval.max(1)) {
            let name = WEEKDAYS[next.weekday().num_days_from_monday() as usize];
            if days.contains(&name) {
                return next;
            }
            next += Duration::days(1);
        }
        next
    }

    /// As ocorrências depois de `start`, até `horizon`. A de `start` é a própria
    /// reunião-mãe e não entra.
    ///
    /// As mensais e as anuais contam-se sempre a partir de `start`: a de dia 31
    /// cai no último dia dos meses mais curtos e volta ao 31 nos outros. Contar
    /// a partir da ocorrência anterior deixava a conta parada no mesmo dia, e o
    /// ciclo nunca acabava.
    #[must_use]
    pub fn occurrences(&self, start: DateTime<Utc>, horizon: DateTime<Utc>) -> Vec<DateTime<Utc>> {
        let mut found = Vec::new();
        let mut last = start;
        for step in 1u32.. {
            let next = match self.months_per_step() {
                Some(months) => months
                    .checked_mul(step)
                    .and_then(|m| start.checked_add_months(Months::new(m))),
                None if self.freq == "weekly" => Some(self.next_weekday(last)),
                None if self.freq == "daily" => {
                    Some(last + Duration::days(i64::from(self.interval.max(1))))
                }
                None => Some(last + Duration::days(1)),
            };
            // `next > last`: a conta tem de avançar, ou não acaba.
            let Some(next) = next.filter(|n| *n > last && *n <= horizon) else {
                break;
            };
            if self.until.is_some_and(|until| next.date_naive() > until) {
                break;
            }
            found.push(next);
            // Dívida conhecida: a mãe não conta, por isso `count` = 3 dá três
            // filhas. Está preso por teste em `tests/scheduling.rs`.
            if self
                .count
                .is_some_and(|max| found.len() as i64 >= i64::from(max.max(1)))
            {
                break;
            }
            last = next;
        }
        found
    }
}

/// Até onde se geram as ocorrências. A passagem diária empurra o horizonte.
pub const HORIZON_DAYS: i64 = 183;

/// A reunião-mãe de uma série.
#[derive(Debug, Clone)]
pub struct Series {
    pub id: Uuid,
    pub starts_at: DateTime<Utc>,
    pub freq: String,
    pub interval: i16,
    pub until: Option<NaiveDate>,
    pub count: Option<i16>,
    pub byday: Option<String>,
    /// Quantas ocorrências já existem, sem contar a mãe.
    pub children: i64,
}

impl Series {
    /// Já tem todas as que pediu: a passagem diária não lhe toca.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.count
            .is_some_and(|max| self.children >= i64::from(max) - 1)
    }

    /// As ocorrências até ao horizonte visto de `now`.
    #[must_use]
    pub fn occurrences(&self, now: DateTime<Utc>) -> Vec<DateTime<Utc>> {
        let rule = Rule {
            freq: &self.freq,
            interval: self.interval,
            until: self.until,
            count: self.count,
            byday: self.byday.as_deref(),
        };
        rule.occurrences(self.starts_at, now + Duration::days(HORIZON_DAYS))
    }
}

#[async_trait]
pub trait SeriesRepository: Send + Sync {
    /// `None` = a reunião não existe, ou não é a mãe de uma série.
    async fn find(&self, meeting_id: Uuid) -> Result<Option<Series>, DomainError>;
    /// As que ainda não chegaram ao fim.
    async fn active(&self) -> Result<Vec<Series>, DomainError>;
    /// Grava as que vêm DEPOIS da última que já existe, com os convidados, a
    /// sala, a organização e as opções da mãe. Tudo ou nada, e uma passagem de
    /// cada vez por série.
    async fn append(
        &self,
        parent_id: Uuid,
        occurrences: &[DateTime<Utc>],
    ) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, 10, 0, 0).unwrap()
    }

    fn rule(freq: &str) -> Rule<'_> {
        Rule {
            freq,
            interval: 1,
            until: None,
            count: None,
            byday: None,
        }
    }

    #[test]
    fn a_monthly_meeting_on_the_31st_ends_and_keeps_its_day() {
        let found = rule("monthly").occurrences(at(2027, 1, 31), at(2027, 6, 1));
        let expected = [
            at(2027, 2, 28),
            at(2027, 3, 31),
            at(2027, 4, 30),
            at(2027, 5, 31),
        ];
        assert_eq!(found, expected);
    }

    #[test]
    fn a_yearly_meeting_on_the_29th_of_february_ends() {
        let found = rule("yearly").occurrences(at(2028, 2, 29), at(2032, 3, 1));
        assert_eq!(found[0], at(2029, 2, 28));
        assert_eq!(found[3], at(2032, 2, 29));
        assert_eq!(found.len(), 4);
    }

    #[test]
    fn every_start_day_of_a_leap_year_ends_for_every_frequency() {
        for freq in ["daily", "weekly", "monthly", "yearly", "outra"] {
            for day in 0..366 {
                let start = at(2028, 1, 1) + Duration::days(day);
                let found = rule(freq).occurrences(start, start + Duration::days(183));
                assert!(found.len() <= 183, "{freq} {start}");
                assert!(found.windows(2).all(|w| w[0] < w[1]), "{freq} {start}");
            }
        }
    }

    #[test]
    fn weekly_follows_the_chosen_days_and_until_stops_it() {
        let weekly = Rule {
            byday: Some("MON,WED"),
            until: NaiveDate::from_ymd_opt(2027, 1, 11),
            ..rule("weekly")
        };
        // 2027-01-04 é segunda-feira.
        let found = weekly.occurrences(at(2027, 1, 4), at(2027, 6, 1));
        assert_eq!(found, [at(2027, 1, 6), at(2027, 1, 11)]);
    }

    #[test]
    fn count_gives_that_many_children() {
        let three = Rule {
            count: Some(3),
            ..rule("daily")
        };
        assert_eq!(three.occurrences(at(2027, 1, 1), at(2027, 6, 1)).len(), 3);
    }
}
