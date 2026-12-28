//! Casos de uso dos dados da própria conta.

use chrono::Utc;
use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::identity::{
    own_account as rules, profile::canonical_locale, session::require_recent_reauth, validation,
};
use delonix_meet_facade::own_account::{OwnAccount, OwnSession, PublicAccount, UpdateMeReq};
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::account_mail::record;

pub struct OwnAccountService<R, P, C, A> {
    pub repository: R,
    pub password: P,
    pub colleagues: C,
    pub audit: A,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn dto(a: rules::PublicAccount) -> PublicAccount {
    PublicAccount {
        id: a.id,
        email: a.email,
        username: a.username,
        created_at: a.created_at,
        locale: a.locale,
    }
}

impl<R, P: rules::PasswordChange, C, A> OwnAccountService<R, P, C, A> {
    /// Tudo o que pode recusar a mudança, e o hash a gravar.
    async fn accepted_hash(
        &self,
        session: OwnSession,
        password: &str,
        current: Option<&str>,
    ) -> Result<String, DomainError> {
        rules::ensure_local_password(self.password.is_external(session.user_id).await?)?;
        validation::validate_password(password)
            .map_err(|m| DomainError::invalid("invalid_argument", m))?;
        match current.filter(|p| !p.is_empty()) {
            Some(current) => self.password.prove(session.user_id, current).await?,
            None => require_recent_reauth(session.reauthenticated_at, Utc::now())?,
        }
        crypto::hash_password(password).map_err(DomainError::internal)
    }
}

impl<R, P, C, A> OwnAccount for OwnAccountService<R, P, C, A>
where
    R: rules::OwnAccountRepository,
    P: rules::PasswordChange,
    C: rules::Colleagues,
    A: AuditSink,
{
    async fn get(&self, user_id: Uuid) -> Result<PublicAccount, DomainError> {
        let found = self.repository.find(user_id).await.map_err(boom)?;
        found.map(dto).ok_or_else(rules::not_found)
    }

    async fn update(
        &self,
        session: OwnSession,
        cmd: UpdateMeReq,
    ) -> Result<PublicAccount, DomainError> {
        let user_id = session.user_id;
        // A prova corre ANTES de qualquer escrita: um pedido com username e
        // password em que a prova falha não deixa o username mudado.
        let hash = match cmd.password.as_deref() {
            Some(password) => {
                let current = cmd.current_password.as_deref();
                Some(self.accepted_hash(session, password, current).await?)
            }
            None => None,
        };
        if let Some(raw) = cmd.username.as_deref() {
            let username = rules::validate_username(raw)?;
            let done = self.repository.set_username(user_id, username).await;
            done.map_err(boom)?;
        }
        if let Some(hash) = hash {
            let done = self.repository.set_password_hash(user_id, &hash).await;
            done.map_err(boom)?;
            // Quem tinha uma sessão aberta com a palavra-passe antiga deixa de a
            // ter: é para isso que se muda depois de um roubo.
            let ended = self
                .password
                .end_other_sessions(user_id, session.session_id)
                .await?;
            let summary = format!("other_sessions_revoked={ended}");
            record(&self.audit, user_id, "auth.password_changed", &summary).await;
        }
        if let Some(locale) = cmd.locale.as_deref() {
            let locale = canonical_locale(locale)?;
            let done = self.repository.set_locale(user_id, locale).await;
            done.map_err(boom)?;
        }
        self.get(user_id).await
    }

    async fn search(&self, user_id: Uuid, term: String) -> Result<Vec<PublicAccount>, DomainError> {
        let Some(term) = rules::search_term(&term) else {
            return Ok(vec![]);
        };
        let found = self.colleagues.search(user_id, &term).await?;
        Ok(found.into_iter().map(dto).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rules::RepositoryError;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    struct World {
        odoo: bool,
        writes: Mutex<Vec<String>>,
        searched: Mutex<Vec<String>>,
    }

    impl World {
        fn write(&self, what: impl Into<String>) {
            self.writes.lock().unwrap().push(what.into());
        }
    }

    #[async_trait::async_trait]
    impl rules::OwnAccountRepository for &World {
        async fn find(&self, id: Uuid) -> Result<Option<rules::PublicAccount>, RepositoryError> {
            Ok(Some(rules::PublicAccount {
                id,
                email: "ana@kaeso.ao".into(),
                username: "Ana".into(),
                created_at: Utc::now(),
                locale: "pt".into(),
            }))
        }
        async fn set_username(&self, _: Uuid, v: &str) -> Result<(), RepositoryError> {
            self.write(format!("username {v}"));
            Ok(())
        }
        async fn set_password_hash(&self, _: Uuid, v: &str) -> Result<(), RepositoryError> {
            assert!(v.starts_with("$argon2"));
            self.write("password");
            Ok(())
        }
        async fn set_locale(&self, _: Uuid, v: &str) -> Result<(), RepositoryError> {
            self.write(format!("locale {v}"));
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl rules::PasswordChange for &World {
        async fn is_external(&self, _: Uuid) -> Result<bool, DomainError> {
            Ok(self.odoo)
        }
        async fn prove(&self, _: Uuid, current: &str) -> Result<(), DomainError> {
            if current != "certa" {
                return Err(DomainError::forbidden("reauthentication.failed"));
            }
            Ok(())
        }
        async fn end_other_sessions(&self, _: Uuid, _: Option<Uuid>) -> Result<u64, DomainError> {
            self.write("sessions");
            Ok(2)
        }
    }

    #[async_trait::async_trait]
    impl rules::Colleagues for &World {
        async fn search(
            &self,
            _: Uuid,
            term: &str,
        ) -> Result<Vec<rules::PublicAccount>, DomainError> {
            self.searched.lock().unwrap().push(term.into());
            Ok(vec![])
        }
    }

    fn service(world: &World) -> OwnAccountService<&World, &World, &World, RecordingAuditSink> {
        OwnAccountService {
            repository: world,
            password: world,
            colleagues: world,
            audit: RecordingAuditSink::default(),
        }
    }

    fn session() -> OwnSession {
        OwnSession {
            user_id: Uuid::new_v4(),
            session_id: Some(Uuid::new_v4()),
            reauthenticated_at: None,
        }
    }

    fn change(current: Option<&str>) -> UpdateMeReq {
        UpdateMeReq {
            username: Some(" Ana Maria ".into()),
            password: Some("Palavra-Passe-9!".into()),
            current_password: current.map(String::from),
            locale: None,
        }
    }

    #[tokio::test]
    async fn changing_the_password_ends_the_other_sessions() {
        let world = World::default();
        let s = service(&world);
        let done = s.update(session(), change(Some("certa"))).await;
        assert!(done.is_ok());
        let writes = world.writes.lock().unwrap().clone();
        assert_eq!(writes, ["username Ana Maria", "password", "sessions"]);
    }

    #[tokio::test]
    async fn without_proof_nothing_is_written_not_even_the_name() {
        let mut world = World::default();
        for (current, code) in [
            (Some("errada"), "reauthentication.failed"),
            (Some(""), "auth.reauthentication_required"),
            (None, "auth.reauthentication_required"),
        ] {
            let refused = service(&world).update(session(), change(current)).await;
            assert_eq!(refused.err().unwrap().code, code);
        }
        world.odoo = true;
        let refused = service(&world)
            .update(session(), change(Some("certa")))
            .await;
        let code = refused.err().unwrap().code;
        assert_eq!(code, "profile.field_managed_by_odoo");
        assert!(world.writes.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_short_term_searches_nobody() {
        let world = World::default();
        let s = service(&world);
        for term in ["", " a ", " AN "] {
            assert!(s.search(Uuid::nil(), term.into()).await.unwrap().is_empty());
        }
        assert_eq!(*world.searched.lock().unwrap(), ["an"]);
    }
}
