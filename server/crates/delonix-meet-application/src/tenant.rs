//! Casos de uso do operador da plataforma sobre as organizações.

use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError, ErrorKind,
};
use delonix_meet_domain::organization::{seats, tenant as rules};
use delonix_meet_facade::tenant::{
    ConcurrencyLimit, ConcurrencyLimitReq, OperatorOrgPage, OperatorOrgSummary, OperatorQuotasReq,
    SeatLimitReq, Tenants,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub struct TenantService<R, A> {
    pub repository: R,
    pub audit: A,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    name: String,
    id: Uuid,
}

/// Uma escrita que não encontrou a organização é um 404.
fn found(written: Result<bool, rules::RepositoryError>) -> Result<(), DomainError> {
    if written.map_err(boom)? {
        Ok(())
    } else {
        Err(not_found())
    }
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn not_found() -> DomainError {
    DomainError::new(ErrorKind::NotFound, "not_found", "not found")
}

fn dto(t: rules::Tenant) -> OperatorOrgSummary {
    OperatorOrgSummary {
        id: t.id,
        name: t.name,
        slug: t.slug,
        domain: t.domain,
        created_at: t.created_at,
        member_count: t.member_count,
        max_groups: t.max_groups,
        max_rooms: t.max_rooms,
        max_meetings: t.max_meetings,
        max_storage_bytes: t.max_storage_bytes,
        max_seats: t.max_seats,
        max_concurrent_participants: t.max_concurrent_participants,
    }
}

impl<R, A: AuditSink> TenantService<R, A> {
    async fn record(&self, operator: Uuid, org_id: Uuid, action: &str, summary: serde_json::Value) {
        let entry = AuditEntry::new(operator.to_string(), action, "ok")
            .in_tenant(Some(org_id.to_string()))
            .with_detail("summary", summary.to_string())
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R: rules::TenantRepository, A: AuditSink> Tenants for TenantService<R, A> {
    async fn list(&self, page: PageRequest) -> Result<OperatorOrgPage, DomainError> {
        let size = page.size();
        let cursor: Option<Cursor> = page.cursor()?;
        let after = cursor.map(|c| rules::TenantPosition {
            name: c.name,
            id: c.id,
        });
        let limit = i64::from(size) + 1;
        let rows = self.repository.list(after.as_ref(), limit).await;
        let page = Page::from_overfetch(rows.map_err(boom)?, size, |t| Cursor {
            name: t.name.to_lowercase(),
            id: t.id,
        });
        Ok(OperatorOrgPage {
            items: page.items.into_iter().map(dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn get(&self, org_id: Uuid) -> Result<OperatorOrgSummary, DomainError> {
        let tenant = self.repository.find(org_id).await.map_err(boom)?;
        tenant.map(dto).ok_or_else(not_found)
    }

    async fn set_quotas(
        &self,
        operator: Uuid,
        org_id: Uuid,
        cmd: OperatorQuotasReq,
    ) -> Result<OperatorOrgSummary, DomainError> {
        let quotas = rules::PlanQuotas {
            max_groups: cmd.max_groups,
            max_rooms: cmd.max_rooms,
            max_meetings: cmd.max_meetings,
            voice_media_backend: cmd.voice_media_backend,
            voice_did_model: cmd.voice_did_model,
        }
        .normalized();
        found(self.repository.set_quotas(org_id, &quotas).await)?;
        let summary = serde_json::json!({
            "max_groups": quotas.max_groups, "max_rooms": quotas.max_rooms,
            "max_meetings": quotas.max_meetings,
            "voice_media_backend": quotas.voice_media_backend,
            "voice_did_model": quotas.voice_did_model,
        });
        self.record(operator, org_id, "org.quotas_set", summary)
            .await;
        self.get(org_id).await
    }

    async fn set_seat_limit(
        &self,
        operator: Uuid,
        org_id: Uuid,
        cmd: SeatLimitReq,
    ) -> Result<(), DomainError> {
        let limit = seats::validate_limit(cmd.max_seats)?;
        found(self.repository.set_seat_limit(org_id, limit).await)?;
        let summary = serde_json::json!({"max_seats": limit});
        self.record(operator, org_id, "org.seat_limit_set", summary)
            .await;
        Ok(())
    }

    async fn set_concurrency(
        &self,
        operator: Uuid,
        org_id: Uuid,
        cmd: ConcurrencyLimitReq,
    ) -> Result<ConcurrencyLimit, DomainError> {
        let limit = rules::validate_concurrency(cmd.max_concurrent_participants)?;
        found(self.repository.set_concurrency(org_id, limit).await)?;
        let summary = serde_json::json!({"max_concurrent_participants": limit});
        self.record(operator, org_id, "org.concurrency_limit_set", summary)
            .await;
        Ok(ConcurrencyLimit {
            max_concurrent_participants: limit,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rules::{PlanQuotas, RepositoryError, Tenant, TenantPosition};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    struct FakeRepo(Mutex<Vec<Tenant>>);

    impl FakeRepo {
        fn change(&self, id: Uuid, f: impl FnOnce(&mut Tenant)) -> Result<bool, RepositoryError> {
            let mut rows = self.0.lock().unwrap();
            Ok(rows.iter_mut().find(|t| t.id == id).map(f).is_some())
        }
    }

    #[async_trait::async_trait]
    impl rules::TenantRepository for FakeRepo {
        async fn list(
            &self,
            after: Option<&TenantPosition>,
            limit: i64,
        ) -> Result<Vec<Tenant>, RepositoryError> {
            let rows = self.0.lock().unwrap();
            let next = |t: &&Tenant| after.is_none_or(|a| t.name.to_lowercase() > a.name);
            let page = rows.iter().filter(next).take(limit as usize);
            Ok(page.cloned().collect())
        }
        async fn find(&self, id: Uuid) -> Result<Option<Tenant>, RepositoryError> {
            let rows = self.0.lock().unwrap();
            Ok(rows.iter().find(|t| t.id == id).cloned())
        }
        async fn set_quotas(&self, id: Uuid, q: &PlanQuotas) -> Result<bool, RepositoryError> {
            self.change(id, |t| t.max_rooms = q.max_rooms)
        }
        async fn set_seat_limit(&self, id: Uuid, n: Option<i64>) -> Result<bool, RepositoryError> {
            self.change(id, |t| t.max_seats = n)
        }
        async fn set_concurrency(&self, id: Uuid, n: Option<i32>) -> Result<bool, RepositoryError> {
            self.change(id, |t| t.max_concurrent_participants = n)
        }
    }

    fn service(names: &[&str]) -> TenantService<FakeRepo, RecordingAuditSink> {
        let tenant = |name: &&str| Tenant {
            id: Uuid::new_v4(),
            name: (*name).into(),
            slug: String::new(),
            domain: String::new(),
            created_at: Utc::now(),
            member_count: 1,
            max_groups: None,
            max_rooms: Some(3),
            max_meetings: None,
            max_storage_bytes: None,
            max_seats: None,
            max_concurrent_participants: None,
        };
        TenantService {
            repository: FakeRepo(Mutex::new(names.iter().map(tenant).collect())),
            audit: RecordingAuditSink::default(),
        }
    }

    fn quotas(max_rooms: i32) -> OperatorQuotasReq {
        OperatorQuotasReq {
            max_groups: None,
            max_rooms: Some(max_rooms),
            max_meetings: None,
            voice_media_backend: None,
            voice_did_model: None,
        }
    }

    #[tokio::test]
    async fn pages_follow_each_other() {
        let s = service(&["A", "B", "C"]);
        let ask = |page_token| PageRequest {
            page_size: Some(2),
            page_token,
        };
        let first = s.list(ask(None)).await.ok().unwrap();
        let last = s.list(ask(first.next_page_token)).await.ok().unwrap();
        assert_eq!((first.items.len(), last.items.len()), (2, 1));
        assert!(last.next_page_token.is_none());
    }

    #[tokio::test]
    async fn limits_change_one_organization_only() {
        let s = service(&["A", "B"]);
        let (a, b) = {
            let rows = s.repository.0.lock().unwrap();
            (rows[0].id, rows[1].id)
        };
        let operator = Uuid::new_v4();
        let changed = s.set_quotas(operator, a, quotas(-1)).await.ok().unwrap();
        assert_eq!(changed.max_rooms, None);
        let seats = SeatLimitReq { max_seats: Some(9) };
        assert!(s.set_seat_limit(operator, a, seats).await.is_ok());
        let other = s.get(b).await.ok().unwrap();
        assert_eq!((other.max_rooms, other.max_seats), (Some(3), None));
    }

    #[tokio::test]
    async fn an_unknown_organization_is_not_found() {
        let (s, operator, nobody) = (service(&["A"]), Uuid::new_v4(), Uuid::new_v4());
        let seats = SeatLimitReq { max_seats: None };
        let concurrency = ConcurrencyLimitReq {
            max_concurrent_participants: Some(5),
        };
        for refused in [
            s.get(nobody).await.err(),
            s.set_quotas(operator, nobody, quotas(1)).await.err(),
            s.set_seat_limit(operator, nobody, seats).await.err(),
            s.set_concurrency(operator, nobody, concurrency).await.err(),
        ] {
            assert_eq!(refused.unwrap().code, "not_found");
        }
    }
}
