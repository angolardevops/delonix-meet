//! Casos de uso das páginas de emissão: gerir, começar e acabar uma emissão, e
//! decidir o que um espectador pode ver.

use chrono::{DateTime, Utc};
use delonix_meet_core::{
    crypto,
    page::{Page, PageRequest},
    DomainError, ErrorKind,
};
use delonix_meet_domain::content::live_page as rules;
use delonix_meet_facade::live_page::{
    CreateLivePageReq, LivePage, LivePagePage, LivePages, LiveRun, UpdateLivePageReq,
    WatchLivePage, NOT_FOUND, SIGN_IN_REQUIRED,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::{AuditEntry, AuditSink, IdGenerator};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct Cursor {
    at: DateTime<Utc>,
    id: Uuid,
}

pub struct LivePageService<R, M, A, G> {
    pub repository: R,
    pub membership: M,
    pub audit: A,
    pub ids: G,
}

fn to_dto(p: rules::LivePage, now: DateTime<Utc>) -> LivePage {
    let state = p.state(now);
    LivePage {
        id: p.id,
        org_id: p.org_id,
        slug: p.slug,
        title: p.title,
        visibility: p.visibility.as_str().to_string(),
        state: state.as_str().to_string(),
        created_by: p.created_by,
        created_at: p.created_at,
        started_at: p.started_at,
        ended_at: p.ended_at,
    }
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn missing() -> DomainError {
    DomainError::not_found(NOT_FOUND)
}

impl<R, M, A, G> LivePageService<R, M, A, G>
where
    R: rules::LivePageRepository,
    M: rules::Membership,
    A: AuditSink,
    G: IdGenerator,
{
    async fn record(&self, caller: &Caller, action: &str, summary: String) {
        let entry = AuditEntry::new(caller.user_id().to_string(), action, "ok")
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }

    async fn on_air_or_missing(&self, caller: &Caller, id: Uuid) -> DomainError {
        match self.repository.get(caller.org_id(), id).await {
            Ok(Some(_)) => DomainError::conflict("live.page.on_air", "esta página já está no ar"),
            Ok(None) => missing(),
            Err(e) => boom(e),
        }
    }

    /// O que vê quem abriu o link. `viewer` é a pessoa com sessão, se houver.
    pub async fn watch(
        &self,
        slug: &str,
        viewer: Option<Uuid>,
        access_key: &[u8],
        now: DateTime<Utc>,
    ) -> Result<WatchLivePage, DomainError> {
        let page = self
            .repository
            .by_slug(slug)
            .await
            .map_err(boom)?
            .ok_or_else(missing)?;
        let access = match page.visibility {
            rules::Visibility::Link => rules::OPEN_ACCESS.to_string(),
            rules::Visibility::Organization => {
                let Some(user_id) = viewer else {
                    return Err(DomainError::new(
                        ErrorKind::Unauthenticated,
                        SIGN_IN_REQUIRED,
                        "esta emissão é só para membros da organização — inicie sessão",
                    ));
                };
                if !self
                    .membership
                    .is_member(page.org_id, user_id)
                    .await
                    .map_err(boom)?
                {
                    return Err(missing());
                }
                rules::sign_access(access_key, page.id, now.timestamp())
            }
        };
        let state = page.state(now);
        let playlist_url = page
            .run_id
            .filter(|_| state == rules::State::Live)
            .map(|run| {
                format!(
                    "/api/live/{}/hls/{access}/{run}/{}",
                    page.slug,
                    rules::PLAYLIST
                )
            });
        Ok(WatchLivePage {
            title: page.title,
            state: state.as_str().to_string(),
            started_at: page.started_at.filter(|_| state != rules::State::Waiting),
            playlist_url,
        })
    }

    pub async fn heartbeat(&self, run: &LiveRun) -> Result<(), DomainError> {
        self.repository
            .touch_run(run.page_id, run.run_id)
            .await
            .map_err(boom)
    }

    pub async fn end(&self, run: &LiveRun) -> Result<(), DomainError> {
        self.repository
            .end_run(run.page_id, run.run_id)
            .await
            .map_err(boom)
    }
}

impl<R, M, A, G> LivePages for LivePageService<R, M, A, G>
where
    R: rules::LivePageRepository,
    M: rules::Membership,
    A: AuditSink,
    G: IdGenerator,
{
    async fn list(
        &self,
        caller: &Caller,
        mine: bool,
        page: PageRequest,
    ) -> Result<LivePagePage, DomainError> {
        let size = page.size();
        let cursor: Option<Cursor> = page.cursor()?;
        let rows = self
            .repository
            .list(
                caller.org_id(),
                mine.then(|| caller.user_id()),
                cursor.map(|c| rules::PageCursor { at: c.at, id: c.id }),
                size as i64 + 1,
            )
            .await
            .map_err(boom)?;
        let p = Page::from_overfetch(rows, size, |c| Cursor {
            at: c.created_at,
            id: c.id,
        });
        let now = Utc::now();
        Ok(LivePagePage {
            items: p.items.into_iter().map(|x| to_dto(x, now)).collect(),
            next_page_token: p.next_page_token,
        })
    }

    async fn create(
        &self,
        caller: &Caller,
        cmd: CreateLivePageReq,
    ) -> Result<LivePage, DomainError> {
        let new = rules::NewLivePage {
            id: Uuid::from_bytes(self.ids.new_id().0),
            org_id: caller.org_id(),
            slug: crypto::random_hex(10),
            title: rules::validate_title(&cmd.title)?,
            visibility: match cmd.visibility.as_deref() {
                Some(v) => rules::Visibility::parse(v)?,
                None => rules::Visibility::Link,
            },
            created_by: caller.user_id(),
        };
        let page = self.repository.create(&new).await.map_err(boom)?;
        // O endereço não vai para a trilha: numa página `link` ele é a chave.
        self.record(
            caller,
            "live.page.created",
            format!("{} ({})", page.id, page.visibility.as_str()),
        )
        .await;
        Ok(to_dto(page, Utc::now()))
    }

    async fn update(
        &self,
        caller: &Caller,
        page_id: Uuid,
        cmd: UpdateLivePageReq,
    ) -> Result<LivePage, DomainError> {
        let title = cmd
            .title
            .as_deref()
            .map(rules::validate_title)
            .transpose()?;
        let visibility = cmd
            .visibility
            .as_deref()
            .map(rules::Visibility::parse)
            .transpose()?;
        let page = self
            .repository
            .update(caller.org_id(), page_id, title.as_deref(), visibility)
            .await
            .map_err(boom)?
            .ok_or_else(missing)?;
        self.record(
            caller,
            "live.page.updated",
            format!("{} ({})", page.id, page.visibility.as_str()),
        )
        .await;
        Ok(to_dto(page, Utc::now()))
    }

    async fn delete(&self, caller: &Caller, page_id: Uuid) -> Result<(), DomainError> {
        if !self
            .repository
            .delete_if_idle(caller.org_id(), page_id)
            .await
            .map_err(boom)?
        {
            return Err(self.on_air_or_missing(caller, page_id).await);
        }
        self.record(caller, "live.page.deleted", page_id.to_string())
            .await;
        Ok(())
    }

    async fn begin(&self, caller: &Caller, page_id: Uuid) -> Result<LiveRun, DomainError> {
        let run_id = Uuid::from_bytes(self.ids.new_id().0);
        let Some(page) = self
            .repository
            .begin_run(caller.org_id(), page_id, run_id)
            .await
            .map_err(boom)?
        else {
            return Err(self.on_air_or_missing(caller, page_id).await);
        };
        Ok(LiveRun {
            page_id: page.id,
            run_id,
            title: page.title,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seiva_core::testing::{RecordingAuditSink, SequenceIdGenerator};
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeRepo(Mutex<Vec<rules::LivePage>>);

    impl FakeRepo {
        fn find(&self, f: impl Fn(&rules::LivePage) -> bool) -> Option<rules::LivePage> {
            self.0.lock().unwrap().iter().find(|p| f(p)).cloned()
        }
    }

    #[async_trait::async_trait]
    impl rules::LivePageRepository for FakeRepo {
        async fn list(
            &self,
            org_id: Uuid,
            created_by: Option<Uuid>,
            _after: Option<rules::PageCursor>,
            limit: i64,
        ) -> Result<Vec<rules::LivePage>, rules::RepositoryError> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|p| p.org_id == org_id && created_by.is_none_or(|u| u == p.created_by))
                .take(limit as usize)
                .cloned()
                .collect())
        }
        async fn create(
            &self,
            n: &rules::NewLivePage,
        ) -> Result<rules::LivePage, rules::RepositoryError> {
            let p = rules::LivePage {
                id: n.id,
                org_id: n.org_id,
                slug: n.slug.clone(),
                title: n.title.clone(),
                visibility: n.visibility,
                created_by: n.created_by,
                created_at: Utc::now(),
                run_id: None,
                started_at: None,
                last_seen_at: None,
                ended_at: None,
            };
            self.0.lock().unwrap().push(p.clone());
            Ok(p)
        }
        async fn get(
            &self,
            org_id: Uuid,
            id: Uuid,
        ) -> Result<Option<rules::LivePage>, rules::RepositoryError> {
            Ok(self.find(|p| p.id == id && p.org_id == org_id))
        }
        async fn update(
            &self,
            org_id: Uuid,
            id: Uuid,
            title: Option<&str>,
            visibility: Option<rules::Visibility>,
        ) -> Result<Option<rules::LivePage>, rules::RepositoryError> {
            let mut all = self.0.lock().unwrap();
            let Some(p) = all.iter_mut().find(|p| p.id == id && p.org_id == org_id) else {
                return Ok(None);
            };
            if let Some(t) = title {
                p.title = t.into();
            }
            if let Some(v) = visibility {
                p.visibility = v;
            }
            Ok(Some(p.clone()))
        }
        async fn delete_if_idle(
            &self,
            org_id: Uuid,
            id: Uuid,
        ) -> Result<bool, rules::RepositoryError> {
            let mut all = self.0.lock().unwrap();
            let before = all.len();
            all.retain(|p| {
                p.id != id || p.org_id != org_id || p.state(Utc::now()) == rules::State::Live
            });
            Ok(all.len() < before)
        }
        async fn by_slug(
            &self,
            slug: &str,
        ) -> Result<Option<rules::LivePage>, rules::RepositoryError> {
            Ok(self.find(|p| p.slug == slug))
        }
        async fn by_id(&self, id: Uuid) -> Result<Option<rules::LivePage>, rules::RepositoryError> {
            Ok(self.find(|p| p.id == id))
        }
        async fn begin_run(
            &self,
            org_id: Uuid,
            id: Uuid,
            run_id: Uuid,
        ) -> Result<Option<rules::LivePage>, rules::RepositoryError> {
            let now = Utc::now();
            let mut all = self.0.lock().unwrap();
            let Some(p) = all
                .iter_mut()
                .find(|p| p.id == id && p.org_id == org_id && p.state(now) != rules::State::Live)
            else {
                return Ok(None);
            };
            (p.run_id, p.started_at) = (Some(run_id), Some(now));
            (p.last_seen_at, p.ended_at) = (Some(now), None);
            Ok(Some(p.clone()))
        }
        async fn touch_run(&self, _: Uuid, _: Uuid) -> Result<(), rules::RepositoryError> {
            Ok(())
        }
        async fn end_run(&self, id: Uuid, run_id: Uuid) -> Result<(), rules::RepositoryError> {
            for p in self.0.lock().unwrap().iter_mut() {
                if p.id == id && p.run_id == Some(run_id) {
                    p.ended_at = Some(Utc::now());
                }
            }
            Ok(())
        }
        async fn live_runs(&self, _: &[Uuid]) -> Result<Vec<Uuid>, rules::RepositoryError> {
            Ok(vec![])
        }
    }

    /// Uma só pessoa é membro.
    struct OnlyMember(Uuid);

    #[async_trait::async_trait]
    impl rules::Membership for OnlyMember {
        async fn is_member(&self, _: Uuid, user: Uuid) -> Result<bool, rules::RepositoryError> {
            Ok(user == self.0)
        }
    }

    type Service = LivePageService<FakeRepo, OnlyMember, RecordingAuditSink, SequenceIdGenerator>;
    const MEMBER: Uuid = Uuid::from_u128(7);
    const KEY: &[u8] = b"k";

    fn service() -> Service {
        LivePageService {
            repository: FakeRepo::default(),
            membership: OnlyMember(MEMBER),
            audit: RecordingAuditSink::new(),
            ids: SequenceIdGenerator::new(),
        }
    }
    fn who(org: u128) -> Caller {
        Caller::verified(MEMBER, Uuid::from_u128(org))
    }
    async fn page(s: &Service, visibility: &str) -> LivePage {
        s.create(
            &who(1),
            CreateLivePageReq {
                title: " Aula ".into(),
                visibility: Some(visibility.into()),
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_playlist_only_exists_while_live_and_changes_every_time() {
        let s = service();
        let p = page(&s, "link").await;
        let see = || s.watch(&p.slug, None, KEY, Utc::now());
        let w = see().await.unwrap();
        assert_eq!((w.state.as_str(), w.playlist_url), ("waiting", None));

        let run = s.begin(&who(1), p.id).await.unwrap();
        let first = see().await.unwrap().playlist_url.unwrap();
        assert!(first.contains("/hls/open/") && first.contains(&run.run_id.to_string()));

        s.end(&run).await.unwrap();
        let w = see().await.unwrap();
        assert_eq!((w.state.as_str(), w.playlist_url), ("ended", None));

        s.begin(&who(1), p.id).await.unwrap();
        assert_ne!(see().await.unwrap().playlist_url.unwrap(), first);
    }

    #[tokio::test]
    async fn an_organization_page_opens_only_to_members() {
        let s = service();
        let p = page(&s, "organization").await;
        let e = s.watch(&p.slug, None, KEY, Utc::now()).await.unwrap_err();
        assert_eq!(
            (e.kind, e.code),
            (ErrorKind::Unauthenticated, SIGN_IN_REQUIRED)
        );
        let stranger = Some(Uuid::from_u128(99));
        let e = s
            .watch(&p.slug, stranger, KEY, Utc::now())
            .await
            .unwrap_err();
        assert_eq!(
            e.code, NOT_FOUND,
            "não se confirma a existência a um estranho"
        );
        assert!(s
            .watch(&p.slug, Some(MEMBER), KEY, Utc::now())
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn one_page_carries_one_broadcast_and_only_for_its_organization() {
        let s = service();
        let p = page(&s, "link").await;
        assert_eq!(s.begin(&who(2), p.id).await.unwrap_err().code, NOT_FOUND);
        s.begin(&who(1), p.id).await.unwrap();
        assert_eq!(
            s.begin(&who(1), p.id).await.unwrap_err().code,
            "live.page.on_air"
        );
        assert_eq!(
            s.delete(&who(1), p.id).await.unwrap_err().code,
            "live.page.on_air"
        );
        assert_eq!(s.delete(&who(2), p.id).await.unwrap_err().code, NOT_FOUND);
    }
}
