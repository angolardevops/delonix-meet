//! Casos de uso dos lugares de uma organização.

use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::organization::seats as rules;
use delonix_meet_facade::bulk::BulkItemResult;
use delonix_meet_facade::seats::{
    ReleaseSeatsReq, ReleaseSeatsResult, SeatSummary, Seats, SeatsQuery,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

/// Dias sem entrar para contar como inactivo, quando não se pede outro valor.
pub const DEFAULT_INACTIVE_DAYS: i64 = 60;

pub struct SeatService<R, A> {
    pub repository: R,
    pub audit: A,
}

/// Uma avaria não conta ao cliente o que se passou por dentro.
fn refused(id: Uuid, e: DomainError) -> BulkItemResult {
    let message = if e.kind == ErrorKind::Internal {
        tracing::error!(error = %e, "libertar lugares");
        "erro interno".to_string()
    } else {
        e.message
    };
    BulkItemResult::failed("member", id, e.code.to_string(), message)
}

impl<R: rules::SeatRepository, A: AuditSink> SeatService<R, A> {
    /// O resumo de uma organização, para quem a borda já autorizou.
    pub async fn measure(
        &self,
        org_id: Uuid,
        inactive_days: i64,
    ) -> Result<SeatSummary, DomainError> {
        let usage = self.repository.usage(org_id, inactive_days).await?;
        Ok(SeatSummary {
            limit: usage.limit,
            used: usage.used,
            available: rules::remaining(usage.used, usage.limit),
            active_this_month: usage.active_this_month,
            inactive_days,
            inactive: usage.inactive,
            owner_missing: usage.owner_missing,
        })
    }

    async fn suspend(&self, caller: &Caller, user_id: Uuid, days: i64) -> BulkItemResult {
        let (org_id, actor) = (caller.org_id(), caller.user_id());
        let changed = match self
            .repository
            .suspend_inactive(org_id, user_id, actor)
            .await
        {
            Ok(changed) => changed,
            Err(e) => return refused(user_id, e),
        };
        if changed {
            let summary = serde_json::json!(
                {"user_id": user_id, "reason": "inactive", "inactive_days": days});
            let entry = AuditEntry::new(actor.to_string(), "member.suspended", "ok")
                .in_tenant(Some(org_id.to_string()))
                .with_detail("summary", summary.to_string())
                .redacted();
            let _ = self.audit.record(&entry).await;
        }
        BulkItemResult::done("member", user_id, changed, None)
    }
}

impl<R: rules::SeatRepository, A: AuditSink> Seats for SeatService<R, A> {
    async fn summary(
        &self,
        caller: &Caller,
        query: SeatsQuery,
    ) -> Result<SeatSummary, DomainError> {
        let days = query.inactive_days.unwrap_or(DEFAULT_INACTIVE_DAYS);
        let days = rules::validate_inactive_days(days)?;
        self.measure(caller.org_id(), days).await
    }

    async fn release(
        &self,
        caller: &Caller,
        cmd: ReleaseSeatsReq,
    ) -> Result<ReleaseSeatsResult, DomainError> {
        let days = rules::validate_inactive_days(cmd.inactive_days)?;
        let mut candidates = self
            .repository
            .inactive_occupants(caller.org_id(), days)
            .await?;
        candidates.retain(|u| *u != caller.user_id());
        let mut results = Vec::new();
        if !cmd.dry_run {
            for user_id in &candidates {
                results.push(self.suspend(caller, *user_id, days).await);
            }
        }
        Ok(ReleaseSeatsResult {
            dry_run: cmd.dry_run,
            candidates,
            results,
            seats: self.measure(caller.org_id(), days).await?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeRepo {
        inactive: Vec<Uuid>,
        owner: Option<Uuid>,
        broken: Option<Uuid>,
        suspended: Mutex<Vec<Uuid>>,
    }

    #[async_trait::async_trait]
    impl rules::SeatRepository for FakeRepo {
        async fn usage(&self, _: Uuid, _: i64) -> Result<rules::SeatUsage, DomainError> {
            Ok(rules::SeatUsage {
                limit: Some(10),
                used: 4,
                ..Default::default()
            })
        }
        async fn inactive_occupants(&self, _: Uuid, _: i64) -> Result<Vec<Uuid>, DomainError> {
            Ok(self.inactive.clone())
        }
        async fn suspend_inactive(&self, _: Uuid, u: Uuid, _: Uuid) -> Result<bool, DomainError> {
            if self.owner == Some(u) {
                return Err(DomainError::conflict("role.last_owner", "sem Proprietário"));
            }
            if self.broken == Some(u) {
                return Err(DomainError::internal("ligação perdida em 10.0.0.1"));
            }
            self.suspended.lock().unwrap().push(u);
            Ok(true)
        }
    }

    fn fixture(others: usize) -> (SeatService<FakeRepo, RecordingAuditSink>, Caller) {
        let caller = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        let mut inactive: Vec<Uuid> = (0..others).map(|_| Uuid::new_v4()).collect();
        inactive.push(caller.user_id());
        let repository = FakeRepo {
            inactive,
            ..Default::default()
        };
        let audit = RecordingAuditSink::default();
        (SeatService { repository, audit }, caller)
    }

    fn ask(dry_run: bool) -> ReleaseSeatsReq {
        ReleaseSeatsReq {
            inactive_days: 60,
            dry_run,
        }
    }

    #[tokio::test]
    async fn a_dry_run_names_people_and_touches_nobody() {
        let (s, who) = fixture(2);
        let r = s.release(&who, ask(true)).await.ok().unwrap();
        assert_eq!((r.candidates.len(), r.results.len()), (2, 0));
        assert_eq!(r.seats.available, Some(6));
        assert!(s.repository.suspended.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn nobody_releases_their_own_seat_and_one_refusal_does_not_stop_the_rest() {
        let (mut s, who) = fixture(3);
        s.repository.owner = Some(s.repository.inactive[0]);
        s.repository.broken = Some(s.repository.inactive[1]);
        let last = s.repository.inactive[2];
        let r = s.release(&who, ask(false)).await.ok().unwrap();
        assert_eq!(*s.repository.suspended.lock().unwrap(), [last]);
        let codes: Vec<_> = r.results.iter().map(|i| i.code.as_deref()).collect();
        assert_eq!(codes, [Some("role.last_owner"), Some("internal"), None]);
        assert_eq!(r.results[1].message.as_deref(), Some("erro interno"));
    }

    #[tokio::test]
    async fn the_inactivity_window_has_bounds() {
        let (s, who) = fixture(1);
        let cmd = ReleaseSeatsReq {
            inactive_days: 1,
            dry_run: false,
        };
        let refused = s.release(&who, cmd).await.err().unwrap();
        assert_eq!(refused.code, "seats.invalid_inactive_days");
        assert!(s.repository.suspended.lock().unwrap().is_empty());
    }
}
