//! Casos de uso dos tokens de sessão: emitir, renovar e sair.

use chrono::{Duration, Utc};
use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::identity::session::{
    AuthMethod, ConnectionCloser, SessionRecord, SessionRepository,
};
use delonix_meet_domain::identity::session_tokens as rules;
use delonix_meet_facade::session_tokens::{ContinuedSession, Device, IssuedTokens, SessionTokens};
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::session::SessionService;

pub struct SessionTokenService<T, S, R, C, A> {
    pub tokens: T,
    pub signer: S,
    pub sessions: SessionService<R, C, A>,
    pub refresh_ttl: Duration,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn unauthorized() -> DomainError {
    DomainError::new(
        ErrorKind::Unauthenticated,
        "auth.unauthenticated",
        "unauthorized",
    )
}

impl<T, S, R, C, A> SessionTokenService<T, S, R, C, A>
where
    T: rules::RefreshTokenRepository,
    S: rules::AccessTokenSigner,
    R: SessionRepository,
    C: ConnectionCloser,
    A: AuditSink,
{
    /// Uma sessão nova, com o primeiro par dela. Só se chama depois de a
    /// identidade estar provada, e por isso não faz parte do contrato público.
    pub async fn open(
        &self,
        user_id: Uuid,
        method: AuthMethod,
        device: Device,
    ) -> Result<IssuedTokens, DomainError> {
        let session = ContinuedSession {
            user_id,
            session_id: Uuid::new_v4(),
            started_at: Utc::now(),
        };
        self.issue(session, method, device).await
    }

    async fn issue(
        &self,
        session: ContinuedSession,
        method: AuthMethod,
        device: Device,
    ) -> Result<IssuedTokens, DomainError> {
        let record = SessionRecord {
            id: session.session_id,
            user_id: session.user_id,
            method,
            user_agent: device.user_agent.clone().unwrap_or_default(),
            ip: device.ip.clone().unwrap_or_default(),
            started_at: session.started_at,
        };
        self.sessions.record_session(record).await?;
        let access_token = self.signer.sign(session.user_id, session.session_id)?;
        let _ = self.tokens.touch_account(session.user_id).await;
        let (refresh_token, token_hash) = rules::new_refresh_token();
        let record = rules::RefreshRecord {
            token_hash,
            user_id: session.user_id,
            expires_at: Utc::now() + self.refresh_ttl,
            session_id: session.session_id,
            session_started_at: session.started_at,
            user_agent: device.user_agent,
            ip: device.ip,
        };
        self.tokens.insert(&record).await.map_err(boom)?;
        Ok(IssuedTokens {
            access_token,
            refresh_token,
        })
    }
}

impl<T, S, R, C, A> SessionTokens for SessionTokenService<T, S, R, C, A>
where
    T: rules::RefreshTokenRepository,
    S: rules::AccessTokenSigner,
    R: SessionRepository,
    C: ConnectionCloser,
    A: AuditSink,
{
    async fn spend(&self, refresh_token: Option<String>) -> Result<ContinuedSession, DomainError> {
        let hash = rules::hash_refresh_token(&refresh_token.ok_or_else(unauthorized)?);
        let owner = self.tokens.owner(&hash).await.map_err(boom)?;
        let owner = owner.ok_or_else(unauthorized)?;
        // Dois pedidos ao mesmo tempo com o mesmo token: só um continua.
        if !self.tokens.spend(&hash).await.map_err(boom)? {
            return Err(unauthorized());
        }
        Ok(ContinuedSession {
            user_id: owner.user_id,
            session_id: owner.session_id,
            started_at: owner.session_started_at,
        })
    }

    async fn renew(
        &self,
        session: ContinuedSession,
        device: Device,
    ) -> Result<IssuedTokens, DomainError> {
        // `Legacy` só conta se a sessão ainda não tiver registo (token emitido
        // antes da 0078); numa que já existe, o método não muda.
        self.issue(session, AuthMethod::Legacy, device).await
    }

    async fn sign_out(&self, refresh_token: Option<String>) -> Result<(), DomainError> {
        let Some(token) = refresh_token else {
            return Ok(());
        };
        let owner = self.tokens.revoke(&rules::hash_refresh_token(&token)).await;
        if let Ok(Some((user_id, session_id))) = owner {
            let _ = self.sessions.end(user_id, session_id, "logout").await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::{sessions, Closed, FakeRepo};
    use rules::{RefreshOwner, RefreshRecord, RepositoryError};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    /// Os tokens emitidos, e se já foram gastos.
    #[derive(Default)]
    struct FakeTokens(Mutex<Vec<(RefreshRecord, bool)>>);

    #[async_trait::async_trait]
    impl rules::RefreshTokenRepository for FakeTokens {
        async fn insert(&self, token: &RefreshRecord) -> Result<(), RepositoryError> {
            self.0.lock().unwrap().push((token.clone(), false));
            Ok(())
        }
        async fn owner(&self, hash: &str) -> Result<Option<RefreshOwner>, RepositoryError> {
            let all = self.0.lock().unwrap();
            let live = all
                .iter()
                .find(|(t, spent)| t.token_hash == hash && !spent && t.expires_at > Utc::now());
            Ok(live.map(|(t, _)| RefreshOwner {
                user_id: t.user_id,
                session_id: t.session_id,
                session_started_at: t.session_started_at,
            }))
        }
        async fn spend(&self, hash: &str) -> Result<bool, RepositoryError> {
            let mut all = self.0.lock().unwrap();
            let live = all.iter_mut().find(|(t, s)| t.token_hash == hash && !s);
            Ok(live.map(|(_, spent)| *spent = true).is_some())
        }
        async fn revoke(&self, hash: &str) -> Result<Option<(Uuid, Uuid)>, RepositoryError> {
            let mut all = self.0.lock().unwrap();
            Ok(all
                .iter_mut()
                .find(|(t, _)| t.token_hash == hash)
                .map(|(t, spent)| {
                    *spent = true;
                    (t.user_id, t.session_id)
                }))
        }
        async fn touch_account(&self, _: Uuid) -> Result<(), RepositoryError> {
            Err(RepositoryError::new("o último acesso não impede a entrada"))
        }
    }

    struct FakeSigner;

    impl rules::AccessTokenSigner for FakeSigner {
        fn sign(&self, user_id: Uuid, session_id: Uuid) -> Result<String, DomainError> {
            Ok(format!("{user_id}/{session_id}"))
        }
    }

    type Service =
        SessionTokenService<FakeTokens, FakeSigner, FakeRepo, Closed, RecordingAuditSink>;

    fn service(ttl_secs: i64) -> Service {
        SessionTokenService {
            tokens: FakeTokens::default(),
            signer: FakeSigner,
            sessions: sessions(),
            refresh_ttl: Duration::seconds(ttl_secs),
        }
    }

    async fn sign_in(s: &Service) -> (Uuid, IssuedTokens) {
        let who = Uuid::new_v4();
        let pair = s.open(who, AuthMethod::Password, Device::default()).await;
        (who, pair.ok().unwrap())
    }

    #[tokio::test]
    async fn a_refresh_token_works_once_and_the_session_stays_the_same() {
        let s = service(60);
        let (who, first) = sign_in(&s).await;
        let session = s.spend(Some(first.refresh_token.clone())).await.unwrap();
        assert_eq!(session.user_id, who);
        let again = s.spend(Some(first.refresh_token)).await.unwrap_err();
        assert_eq!(again.code, "auth.unauthenticated");
        let second = s.renew(session, Device::default()).await.ok().unwrap();
        assert_eq!(second.access_token, first.access_token);
        let next = s.spend(Some(second.refresh_token)).await.unwrap();
        assert_eq!(next.session_id, session.session_id);
        assert_eq!(next.started_at, session.started_at);
    }

    #[tokio::test]
    async fn an_expired_unknown_or_missing_token_opens_nothing() {
        let s = service(-1);
        let (_, pair) = sign_in(&s).await;
        for token in [Some(pair.refresh_token), Some("inventado".into()), None] {
            assert_eq!(
                s.spend(token).await.unwrap_err().code,
                "auth.unauthenticated"
            );
        }
    }

    #[tokio::test]
    async fn only_the_hash_of_the_token_is_stored() {
        let s = service(60);
        let (_, pair) = sign_in(&s).await;
        let stored = s.tokens.0.lock().unwrap()[0].0.token_hash.clone();
        assert_ne!(stored, pair.refresh_token);
        assert_eq!(stored, rules::hash_refresh_token(&pair.refresh_token));
    }

    #[tokio::test]
    async fn signing_out_ends_the_session_and_never_fails() {
        let s = service(60);
        let (who, pair) = sign_in(&s).await;
        let session = s.tokens.0.lock().unwrap()[0].0.session_id;
        s.sign_out(None).await.unwrap();
        s.sign_out(Some("inventado".into())).await.unwrap();
        s.sessions.ensure_active(who, session).await.unwrap();
        s.sign_out(Some(pair.refresh_token)).await.unwrap();
        assert_eq!(
            s.sessions
                .ensure_active(who, session)
                .await
                .unwrap_err()
                .code,
            "auth.session_revoked"
        );
    }
}
