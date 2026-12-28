//! Casos de uso da entrada com email e palavra-passe. Provam a identidade; a
//! sessão abre-se depois, em [`crate::session_tokens`].

use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::identity::factors::FactorSource;
use delonix_meet_domain::identity::session::IdentityProofs;
use delonix_meet_domain::identity::sign_in as rules;
use delonix_meet_facade::sign_in::{
    LoginReq, MfaChallenge, MfaReq, SignIn, SignInOutcome, SignedInAccount,
};
use seiva_core::ports::AuditSink;

use crate::account_mail::record;

pub struct SignInService<R, F, S, P, I, C, T, A> {
    pub accounts: R,
    pub factors: F,
    pub sso: S,
    pub passwords: P,
    pub proofs: I,
    pub challenges: C,
    pub throttle: T,
    pub audit: A,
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

fn too_many_attempts() -> DomainError {
    DomainError::new(
        ErrorKind::ResourceExhausted,
        "rate_limited",
        "too many requests",
    )
}

fn signed_in(account: rules::Account) -> SignedInAccount {
    SignedInAccount {
        id: account.id,
        email: account.email,
        username: account.username,
        created_at: account.created_at,
        locale: account.locale,
    }
}

impl<R, F, S, P, I, C, T, A> SignIn for SignInService<R, F, S, P, I, C, T, A>
where
    R: rules::AccountSource,
    F: FactorSource,
    S: rules::SsoRequirement,
    P: rules::PasswordVerifier,
    I: IdentityProofs,
    C: rules::ChallengeSigner,
    T: rules::SignInThrottle,
    A: AuditSink,
{
    async fn with_password(&self, cmd: LoginReq) -> Result<SignInOutcome, DomainError> {
        let email = cmd.email.trim().to_lowercase();
        // O travão é a PRIMEIRA coisa que responde (R132): nenhuma resposta
        // própria da conta ou do domínio sai antes dele.
        if !self.throttle.allow(&format!("acct:{email}")) {
            return Err(too_many_attempts());
        }
        let found = self.accounts.by_email(&email).await.map_err(boom)?;

        let domain = email.rsplit_once('@').map_or("", |(_, d)| d);
        let sso_only = match &found {
            Some(c) => self.sso.binds_account(c.account.id, domain).await?,
            None => self.sso.binds_newcomer(&email).await,
        };
        if sso_only {
            return Err(DomainError::invalid(
                "invalid_argument",
                "Esta organização exige login via SSO — usa o botão «Entrar com SSO»",
            ));
        }

        let Some(credentials) = found else {
            // O PRIMEIRO login pelo Odoo da plataforma cria a organização e
            // traz os colegas.
            let first = self.passwords.first_sign_in(&email, &cmd.password).await;
            let Some(account) = first else {
                self.passwords.burn(&cmd.password);
                return Err(unauthorized());
            };
            record(&self.audit, account.id, "auth.login_odoo", &account.email).await;
            return Ok(SignInOutcome::ProvenByOdoo(signed_in(account)));
        };

        if !self.passwords.matches(&credentials, &cmd.password).await {
            return Err(unauthorized());
        }
        let account = credentials.account;
        // Com segundo factor, a palavra-passe sozinha NÃO produz sessão.
        let factors = self.factors.factors(account.id).await.map_err(boom)?;
        if factors.any() {
            record(
                &self.audit,
                account.id,
                "auth.mfa_challenge",
                &account.email,
            )
            .await;
            return Ok(SignInOutcome::Challenge(MfaChallenge {
                mfa_required: true,
                mfa_token: self.challenges.sign(account.id)?,
                methods: rules::challenge_methods(factors),
            }));
        }
        record(&self.audit, account.id, "auth.login", &account.email).await;
        Ok(SignInOutcome::Proven(signed_in(account)))
    }

    async fn with_code(&self, cmd: MfaReq) -> Result<SignedInAccount, DomainError> {
        let user_id = self
            .challenges
            .verify(&cmd.mfa_token)
            .ok_or_else(unauthorized)?;
        // Seis dígitos são um milhão de hipóteses: sem travão percorrem-se em
        // minutos.
        if !self.throttle.allow(&format!("mfa:{user_id}")) {
            return Err(too_many_attempts());
        }
        if !self.proofs.consume_code(user_id, &cmd.code).await? {
            record(&self.audit, user_id, "auth.mfa_failed", "").await;
            return Err(unauthorized());
        }
        let account = self.accounts.by_id(user_id).await.map_err(boom)?;
        let account = account
            .ok_or_else(|| DomainError::new(ErrorKind::NotFound, "not_found", "not found"))?;
        record(&self.audit, account.id, "auth.login_mfa", &account.email).await;
        Ok(signed_in(account))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::Proofs;
    use chrono::Utc;
    use delonix_meet_domain::identity::factors::Factors;
    use rules::{Account, AccountCredentials, RepositoryError};
    use seiva_core::testing::RecordingAuditSink;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use uuid::Uuid;

    const EMAIL: &str = "ana@teste.local";

    fn account(id: Uuid, email: &str) -> Account {
        Account {
            id,
            email: email.into(),
            username: "ana".into(),
            created_at: Utc::now(),
            locale: "pt".into(),
        }
    }

    /// Uma conta só: a de `EMAIL`.
    struct OneAccount(Uuid);

    #[async_trait::async_trait]
    impl rules::AccountSource for OneAccount {
        async fn by_email(
            &self,
            email: &str,
        ) -> Result<Option<AccountCredentials>, RepositoryError> {
            Ok((email == EMAIL).then(|| AccountCredentials {
                account: account(self.0, EMAIL),
                password_hash: "certa".into(),
            }))
        }
        async fn by_id(&self, id: Uuid) -> Result<Option<Account>, RepositoryError> {
            Ok((id == self.0).then(|| account(id, EMAIL)))
        }
    }

    struct FakeFactors(Factors);

    #[async_trait::async_trait]
    impl FactorSource for FakeFactors {
        async fn factors(&self, _: Uuid) -> Result<Factors, RepositoryError> {
            Ok(self.0)
        }
    }

    /// `(prende a conta, prende quem ainda não tem conta)`.
    struct Sso(bool, bool);

    #[async_trait::async_trait]
    impl rules::SsoRequirement for Sso {
        async fn binds_account(&self, _: Uuid, _: &str) -> Result<bool, DomainError> {
            Ok(self.0)
        }
        async fn binds_newcomer(&self, _: &str) -> bool {
            self.1
        }
    }

    /// Conta as verificações, verdadeiras ou falsas.
    #[derive(Default)]
    struct Passwords {
        checks: Mutex<u32>,
        odoo: bool,
    }

    #[async_trait::async_trait]
    impl rules::PasswordVerifier for Passwords {
        async fn matches(&self, c: &AccountCredentials, password: &str) -> bool {
            *self.checks.lock().unwrap() += 1;
            c.password_hash == password
        }
        fn burn(&self, _: &str) {
            *self.checks.lock().unwrap() += 1;
        }
        async fn first_sign_in(&self, email: &str, _: &str) -> Option<Account> {
            self.odoo.then(|| account(Uuid::new_v4(), email))
        }
    }

    struct Challenges;

    impl rules::ChallengeSigner for Challenges {
        fn sign(&self, user_id: Uuid) -> Result<String, DomainError> {
            Ok(format!("mfa:{user_id}"))
        }
        fn verify(&self, token: &str) -> Option<Uuid> {
            token.strip_prefix("mfa:")?.parse().ok()
        }
    }

    /// Três tentativas por chave.
    #[derive(Default)]
    struct Throttle(Mutex<HashMap<String, u32>>);

    impl rules::SignInThrottle for Throttle {
        fn allow(&self, key: &str) -> bool {
            let mut all = self.0.lock().unwrap();
            let n = all.entry(key.into()).or_default();
            *n += 1;
            *n <= 3
        }
    }

    type Service = SignInService<
        OneAccount,
        FakeFactors,
        Sso,
        Passwords,
        Proofs,
        Challenges,
        Throttle,
        RecordingAuditSink,
    >;

    fn service(totp_enabled: bool, sso: Sso) -> Service {
        SignInService {
            accounts: OneAccount(Uuid::new_v4()),
            factors: FakeFactors(Factors {
                totp_enabled,
                passkeys: 0,
            }),
            sso,
            passwords: Passwords::default(),
            proofs: Proofs(None),
            challenges: Challenges,
            throttle: Throttle::default(),
            audit: RecordingAuditSink::default(),
        }
    }

    async fn enter(s: &Service, email: &str, password: &str) -> Result<SignInOutcome, DomainError> {
        s.with_password(LoginReq {
            email: email.into(),
            password: password.into(),
        })
        .await
    }

    async fn answer(s: &Service, token: &str, code: &str) -> Result<SignedInAccount, DomainError> {
        s.with_code(MfaReq {
            mfa_token: token.into(),
            code: code.into(),
        })
        .await
    }

    fn code<T>(r: Result<T, DomainError>) -> String {
        r.err().unwrap().code.to_string()
    }

    #[tokio::test]
    async fn a_wrong_password_and_an_unknown_account_look_the_same() {
        let s = service(false, Sso(false, false));
        assert_eq!(code(enter(&s, EMAIL, "x").await), "auth.unauthenticated");
        assert_eq!(
            code(enter(&s, "rui@teste.local", "x").await),
            "auth.unauthenticated"
        );
        // Uma verificação por pedido: a demora também é a mesma.
        assert_eq!(*s.passwords.checks.lock().unwrap(), 2);
        let ok = enter(&s, " ANA@teste.local ", "certa").await;
        assert!(matches!(ok, Ok(SignInOutcome::Proven(a)) if a.email == EMAIL));
    }

    #[tokio::test]
    async fn with_a_second_factor_the_password_alone_opens_nothing() {
        let s = service(true, Sso(false, false));
        let Ok(SignInOutcome::Challenge(challenge)) = enter(&s, EMAIL, "certa").await else {
            panic!("sem desafio");
        };
        assert_eq!(challenge.methods, ["totp"]);
        let token = challenge.mfa_token;
        assert_eq!(
            code(answer(&s, "outro", "123456").await),
            "auth.unauthenticated"
        );
        assert_eq!(
            code(answer(&s, &token, "000000").await),
            "auth.unauthenticated"
        );
        assert_eq!(answer(&s, &token, "123456").await.unwrap().email, EMAIL);
    }

    #[tokio::test]
    async fn after_too_many_attempts_even_the_right_answer_is_refused() {
        let s = service(true, Sso(false, false));
        for _ in 0..3 {
            let _ = enter(&s, EMAIL, "x").await;
        }
        assert_eq!(code(enter(&s, EMAIL, "certa").await), "rate_limited");
        let token = format!("mfa:{}", s.accounts.0);
        for _ in 0..3 {
            let _ = answer(&s, &token, "000000").await;
        }
        assert_eq!(code(answer(&s, &token, "123456").await), "rate_limited");
    }

    #[tokio::test]
    async fn mandatory_sso_refuses_the_password_only_after_the_throttle() {
        let member = service(false, Sso(true, false));
        for _ in 0..3 {
            assert_eq!(
                code(enter(&member, EMAIL, "certa").await),
                "invalid_argument"
            );
        }
        assert_eq!(code(enter(&member, EMAIL, "certa").await), "rate_limited");
        // Quem já tem conta e não é membro não fica preso pelo domínio (A3).
        let stranger = service(false, Sso(false, true));
        assert!(enter(&stranger, EMAIL, "certa").await.is_ok());
        assert_eq!(
            code(enter(&stranger, "rui@teste.local", "x").await),
            "invalid_argument"
        );
    }

    #[tokio::test]
    async fn an_unknown_account_may_be_born_from_odoo() {
        let mut s = service(false, Sso(false, false));
        s.passwords.odoo = true;
        let born = enter(&s, "rui@teste.local", "x").await;
        assert!(matches!(born, Ok(SignInOutcome::ProvenByOdoo(_))));
    }
}
