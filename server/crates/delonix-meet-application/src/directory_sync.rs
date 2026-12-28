//! Casos de uso da sincronização de membros pelo directório da empresa.

use delonix_meet_core::DomainError;
use delonix_meet_domain::organization::directory_sync as rules;
use delonix_meet_facade::directory_sync::{
    DirectorySync, EnrolMember, ScimTokenResp, SyncPage, SyncQuery, SyncedMember,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct DirectorySyncService<R, M, S, A> {
    pub repository: R,
    pub members: M,
    pub sessions: S,
    pub audit: A,
    pub public_url: Option<String>,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn dto(m: rules::SyncedMember) -> SyncedMember {
    SyncedMember {
        id: m.id,
        email: m.email,
        username: m.username,
        external_id: m.external_id,
        active: m.active,
    }
}

impl<R, M, S, A: AuditSink> DirectorySyncService<R, M, S, A> {
    async fn record(&self, caller: &Caller, action: &str, summary: String) {
        let entry = AuditEntry::new(caller.user_id().to_string(), action, "ok")
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R, M, S, A> DirectorySync for DirectorySyncService<R, M, S, A>
where
    R: rules::DirectorySyncRepository,
    M: rules::SyncedMembership,
    S: rules::SessionEnder,
    A: AuditSink,
{
    async fn list(&self, caller: &Caller, query: SyncQuery) -> Result<SyncPage, DomainError> {
        let (org_id, email) = (caller.org_id(), query.email.as_deref());
        let total = self.members.total(org_id, email).await?;
        let rows = self
            .members
            .page(org_id, email, query.offset, query.limit)
            .await?;
        Ok(SyncPage {
            total,
            items: rows.into_iter().map(dto).collect(),
        })
    }

    async fn get(&self, caller: &Caller, id: Uuid) -> Result<SyncedMember, DomainError> {
        let found = self.members.find(caller.org_id(), id).await?;
        found.map(dto).ok_or_else(rules::not_found)
    }

    async fn enrol(&self, caller: &Caller, cmd: EnrolMember) -> Result<SyncedMember, DomainError> {
        let member = rules::Enrolment {
            org_id: caller.org_id(),
            email: rules::validate_email(&cmd.email)?,
            name: cmd.name,
            external_id: cmd.external_id,
        };
        let id = self.members.enrol(&member).await?;
        // O `active` do pedido manda: um `false` à criação é alguém que saiu
        // antes da primeira volta do directório, e um `true` sobre quem estava
        // arquivado é uma readmissão.
        self.set_active(caller, id, cmd.active).await?;
        self.record(caller, "member.scim_created", id.to_string())
            .await;
        self.get(caller, id).await
    }

    async fn set_active(&self, caller: &Caller, id: Uuid, active: bool) -> Result<(), DomainError> {
        let org_id = caller.org_id();
        if active {
            let back = self.members.readmit(org_id, id).await;
            if back.map_err(rules::readmission_refused)? {
                self.record(caller, "member.scim_reactivated", id.to_string())
                    .await;
            }
        } else if self.members.suspend(org_id, id).await? {
            // Uma pessoa suspensa não pode continuar a usar as sessões que tem
            // abertas — era a diferença entre «saiu» e «saiu mesmo».
            self.sessions.end_all(id).await;
            self.record(caller, "member.scim_exit", id.to_string())
                .await;
        }
        Ok(())
    }

    async fn rename(&self, _: &Caller, id: Uuid, name: String) -> Result<(), DomainError> {
        match rules::clean_name(&name) {
            Some(name) => self.repository.rename(id, &name).await.map_err(boom),
            None => Ok(()),
        }
    }

    async fn rotate_token(&self, caller: &Caller) -> Result<ScimTokenResp, DomainError> {
        let new = rules::SyncToken::generate();
        self.repository
            .store_token(caller.org_id(), &new)
            .await
            .map_err(boom)?;
        self.record(caller, "org.scim_token_rotated", new.prefix.clone())
            .await;
        let base = self.public_url.as_deref().unwrap_or_default();
        Ok(ScimTokenResp {
            token: new.token,
            prefix: new.prefix,
            base_url: format!("{base}/scim/v2"),
        })
    }

    async fn identify(&self, token: String) -> Result<Option<Uuid>, DomainError> {
        match rules::token_hash(&token) {
            Some(hash) => self.repository.organization_of(&hash).await.map_err(boom),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rules::RepositoryError;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    /// Um membro, e o que lhe aconteceu.
    struct World {
        member: Mutex<rules::SyncedMember>,
        left_by_admin: bool,
        foreign: bool,
        token: Mutex<Option<(Uuid, String)>>,
        sessions_ended: Mutex<usize>,
        lookups: Mutex<usize>,
    }

    impl World {
        fn new(active: bool) -> Self {
            Self {
                member: Mutex::new(rules::SyncedMember {
                    id: Uuid::new_v4(),
                    email: "ana@kaeso.ao".into(),
                    username: "Ana".into(),
                    external_id: None,
                    active,
                }),
                left_by_admin: false,
                foreign: false,
                token: Mutex::default(),
                sessions_ended: Mutex::default(),
                lookups: Mutex::default(),
            }
        }
        fn flip(&self, to: bool) -> bool {
            std::mem::replace(&mut self.member.lock().unwrap().active, to) != to
        }
    }

    #[async_trait::async_trait]
    impl rules::SyncedMembership for &World {
        async fn find(
            &self,
            _: Uuid,
            id: Uuid,
        ) -> Result<Option<rules::SyncedMember>, DomainError> {
            let m = self.member.lock().unwrap().clone();
            Ok((m.id == id).then_some(m))
        }
        async fn page(
            &self,
            _: Uuid,
            _: Option<&str>,
            _: i64,
            limit: i64,
        ) -> Result<Vec<rules::SyncedMember>, DomainError> {
            let m = self.member.lock().unwrap().clone();
            Ok(vec![m].into_iter().take(limit as usize).collect())
        }
        async fn total(&self, _: Uuid, _: Option<&str>) -> Result<i64, DomainError> {
            Ok(500)
        }
        async fn enrol(&self, _: &rules::Enrolment) -> Result<Uuid, DomainError> {
            if self.foreign {
                return Err(rules::foreign_account());
            }
            Ok(self.member.lock().unwrap().id)
        }
        async fn suspend(&self, _: Uuid, _: Uuid) -> Result<bool, DomainError> {
            Ok(self.flip(false))
        }
        async fn readmit(&self, _: Uuid, _: Uuid) -> Result<bool, DomainError> {
            if self.left_by_admin {
                return Err(DomainError::precondition("member.not_reactivatable", "não"));
            }
            Ok(self.flip(true))
        }
    }

    #[async_trait::async_trait]
    impl rules::DirectorySyncRepository for &World {
        async fn organization_of(&self, hash: &str) -> Result<Option<Uuid>, RepositoryError> {
            *self.lookups.lock().unwrap() += 1;
            let token = self.token.lock().unwrap().clone();
            Ok(token.filter(|t| t.1 == hash).map(|t| t.0))
        }
        async fn store_token(
            &self,
            org_id: Uuid,
            token: &rules::SyncToken,
        ) -> Result<(), RepositoryError> {
            *self.token.lock().unwrap() = Some((org_id, token.hash.clone()));
            Ok(())
        }
        async fn rename(&self, _: Uuid, name: &str) -> Result<(), RepositoryError> {
            self.member.lock().unwrap().username = name.into();
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl rules::SessionEnder for &World {
        async fn end_all(&self, _: Uuid) {
            *self.sessions_ended.lock().unwrap() += 1;
        }
    }

    type Service<'a> = DirectorySyncService<&'a World, &'a World, &'a World, RecordingAuditSink>;

    fn service(world: &World) -> (Service<'_>, Caller) {
        let s = DirectorySyncService {
            repository: world,
            members: world,
            sessions: world,
            audit: RecordingAuditSink::default(),
            public_url: Some("https://meet.exemplo.ao".into()),
        };
        (s, Caller::verified(rules::DIRECTORY_ACTOR, Uuid::new_v4()))
    }

    fn ana(active: bool) -> EnrolMember {
        EnrolMember {
            email: " Ana@Kaeso.ao".into(),
            name: "Ana".into(),
            external_id: None,
            active,
        }
    }

    #[tokio::test]
    async fn leaving_ends_the_sessions_once() {
        let world = World::new(true);
        let (s, who) = service(&world);
        let left = s.enrol(&who, ana(false)).await.ok().unwrap();
        assert!(!left.active);
        s.set_active(&who, left.id, false).await.unwrap();
        assert_eq!(*world.sessions_ended.lock().unwrap(), 1);
        s.set_active(&who, left.id, true).await.unwrap();
        assert!(s.get(&who, left.id).await.ok().unwrap().active);
        assert_eq!(*world.sessions_ended.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn the_directory_neither_captures_accounts_nor_undoes_an_admin() {
        let mut world = World::new(false);
        world.left_by_admin = true;
        let (s, who) = service(&world);
        let refused = s.enrol(&who, ana(true)).await.err().unwrap();
        assert_eq!(refused.code, "directory_sync.readmission_refused");
        world.foreign = true;
        let (s, who) = service(&world);
        let refused = s.enrol(&who, ana(true)).await.err().unwrap();
        assert_eq!(refused.code, "directory_sync.foreign_account");
        assert!(!world.member.lock().unwrap().active);
    }

    #[tokio::test]
    async fn rotating_the_token_shuts_out_the_old_one() {
        let world = World::new(true);
        let (s, who) = service(&world);
        let first = s.rotate_token(&who).await.ok().unwrap();
        assert_eq!(first.base_url, "https://meet.exemplo.ao/scim/v2");
        let org = s.identify(first.token.clone()).await.unwrap();
        assert_eq!(org, Some(who.org_id()));
        let second = s.rotate_token(&who).await.ok().unwrap();
        assert_eq!(s.identify(first.token).await.unwrap(), None);
        assert!(s.identify(second.token).await.unwrap().is_some());
        // Um token de outra superfície nem chega à base.
        let before = *world.lookups.lock().unwrap();
        assert_eq!(s.identify("dlxo_abc".into()).await.unwrap(), None);
        assert_eq!(*world.lookups.lock().unwrap(), before);
    }

    #[tokio::test]
    async fn the_total_is_the_organisation_and_an_empty_name_changes_nothing() {
        let world = World::new(true);
        let (s, who) = service(&world);
        let query = SyncQuery {
            email: None,
            offset: 0,
            limit: 1,
        };
        let page = s.list(&who, query).await.ok().unwrap();
        assert_eq!((page.total, page.items.len()), (500, 1));
        s.rename(&who, page.items[0].id, "   ".into())
            .await
            .unwrap();
        assert_eq!(world.member.lock().unwrap().username, "Ana");
    }
}
