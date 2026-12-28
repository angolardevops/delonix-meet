//! Casos de uso dos departamentos de uma organização.

use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::organization::department as rules;
use delonix_meet_facade::department::{Department, DepartmentPage, DepartmentReq, Departments};
use delonix_meet_facade::Caller;
use seiva_core::ports::{AuditEntry, AuditSink};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub struct DepartmentService<R, A> {
    pub repository: R,
    pub audit: A,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    name: String,
    id: Uuid,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn dto(d: rules::Department) -> Department {
    Department {
        id: d.id,
        org_id: d.org_id,
        name: d.name,
        source: d.source,
        created_at: d.created_at,
        updated_at: d.updated_at,
        member_count: d.member_count,
    }
}

impl<R: rules::DepartmentRepository, A: AuditSink> DepartmentService<R, A> {
    async fn load(&self, org_id: Uuid, id: Uuid) -> Result<rules::Department, DomainError> {
        let found = self.repository.find(org_id, id).await.map_err(boom)?;
        found.ok_or_else(|| DomainError::not_found("department.not_found"))
    }

    async fn record(&self, caller: &Caller, action: &str, summary: serde_json::Value) {
        let entry = AuditEntry::new(caller.user_id().to_string(), action, "ok")
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", summary.to_string())
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R: rules::DepartmentRepository, A: AuditSink> Departments for DepartmentService<R, A> {
    async fn list(
        &self,
        caller: &Caller,
        page: PageRequest,
    ) -> Result<DepartmentPage, DomainError> {
        let size = page.size();
        let cursor: Option<Cursor> = page.cursor()?;
        let after = cursor.map(|c| rules::DepartmentPosition {
            name: c.name,
            id: c.id,
        });
        let limit = i64::from(size) + 1;
        let rows = self
            .repository
            .list(caller.org_id(), after.as_ref(), limit)
            .await
            .map_err(boom)?;
        let page = Page::from_overfetch(rows, size, |d| Cursor {
            name: d.name.to_lowercase(),
            id: d.id,
        });
        Ok(DepartmentPage {
            items: page.items.into_iter().map(dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn get(&self, caller: &Caller, id: Uuid) -> Result<Department, DomainError> {
        self.load(caller.org_id(), id).await.map(dto)
    }

    async fn create(&self, caller: &Caller, cmd: DepartmentReq) -> Result<Department, DomainError> {
        let name = rules::validate_name(&cmd.name)?;
        let id = self.repository.insert(caller.org_id(), &name).await?;
        let summary = serde_json::json!({"department_id": id, "name": name});
        self.record(caller, "department.created", summary).await;
        self.get(caller, id).await
    }

    async fn rename(
        &self,
        caller: &Caller,
        id: Uuid,
        cmd: DepartmentReq,
    ) -> Result<Department, DomainError> {
        let before = self.load(caller.org_id(), id).await?;
        before.ensure_editable("vem do Odoo — muda-se lá")?;
        let name = rules::validate_name(&cmd.name)?;
        self.repository.rename(caller.org_id(), id, &name).await?;
        let summary =
            serde_json::json!({"department_id": id, "before": before.name, "after": name});
        self.record(caller, "department.renamed", summary).await;
        self.get(caller, id).await
    }

    async fn delete(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError> {
        let org_id = caller.org_id();
        let before = self.load(org_id, id).await?;
        before.ensure_editable("vem do Odoo — sai quando sair lá")?;
        let pinned = self.repository.scopes_a_role(org_id, id).await;
        if pinned.map_err(boom)? {
            return Err(DomainError::conflict(
                "department.in_use_by_role",
                "há papéis com âmbito neste departamento",
            ));
        }
        let cleared = self.repository.delete(org_id, id).await.map_err(boom)?;
        let summary = serde_json::json!(
            {"department_id": id, "name": before.name, "members_cleared": cleared});
        self.record(caller, "department.deleted", summary).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rules::RepositoryError;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeRepo {
        rows: Mutex<Vec<rules::Department>>,
        pinned: bool,
    }

    impl FakeRepo {
        fn of(&self, org_id: Uuid) -> Vec<rules::Department> {
            let rows = self.rows.lock().unwrap();
            rows.iter()
                .filter(|d| d.org_id == org_id)
                .cloned()
                .collect()
        }
    }

    #[async_trait::async_trait]
    impl rules::DepartmentRepository for FakeRepo {
        async fn list(
            &self,
            org_id: Uuid,
            after: Option<&rules::DepartmentPosition>,
            limit: i64,
        ) -> Result<Vec<rules::Department>, RepositoryError> {
            let next = |d: &rules::Department| after.is_none_or(|a| d.name.to_lowercase() > a.name);
            let rows = self.of(org_id).into_iter().filter(next);
            Ok(rows.take(limit as usize).collect())
        }
        async fn find(
            &self,
            org_id: Uuid,
            id: Uuid,
        ) -> Result<Option<rules::Department>, RepositoryError> {
            Ok(self.of(org_id).into_iter().find(|d| d.id == id))
        }
        async fn insert(&self, org_id: Uuid, name: &str) -> Result<Uuid, DomainError> {
            let new = department(org_id, name, "manual");
            let id = new.id;
            self.rows.lock().unwrap().push(new);
            Ok(id)
        }
        async fn rename(&self, _: Uuid, id: Uuid, name: &str) -> Result<(), DomainError> {
            let mut rows = self.rows.lock().unwrap();
            rows.iter_mut().find(|d| d.id == id).unwrap().name = name.into();
            Ok(())
        }
        async fn scopes_a_role(&self, _: Uuid, _: Uuid) -> Result<bool, RepositoryError> {
            Ok(self.pinned)
        }
        async fn delete(&self, _: Uuid, id: Uuid) -> Result<u64, RepositoryError> {
            self.rows.lock().unwrap().retain(|d| d.id != id);
            Ok(3)
        }
    }

    fn department(org_id: Uuid, name: &str, source: &str) -> rules::Department {
        rules::Department {
            id: Uuid::new_v4(),
            org_id,
            name: name.into(),
            source: source.into(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            member_count: 0,
        }
    }

    fn service() -> DepartmentService<FakeRepo, RecordingAuditSink> {
        DepartmentService {
            repository: FakeRepo::default(),
            audit: RecordingAuditSink::default(),
        }
    }

    fn caller() -> Caller {
        Caller::verified(Uuid::new_v4(), Uuid::new_v4())
    }

    fn named(name: &str) -> DepartmentReq {
        DepartmentReq { name: name.into() }
    }

    #[tokio::test]
    async fn a_department_is_created_renamed_and_deleted() {
        let (s, who) = (service(), caller());
        let made = s.create(&who, named(" Vendas ")).await.ok().unwrap();
        assert_eq!(made.name, "Vendas");
        let renamed = s.rename(&who, made.id, named("Compras")).await;
        assert_eq!(renamed.ok().unwrap().name, "Compras");
        assert!(s.delete(&who, made.id).await.is_ok());
        let gone = s.get(&who, made.id).await.err().unwrap();
        assert_eq!(gone.code, "department.not_found");
    }

    #[tokio::test]
    async fn another_organization_does_not_see_or_touch_it() {
        let (s, owner, stranger) = (service(), caller(), caller());
        let id = s.create(&owner, named("Vendas")).await.ok().unwrap().id;
        for refused in [
            s.get(&stranger, id).await.err(),
            s.rename(&stranger, id, named("X")).await.err(),
            s.delete(&stranger, id).await.err(),
        ] {
            assert_eq!(refused.unwrap().code, "department.not_found");
        }
        assert_eq!(s.get(&owner, id).await.ok().unwrap().name, "Vendas");
    }

    #[tokio::test]
    async fn an_odoo_department_and_one_a_role_depends_on_stay() {
        let (mut s, who) = (service(), caller());
        let managed = department(who.org_id(), "RH", "odoo");
        let id = managed.id;
        s.repository.rows.lock().unwrap().push(managed);
        for refused in [
            s.rename(&who, id, named("X")).await.err(),
            s.delete(&who, id).await.err(),
        ] {
            assert_eq!(refused.unwrap().code, "department.managed_by_odoo");
        }
        let id = s.create(&who, named("Vendas")).await.ok().unwrap().id;
        s.repository.pinned = true;
        let refused = s.delete(&who, id).await.err().unwrap();
        assert_eq!(refused.code, "department.in_use_by_role");
        assert_eq!(s.repository.of(who.org_id()).len(), 2);
    }

    #[tokio::test]
    async fn pages_follow_each_other() {
        let (s, who) = (service(), caller());
        for name in ["A", "B", "C"] {
            assert!(s.create(&who, named(name)).await.is_ok());
        }
        let ask = |page_token| PageRequest {
            page_size: Some(2),
            page_token,
        };
        let first = s.list(&who, ask(None)).await.ok().unwrap();
        assert_eq!(first.items.len(), 2);
        let last = s.list(&who, ask(first.next_page_token)).await.ok().unwrap();
        assert_eq!((last.items.len(), last.items[0].name.as_str()), (1, "C"));
        assert!(last.next_page_token.is_none());
    }
}
