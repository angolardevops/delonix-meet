//! Caso de uso das estatísticas de uma organização.

use delonix_meet_core::DomainError;
use delonix_meet_domain::organization::stats as rules;
use delonix_meet_facade::stats::{OrgStats, Organizer, Stats, WeekBucket};
use delonix_meet_facade::Caller;

pub struct StatsService<R> {
    pub repository: R,
}

fn whole(value: Option<f64>) -> Option<i64> {
    value.map(|v| v.round() as i64)
}

fn dto(o: rules::Overview) -> OrgStats {
    let q = o.quality;
    OrgStats {
        meetings_30d: o.current.meetings,
        meeting_minutes_30d: o.current.minutes,
        active_users_30d: o.current.active_users,
        members_total: o.members,
        recordings_total: o.recordings,
        recordings_bytes: o.recordings_bytes,
        video_30d: o.video,
        voice_30d: o.voice,
        avg_duration_min: o.current.average_minutes(),
        top_organizers: o
            .top_organizers
            .into_iter()
            .map(|(username, count)| Organizer { username, count })
            .collect(),
        meetings_per_week: o
            .weeks
            .into_iter()
            .map(|(week_start, count, minutes)| WeekBucket {
                week_start,
                count,
                minutes,
            })
            .collect(),
        quality_samples_30d: q.samples,
        avg_rtt_ms: whole(q.rtt_ms),
        avg_loss_pct: (q.loss_pct.unwrap_or(0.0) * 10.0).round() / 10.0,
        pct_good: whole(q.good_pct).unwrap_or(0),
        pct_poor: whole(q.poor_pct).unwrap_or(0),
        avg_score: whole(q.score),
        pct_low_score: whole(q.low_score_pct),
        pct_turn_relay: whole(q.turn_relay_pct),
        pct_cpu_limited: whole(q.cpu_limited_pct),
        meetings_prev_30d: o.previous.meetings,
        meeting_minutes_prev_30d: o.previous.minutes,
        active_users_prev_30d: o.previous.active_users,
    }
}

impl<R: rules::StatsRepository> Stats for StatsService<R> {
    async fn overview(&self, caller: &Caller) -> Result<OrgStats, DomainError> {
        self.repository.overview(caller.org_id()).await.map(dto)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_samples_reads_as_unknown_and_no_meetings_as_zero_minutes() {
        let empty = dto(rules::Overview::default());
        assert_eq!((empty.avg_duration_min, empty.pct_good), (0, 0));
        assert_eq!((empty.avg_score, empty.avg_rtt_ms), (None, None));
    }

    #[test]
    fn averages_are_rounded() {
        let stats = dto(rules::Overview {
            current: rules::Period {
                meetings: 2,
                minutes: 75,
                active_users: 3,
            },
            quality: rules::Quality {
                samples: 4,
                rtt_ms: Some(41.6),
                loss_pct: Some(1.26),
                score: Some(87.4),
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!((stats.avg_duration_min, stats.avg_rtt_ms), (37, Some(42)));
        assert_eq!((stats.avg_loss_pct, stats.avg_score), (1.3, Some(87)));
    }
}
