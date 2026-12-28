//! Casos de uso das sessões da própria conta e da reautenticação.

use chrono::{Duration, Utc};
use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::identity::mfa::AttemptGuard;
use delonix_meet_domain::identity::session as rules;
use delonix_meet_facade::session::{
    CurrentSession, ReauthReq, Reauthenticated, Reauthentication, RevokedCount, SessionInfo,
    Sessions,
};
use rules::PasswordCheck;
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::account_mail::record;

const SESSION_REVOKED: &str = "auth.session_revoked";
/// O «visto por último» escreve-se no máximo uma vez por minuto: não é uma
/// escrita por pedido.
const TOUCH_EVERY_SECS: i64 = 60;
const IP_MAX: usize = 64;

pub struct SessionService<R, C, A> {
    pub repository: R,
    pub connections: C,
    pub audit: A,
}

pub struct ReauthenticationService<R, G, I, A> {
    pub repository: R,
    pub attempts: G,
    pub proofs: I,
    pub audit: A,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn revoked() -> DomainError {
    DomainError::new(
        ErrorKind::Unauthenticated,
        SESSION_REVOKED,
        "esta sessão foi terminada — entre de novo",
    )
}

fn too_many_attempts() -> DomainError {
    DomainError::new(
        ErrorKind::ResourceExhausted,
        "rate_limited",
        "too many requests",
    )
}

fn current_or_unknown(current: Option<Uuid>) -> Result<Uuid, DomainError> {
    current.ok_or_else(|| {
        DomainError::precondition(
            "sessions.current_unknown",
            "esta sessão é anterior à lista de sessões: renove-a (/api/auth/refresh) e repita",
        )
    })
}

impl<R, C, A> SessionService<R, C, A>
where
    R: rules::SessionRepository,
    C: rules::ConnectionCloser,
{
    pub async fn record_session(&self, session: rules::SessionRecord) -> Result<(), DomainError> {
        let session = rules::SessionRecord {
            user_agent: rules::clip_user_agent(&session.user_agent),
            ip: session.ip.chars().take(IP_MAX).collect(),
            ..session
        };
        self.repository.upsert(&session).await.map_err(boom)
    }

    /// Corre em cada pedido autenticado.
    pub async fn ensure_active(
        &self,
        user_id: Uuid,
        session_id: Uuid,
    ) -> Result<rules::SessionState, DomainError> {
        let state = self
            .repository
            .state(session_id)
            .await
            .map_err(boom)?
            .filter(|s| s.user_id == user_id && !s.revoked)
            .ok_or_else(revoked)?;
        if (Utc::now() - state.last_seen_at).num_seconds() >= TOUCH_EVERY_SECS {
            let _ = self.repository.touch(session_id).await;
        }
        Ok(state)
    }

    /// Termina uma sessão e fecha as ligações dela.
    pub async fn end(
        &self,
        user_id: Uuid,
        session_id: Uuid,
        reason: &str,
    ) -> Result<bool, DomainError> {
        let ended = self
            .repository
            .revoke(user_id, session_id, reason)
            .await
            .map_err(boom)?;
        if ended {
            self.connections.close(session_id).await;
        }
        Ok(ended)
    }

    pub async fn end_all_except(
        &self,
        user_id: Uuid,
        keep: Option<Uuid>,
    ) -> Result<u64, DomainError> {
        let ids = self
            .repository
            .active_ids(user_id, keep)
            .await
            .map_err(boom)?;
        let mut ended = 0;
        for id in ids {
            if self.end(user_id, id, "user_revoked_others").await? {
                ended += 1;
            }
        }
        Ok(ended)
    }
}

impl<R, G, I, A> ReauthenticationService<R, G, I, A>
where
    G: AttemptGuard,
    I: rules::IdentityProofs,
    A: AuditSink,
{
    /// A palavra-passe ACTUAL, no próprio pedido. Não abre a janela de
    /// reautenticação.
    pub async fn prove_password(&self, user_id: Uuid, password: &str) -> Result<(), DomainError> {
        self.ensure_not_blocked(user_id)?;
        match self.proofs.check_password(user_id, password).await? {
            PasswordCheck::Valid => Ok(()),
            _ => Err(self.failed_proof(user_id).await),
        }
    }

    fn ensure_not_blocked(&self, user_id: Uuid) -> Result<(), DomainError> {
        if self.attempts.is_blocked(user_id) {
            return Err(too_many_attempts());
        }
        Ok(())
    }

    /// Uma prova que não confere conta para o travão e fica na auditoria.
    async fn failed_proof(&self, user_id: Uuid) -> DomainError {
        if !self.attempts.record_failure(user_id) {
            return too_many_attempts();
        }
        record(&self.audit, user_id, "auth.reauthentication_failed", "").await;
        DomainError::new(
            ErrorKind::Unauthenticated,
            "reauthentication.failed",
            "a prova não confere",
        )
    }

    async fn proves_identity(&self, user_id: Uuid, cmd: &ReauthReq) -> Result<bool, DomainError> {
        match (cmd.password.as_deref(), cmd.code.as_deref()) {
            (Some(password), code) if !password.is_empty() => {
                match self.proofs.check_password(user_id, password).await? {
                    PasswordCheck::NoLocalPassword if code.is_none() => {
                        Err(DomainError::precondition(
                            "reauthentication.no_method",
                            "esta conta entra por SSO: use um código de autenticação",
                        ))
                    }
                    check => Ok(check == PasswordCheck::Valid),
                }
            }
            (_, Some(code)) if !code.is_empty() => self.proofs.consume_code(user_id, code).await,
            _ => Err(DomainError::invalid(
                "reauthentication.missing_proof",
                "indique a password ou um código",
            )),
        }
    }
}

impl<R, C, A> Sessions for SessionService<R, C, A>
where
    R: rules::SessionRepository,
    C: rules::ConnectionCloser,
    A: AuditSink,
{
    async fn list(
        &self,
        user_id: Uuid,
        current: CurrentSession,
    ) -> Result<Vec<SessionInfo>, DomainError> {
        let live = self.repository.live(user_id).await.map_err(boom)?;
        Ok(live
            .into_iter()
            .map(|s| SessionInfo {
                session_id: s.id,
                user_agent: s.user_agent,
                ip_address: s.ip,
                started_at: s.started_at,
                last_used_at: s.last_seen_at,
                // O cookie de refresh só viaja para `/api/auth`; o `sid` do
                // access token diz qual é a sessão deste pedido.
                current: (current.token_hash.is_some() && current.token_hash == s.token_hash)
                    || current.session_id == Some(s.id),
            })
            .collect())
    }

    async fn revoke(&self, user_id: Uuid, session_id: Uuid) -> Result<(), DomainError> {
        if !self.end(user_id, session_id, "user_revoked").await? {
            return Err(DomainError::new(
                ErrorKind::NotFound,
                "not_found",
                "not found",
            ));
        }
        let id = session_id.to_string();
        record(&self.audit, user_id, "account.session_revoked", &id).await;
        Ok(())
    }

    async fn revoke_others(
        &self,
        user_id: Uuid,
        current: Option<Uuid>,
    ) -> Result<RevokedCount, DomainError> {
        let current = current_or_unknown(current)?;
        let revoked = self.end_all_except(user_id, Some(current)).await?;
        let count = revoked.to_string();
        record(&self.audit, user_id, "session.revoked_others", &count).await;
        Ok(RevokedCount { revoked })
    }
}

impl<R, G, I, A> Reauthentication for ReauthenticationService<R, G, I, A>
where
    R: rules::SessionRepository,
    G: AttemptGuard,
    I: rules::IdentityProofs,
    A: AuditSink,
{
    async fn reauthenticate(
        &self,
        user_id: Uuid,
        current: Option<Uuid>,
        cmd: ReauthReq,
    ) -> Result<Reauthenticated, DomainError> {
        let session_id = current_or_unknown(current)?;
        self.ensure_not_blocked(user_id)?;
        if !self.proves_identity(user_id, &cmd).await? {
            return Err(self.failed_proof(user_id).await);
        }
        let at = self
            .repository
            .mark_reauthenticated(user_id, session_id)
            .await
            .map_err(boom)?
            .ok_or_else(|| {
                DomainError::new(
                    ErrorKind::Unauthenticated,
                    "auth.unauthenticated",
                    "unauthorized",
                )
            })?;
        let id = session_id.to_string();
        record(&self.audit, user_id, "auth.reauthenticated", &id).await;
        Ok(Reauthenticated {
            valid_until: at + Duration::seconds(rules::REAUTH_WINDOW_SECS),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::DateTime;
    use rules::{AuthMethod, LiveSession, RepositoryError, SessionRecord, SessionState};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    pub(crate) struct FakeRepo {
        sessions: Mutex<Vec<(SessionRecord, SessionState)>>,
        touched: Mutex<usize>,
    }

    #[async_trait::async_trait]
    impl rules::SessionRepository for FakeRepo {
        async fn upsert(&self, session: &SessionRecord) -> Result<(), RepositoryError> {
            let state = SessionState {
                user_id: session.user_id,
                revoked: false,
                last_seen_at: session.started_at,
                reauthenticated_at: None,
            };
            let mut all = self.sessions.lock().unwrap();
            all.push((session.clone(), state));
            Ok(())
        }
        async fn state(&self, id: Uuid) -> Result<Option<SessionState>, RepositoryError> {
            let all = self.sessions.lock().unwrap();
            Ok(all.iter().find(|(s, _)| s.id == id).map(|(_, st)| *st))
        }
        async fn touch(&self, _: Uuid) -> Result<(), RepositoryError> {
            *self.touched.lock().unwrap() += 1;
            Ok(())
        }
        async fn live(&self, user_id: Uuid) -> Result<Vec<LiveSession>, RepositoryError> {
            let all = self.sessions.lock().unwrap();
            let mine = all
                .iter()
                .filter(|(_, st)| st.user_id == user_id && !st.revoked);
            Ok(mine
                .map(|(s, st)| LiveSession {
                    id: s.id,
                    user_agent: Some(s.user_agent.clone()),
                    ip: Some(s.ip.clone()),
                    started_at: s.started_at,
                    last_seen_at: st.last_seen_at,
                    token_hash: Some(format!("hash-{}", s.id)),
                })
                .collect())
        }
        async fn active_ids(
            &self,
            user_id: Uuid,
            keep: Option<Uuid>,
        ) -> Result<Vec<Uuid>, RepositoryError> {
            let live = self.live(user_id).await?;
            Ok(live
                .iter()
                .map(|s| s.id)
                .filter(|id| Some(*id) != keep)
                .collect())
        }
        async fn revoke(&self, user_id: Uuid, id: Uuid, _: &str) -> Result<bool, RepositoryError> {
            let mut all = self.sessions.lock().unwrap();
            let found = all
                .iter_mut()
                .find(|(s, st)| s.id == id && st.user_id == user_id && !st.revoked);
            Ok(found.map(|(_, st)| st.revoked = true).is_some())
        }
        async fn mark_reauthenticated(
            &self,
            user_id: Uuid,
            id: Uuid,
        ) -> Result<Option<DateTime<Utc>>, RepositoryError> {
            let state = self.state(id).await?;
            Ok(state
                .filter(|s| s.user_id == user_id && !s.revoked)
                .map(|_| Utc::now()))
        }
    }

    #[derive(Default)]
    pub(crate) struct Closed(Mutex<Vec<Uuid>>);

    #[async_trait::async_trait]
    impl rules::ConnectionCloser for Closed {
        async fn close(&self, session_id: Uuid) {
            self.0.lock().unwrap().push(session_id);
        }
    }

    #[derive(Default)]
    struct FakeGuard(Mutex<u32>);

    impl AttemptGuard for FakeGuard {
        fn is_blocked(&self, _: Uuid) -> bool {
            *self.0.lock().unwrap() >= 5
        }
        fn record_failure(&self, _: Uuid) -> bool {
            let mut n = self.0.lock().unwrap();
            *n += 1;
            *n <= 5
        }
    }

    /// `None`: conta que entra por SSO. O código certo é «123456».
    pub(crate) struct Proofs(pub Option<&'static str>);

    #[async_trait::async_trait]
    impl rules::IdentityProofs for Proofs {
        async fn check_password(&self, _: Uuid, p: &str) -> Result<PasswordCheck, DomainError> {
            Ok(match self.0 {
                None => PasswordCheck::NoLocalPassword,
                Some(right) if right == p => PasswordCheck::Valid,
                Some(_) => PasswordCheck::Invalid,
            })
        }
        async fn consume_code(&self, _: Uuid, code: &str) -> Result<bool, DomainError> {
            Ok(code == "123456")
        }
    }

    type Service = SessionService<FakeRepo, Closed, RecordingAuditSink>;
    type Reauth = ReauthenticationService<FakeRepo, FakeGuard, Proofs, RecordingAuditSink>;

    pub(crate) fn sessions() -> Service {
        SessionService {
            repository: FakeRepo::default(),
            connections: Closed::default(),
            audit: RecordingAuditSink::default(),
        }
    }

    /// Com uma sessão aberta de `who`.
    async fn reauth(who: Uuid, password: Option<&'static str>) -> (Reauth, Option<Uuid>) {
        let sessions = sessions();
        let id = open(&sessions, who).await;
        let service = ReauthenticationService {
            repository: sessions.repository,
            attempts: FakeGuard::default(),
            proofs: Proofs(password),
            audit: RecordingAuditSink::default(),
        };
        (service, Some(id))
    }

    async fn open(s: &Service, user_id: Uuid) -> Uuid {
        let id = Uuid::new_v4();
        let session = SessionRecord {
            id,
            user_id,
            method: AuthMethod::Password,
            user_agent: "ua".into(),
            ip: "9".repeat(200),
            started_at: Utc::now(),
        };
        s.record_session(session).await.unwrap();
        id
    }

    fn proof(password: Option<&str>, code: Option<&str>) -> ReauthReq {
        ReauthReq {
            password: password.map(Into::into),
            code: code.map(Into::into),
        }
    }

    #[tokio::test]
    async fn an_ended_session_stops_at_once_and_only_its_owner_ends_it() {
        let (s, who, other) = (sessions(), Uuid::new_v4(), Uuid::new_v4());
        let id = open(&s, who).await;
        s.ensure_active(who, id).await.unwrap();
        assert_eq!(
            s.ensure_active(other, id).await.unwrap_err().code,
            SESSION_REVOKED
        );
        assert_eq!(s.revoke(other, id).await.unwrap_err().code, "not_found");
        assert!(s.connections.0.lock().unwrap().is_empty());
        s.revoke(who, id).await.unwrap();
        assert_eq!(*s.connections.0.lock().unwrap(), [id]);
        assert_eq!(
            s.ensure_active(who, id).await.unwrap_err().code,
            SESSION_REVOKED
        );
    }

    #[tokio::test]
    async fn ending_the_others_keeps_this_one_and_other_people() {
        let (s, who, other) = (sessions(), Uuid::new_v4(), Uuid::new_v4());
        let (here, _, _) = (
            open(&s, who).await,
            open(&s, who).await,
            open(&s, who).await,
        );
        let theirs = open(&s, other).await;
        assert_eq!(
            s.revoke_others(who, None).await.err().unwrap().code,
            "sessions.current_unknown"
        );
        let n = s.revoke_others(who, Some(here)).await.ok().unwrap().revoked;
        assert_eq!(n, 2);
        s.ensure_active(other, theirs).await.unwrap();
        let current = CurrentSession {
            session_id: Some(here),
            token_hash: None,
        };
        let list = s.list(who, current).await.unwrap();
        assert_eq!((list.len(), list[0].current), (1, true));
        assert_eq!(list[0].ip_address.as_ref().unwrap().len(), IP_MAX);
    }

    #[tokio::test]
    async fn being_seen_is_written_at_most_once_a_minute() {
        let (s, who) = (sessions(), Uuid::new_v4());
        let id = open(&s, who).await;
        s.ensure_active(who, id).await.unwrap();
        assert_eq!(*s.repository.touched.lock().unwrap(), 0);
        s.repository.sessions.lock().unwrap()[0].1.last_seen_at = Utc::now() - Duration::minutes(2);
        s.ensure_active(who, id).await.unwrap();
        assert_eq!(*s.repository.touched.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn after_five_wrong_proofs_even_the_right_one_is_refused() {
        let who = Uuid::new_v4();
        let (s, id) = reauth(who, Some("certa")).await;
        s.reauthenticate(who, id, proof(Some("certa"), None))
            .await
            .ok()
            .unwrap();
        for i in 0..5 {
            // As duas rotas gastam do mesmo travão.
            let e = if i % 2 == 0 {
                s.prove_password(who, "errada").await.unwrap_err()
            } else {
                let wrong = proof(None, Some("000000"));
                s.reauthenticate(who, id, wrong).await.err().unwrap()
            };
            assert_eq!(e.code, "reauthentication.failed");
        }
        let e = s.prove_password(who, "certa").await.unwrap_err();
        assert_eq!(e.code, "rate_limited");
    }

    #[tokio::test]
    async fn an_sso_account_needs_a_code_and_an_empty_proof_costs_nothing() {
        let who = Uuid::new_v4();
        let (s, id) = reauth(who, None).await;
        let code = |r: Result<Reauthenticated, DomainError>| r.err().unwrap().code;
        assert_eq!(
            code(s.reauthenticate(who, id, proof(Some("x"), None)).await),
            "reauthentication.no_method"
        );
        assert_eq!(
            code(s.reauthenticate(who, id, proof(None, Some(""))).await),
            "reauthentication.missing_proof"
        );
        assert_eq!(*s.attempts.0.lock().unwrap(), 0);
        let ok = s.reauthenticate(who, id, proof(None, Some("123456"))).await;
        assert!(ok.is_ok());
    }
}
