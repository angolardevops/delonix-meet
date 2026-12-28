//! Caso de uso do directório: pesquisar as pessoas da organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use delonix_meet_domain::organization::directory as rules;
use delonix_meet_facade::directory::{
    Directory, DirectoryCounts, DirectoryEntry, DirectoryGroup, DirectoryPage, ListDirectory,
    UsersQuery,
};
use delonix_meet_facade::Caller;
use rules::DirectoryGrouping;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub struct DirectoryService<R> {
    pub reader: R,
}

/// Cursor de keyset. `fp` prende-o à pesquisa que o criou.
#[derive(Serialize, Deserialize)]
struct Cursor {
    text: String,
    at: DateTime<Utc>,
    id: Uuid,
    fp: String,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn refuse(code: &'static str, field: &str, msg: &str) -> DomainError {
    DomainError::invalid(code, msg).with_field(field, msg)
}

fn fingerprint(q: &UsersQuery) -> String {
    delonix_meet_core::crypto::sha256_hex(format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}",
        q.q, q.filters, q.order_by, q.department_id, q.role_id
    ))[..16]
        .to_string()
}

fn entry(e: rules::DirectoryEntry) -> DirectoryEntry {
    DirectoryEntry {
        kind: e.kind,
        id: e.id,
        user_id: e.user_id,
        invitation_id: e.invitation_id,
        name: e.name,
        email: e.email,
        role_id: e.role_id,
        role_name: e.role_name,
        role_key: e.role_key,
        department_id: e.department_id,
        department_name: e.department_name,
        origin: e.origin,
        status: e.status,
        suspension_reason: e.suspension_reason,
        last_access_at: e.last_access_at,
        expires_at: e.expires_at,
        created_at: e.created_at,
    }
}

/// O grupo, com os parâmetros que o abrem.
fn group(by: DirectoryGrouping, bucket: rules::DirectoryBucket) -> DirectoryGroup {
    let open = match (by, &bucket.key) {
        (DirectoryGrouping::Department, Some(k)) => serde_json::json!({"department_id": k}),
        (DirectoryGrouping::Department, None) => {
            serde_json::json!({"filters": "without_department"})
        }
        (DirectoryGrouping::Role, k) => serde_json::json!({"role_id": k}),
        (DirectoryGrouping::Status, Some(k)) => serde_json::json!({"filters": k}),
        (DirectoryGrouping::Origin, Some(k)) => {
            serde_json::json!({"filters": format!("origin_{k}")})
        }
        _ => serde_json::Value::Null,
    };
    DirectoryGroup {
        key: bucket.key,
        label: bucket.label,
        count: bucket.count,
        open,
    }
}

fn filter_of(cmd: &ListDirectory) -> Result<rules::DirectoryFilter, DomainError> {
    let q = &cmd.query;
    if q.filter.as_deref().is_some_and(|f| !f.trim().is_empty()) {
        return Err(refuse(
            "search.filter_unsupported",
            "filter",
            "o domínio `filter` chega com o motor de pesquisa (ADR-0007); use `filters` e `q`",
        ));
    }
    let mut filter = rules::DirectoryFilter::parse(
        q.q.as_deref().unwrap_or(""),
        q.filters.as_deref().unwrap_or(""),
    )?;
    filter.department_id = q.department_id;
    filter.role_id = q.role_id;
    filter.restrict_to(cmd.restricted_to_department)?;
    Ok(filter)
}

impl<R: rules::DirectoryReader> Directory for DirectoryService<R> {
    async fn list(
        &self,
        caller: &Caller,
        cmd: ListDirectory,
    ) -> Result<DirectoryPage, DomainError> {
        let org_id = caller.org_id();
        let filter = filter_of(&cmd)?;
        let q = &cmd.query;
        let order = rules::DirectoryOrder::parse(q.order_by.as_deref().unwrap_or("name"))?;
        let by = DirectoryGrouping::parse(q.group_by.as_deref().unwrap_or(""))?;
        let page = PageRequest {
            page_size: q.page_size,
            page_token: q.page_token.clone(),
        };
        let size = page.size();
        let fp = fingerprint(q);
        let cursor: Option<Cursor> = page.cursor()?;
        if cursor.as_ref().is_some_and(|c| c.fp != fp) {
            return Err(refuse(
                "search.page_token_mismatch",
                "page_token",
                "o page_token é de outra pesquisa",
            ));
        }
        let after = cursor.map(|c| rules::DirectoryPosition {
            text: c.text,
            at: c.at,
            id: c.id,
        });
        let limit = i64::from(size) + 1;
        let rows = self
            .reader
            .page(org_id, &filter, order, after.as_ref(), limit)
            .await
            .map_err(boom)?;
        let page = delonix_meet_core::page::Page::from_overfetch(rows, size, |last| Cursor {
            text: last.name.to_lowercase(),
            at: last.last_access_at.unwrap_or(DateTime::<Utc>::MIN_UTC),
            id: last.id,
            fp: fp.clone(),
        });
        let totals = self.reader.totals(org_id, &filter).await.map_err(boom)?;
        let groups = match by {
            None => None,
            Some(by) => {
                let buckets = self
                    .reader
                    .groups(org_id, &filter, by)
                    .await
                    .map_err(boom)?;
                Some(buckets.into_iter().map(|b| group(by, b)).collect())
            }
        };
        Ok(DirectoryPage {
            items: page.items.into_iter().map(entry).collect(),
            next_page_token: page.next_page_token,
            total: totals.matching,
            total_kind: "exact",
            counts: DirectoryCounts {
                active: totals.active,
                invited: totals.invited,
                suspended: totals.suspended,
            },
            groups,
            restricted_to_department: cmd.restricted_to_department,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rules::{
        DirectoryBucket, DirectoryFilter, DirectoryOrder, DirectoryPosition, DirectoryTotals,
        RepositoryError,
    };
    use std::sync::Mutex;

    /// Pessoas por ordem; guarda o filtro que recebeu.
    #[derive(Default)]
    struct FakeReader {
        people: Vec<rules::DirectoryEntry>,
        asked: Mutex<Vec<(Uuid, DirectoryFilter)>>,
    }

    #[async_trait::async_trait]
    impl rules::DirectoryReader for FakeReader {
        async fn page(
            &self,
            org_id: Uuid,
            filter: &DirectoryFilter,
            _: DirectoryOrder,
            after: Option<&DirectoryPosition>,
            limit: i64,
        ) -> Result<Vec<rules::DirectoryEntry>, RepositoryError> {
            self.asked.lock().unwrap().push((org_id, filter.clone()));
            let rest = self
                .people
                .iter()
                .filter(|p| after.is_none_or(|a| p.name > a.text));
            Ok(rest.take(limit as usize).cloned().collect())
        }
        async fn totals(
            &self,
            _: Uuid,
            _: &DirectoryFilter,
        ) -> Result<DirectoryTotals, RepositoryError> {
            Ok(DirectoryTotals {
                matching: self.people.len() as i64,
                ..DirectoryTotals::default()
            })
        }
        async fn groups(
            &self,
            _: Uuid,
            _: &DirectoryFilter,
            _: DirectoryGrouping,
        ) -> Result<Vec<DirectoryBucket>, RepositoryError> {
            Ok(vec![DirectoryBucket {
                key: None,
                label: None,
                count: 2,
            }])
        }
    }

    fn person(name: &str) -> rules::DirectoryEntry {
        rules::DirectoryEntry {
            kind: "member".into(),
            id: Uuid::new_v4(),
            user_id: None,
            invitation_id: None,
            name: name.into(),
            email: format!("{name}@kaeso.ao"),
            role_id: Uuid::new_v4(),
            role_name: "Membro".into(),
            role_key: None,
            department_id: None,
            department_name: None,
            origin: "manual".into(),
            status: "active".into(),
            suspension_reason: None,
            last_access_at: None,
            expires_at: None,
            created_at: Utc::now(),
        }
    }

    fn service(names: &[&str]) -> DirectoryService<FakeReader> {
        DirectoryService {
            reader: FakeReader {
                people: names.iter().map(|n| person(n)).collect(),
                ..FakeReader::default()
            },
        }
    }

    fn caller() -> Caller {
        Caller::verified(Uuid::new_v4(), Uuid::new_v4())
    }

    fn pages_of(size: u32, token: Option<String>, q: &str) -> ListDirectory {
        ListDirectory {
            query: UsersQuery {
                q: Some(q.into()),
                page_size: Some(size),
                page_token: token,
                ..UsersQuery::default()
            },
            restricted_to_department: None,
        }
    }

    #[tokio::test]
    async fn pages_follow_each_other_and_a_token_belongs_to_its_search() {
        let (s, who) = (service(&["ana", "bia", "carla"]), caller());
        let first = s.list(&who, pages_of(2, None, "")).await.ok().unwrap();
        assert_eq!((first.items.len(), first.total), (2, 3));
        let token = first.next_page_token;
        let other = s.list(&who, pages_of(2, token.clone(), "x")).await;
        assert_eq!(other.err().unwrap().code, "search.page_token_mismatch");
        let last = s.list(&who, pages_of(2, token, "")).await.ok().unwrap();
        assert_eq!(last.items[0].name, "carla");
        assert!(last.next_page_token.is_none());
    }

    #[tokio::test]
    async fn a_department_manager_only_reads_their_own() {
        let (s, who, own) = (service(&["ana"]), caller(), Uuid::new_v4());
        let mut cmd = pages_of(10, None, "");
        cmd.restricted_to_department = Some(own);
        let page = s.list(&who, cmd).await.ok().unwrap();
        assert_eq!(page.restricted_to_department, Some(own));

        let mut cmd = pages_of(10, None, "");
        cmd.restricted_to_department = Some(own);
        cmd.query.department_id = Some(Uuid::new_v4());
        let refused = s.list(&who, cmd).await.err().unwrap();
        assert_eq!(refused.code, "authz.missing_capability");

        let asked = s.reader.asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(
            (asked[0].0, asked[0].1.department_id),
            (who.org_id(), Some(own))
        );
    }

    #[tokio::test]
    async fn the_search_domain_is_refused_until_there_is_an_engine() {
        let mut cmd = pages_of(10, None, "");
        cmd.query.filter = Some("[]".into());
        let refused = service(&[]).list(&caller(), cmd).await.err().unwrap();
        assert_eq!(refused.code, "search.filter_unsupported");
    }

    #[tokio::test]
    async fn groups_say_how_to_open_them() {
        let mut cmd = pages_of(10, None, "");
        cmd.query.group_by = Some("department".into());
        let page = service(&[]).list(&caller(), cmd).await.ok().unwrap();
        let groups = page.groups.unwrap();
        assert_eq!(
            groups[0].open,
            serde_json::json!({"filters": "without_department"})
        );
    }
}
