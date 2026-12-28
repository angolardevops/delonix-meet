//! Casos de uso da entrada por SSO. O IdP é escolhido pelo administrador da
//! organização e pode afirmar o email que quiser: o email não prova pertença
//! (R130).

use delonix_meet_core::{crypto, DomainError, ErrorKind};
use delonix_meet_domain::identity::factors::FactorSource;
use delonix_meet_domain::identity::sign_in::{Account, ChallengeSigner};
use delonix_meet_domain::identity::sso as rules;
use delonix_meet_facade::sign_in::SignedInAccount;
use delonix_meet_facade::sso::{Sso, SsoCheck, SsoReturn, SsoSignIn, StartSso};
use rules::{FederatedIdentity, SsoLoginDecision};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct SsoService<R, P, O, F, C, A> {
    pub repository: R,
    pub provider: P,
    pub organizations: O,
    pub factors: F,
    pub challenges: C,
    pub audit: A,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn not_found() -> DomainError {
    DomainError::new(ErrorKind::NotFound, "not_found", "not found")
}

fn required(value: Option<String>, message: &'static str) -> Result<String, DomainError> {
    value.ok_or_else(|| DomainError::invalid("invalid_argument", message))
}

fn refusal_message(code: &str) -> &'static str {
    match code {
        rules::SSO_IDENTITY_AMBIGUOUS => {
            "Esta identidade está ligada a mais do que uma conta — um administrador tem de as juntar."
        }
        rules::SSO_LINK_UNPROVEN => {
            "Já existe uma conta com este email, e não foi possível provar que é sua — entre com a palavra-passe."
        }
        rules::SSO_IDENTITY_MISMATCH => {
            "Esta conta já está ligada a outro fornecedor de identidade."
        }
        rules::SSO_ACCOUNT_NOT_IN_ORG => {
            "Esta conta não é membro activo desta organização — o SSO dela não a abre."
        }
        rules::SSO_DOMAIN_NOT_VERIFIED => {
            "Esta organização ainda não provou a posse do domínio de email (Definições → Domínio) — um admin tem de publicar o registo DNS TXT antes de novas contas poderem entrar por SSO."
        }
        _ => "O email devolvido pelo IdP não é do domínio desta organização.",
    }
}

impl<R, P, O, F, C, A> SsoService<R, P, O, F, C, A>
where
    R: rules::SsoRepository,
    P: rules::IdentityProvider,
    O: rules::OrganizationTrust,
    F: FactorSource,
    C: ChallengeSigner,
    A: AuditSink,
{
    /// A entrada por SSO fica na trilha depois de a sessão estar aberta.
    pub async fn signed_in(&self, org_id: Uuid, user_id: Uuid, email: &str) {
        tracing::info!(%email, "SSO login success");
        self.record(org_id, user_id, "auth.sso_login", email).await;
    }

    async fn record(&self, org_id: Uuid, user_id: Uuid, action: &str, email: &str) {
        let entry = AuditEntry::new(user_id.to_string(), action, "ok")
            .in_tenant(Some(org_id.to_string()))
            .with_detail("summary", email)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }

    /// Uma recusa fica sempre na trilha, com a conta em causa se houver.
    async fn refuse(
        &self,
        org_id: Uuid,
        account: Option<Uuid>,
        identity: &FederatedIdentity,
        code: &'static str,
    ) -> DomainError {
        tracing::warn!(
            email = %identity.email, %org_id, code,
            sso_provider = %identity.issuer, sso_subject = %identity.subject,
            "SSO recusado"
        );
        let who = account.unwrap_or(Uuid::nil());
        self.record(org_id, who, "auth.sso_refused", &identity.email)
            .await;
        DomainError::forbidden(code).with_message(refusal_message(code))
    }

    /// A conta encontra-se PRIMEIRO pela identidade federada (iss, sub), e só
    /// depois pelo email. Um IdP pode deixar o utilizador mudar o próprio email
    /// (o Odoo deixa): procurar pelo email primeiro entregava a conta de um
    /// colega a quem lhe copiasse o endereço.
    async fn find_account(
        &self,
        org_id: Uuid,
        identity: &FederatedIdentity,
    ) -> Result<Option<Account>, DomainError> {
        let mut bound = self
            .repository
            .accounts_of_identity(&identity.issuer, &identity.subject)
            .await
            .map_err(boom)?;
        if bound.len() > 1 {
            // Escolher uma seria autoridade por sorteio (invariante 9).
            let first = Some(bound[0].id);
            let code = rules::SSO_IDENTITY_AMBIGUOUS;
            return Err(self.refuse(org_id, first, identity, code).await);
        }
        match bound.pop() {
            Some(account) => Ok(Some(account)),
            None => self
                .repository
                .account_by_email(&identity.email)
                .await
                .map_err(boom),
        }
    }

    /// Uma conta fica presa ao (iss, sub) que a autenticou, nunca ao email
    /// (A1). Ligar uma conta por ligar é dá-la a quem o IdP diz que tem aquele
    /// email: só com a prova do directório ou com um email que o IdP garanta.
    async fn check_binding(
        &self,
        org_id: Uuid,
        account: &Account,
        identity: &FederatedIdentity,
    ) -> Result<(), DomainError> {
        let binding = self.repository.binding(account.id).await.map_err(boom)?;
        let Some(binding) = binding else {
            return Ok(());
        };
        let code = if binding.provider.is_empty() {
            let odoo_url = self.repository.odoo_url(org_id).await.map_err(boom)?;
            let url = odoo_url.as_deref();
            if rules::directory_proves_identity(org_id, &binding, identity, url)
                || rules::verified_email_proves_identity(org_id, &binding, identity)
            {
                return Ok(());
            }
            rules::SSO_LINK_UNPROVEN
        } else if binding.provider == identity.issuer && binding.subject == identity.subject {
            return Ok(());
        } else {
            rules::SSO_IDENTITY_MISMATCH
        };
        Err(self.refuse(org_id, Some(account.id), identity, code).await)
    }

    async fn provision(
        &self,
        org_id: Uuid,
        identity: &FederatedIdentity,
    ) -> Result<Account, DomainError> {
        // Uma palavra-passe que ninguém conhece.
        let password_hash =
            crypto::hash_password(&Uuid::new_v4().to_string()).map_err(DomainError::internal)?;
        let new = rules::FederatedAccount {
            org_id,
            identity,
            password_hash,
        };
        let account = self.repository.provision(&new).await?;
        tracing::info!(email = %identity.email, %org_id, "SSO JIT provisioned new user");
        self.record(org_id, account.id, "auth.sso_provisioned", &identity.email)
            .await;
        self.organizations.on_join(org_id, account.id).await;
        Ok(account)
    }

    async fn admit(
        &self,
        org_id: Uuid,
        identity: &FederatedIdentity,
    ) -> Result<Account, DomainError> {
        let existing = self.find_account(org_id, identity).await?;
        let member = match &existing {
            Some(a) => Some(self.organizations.is_full_member(org_id, a.id).await?),
            None => None,
        };
        if let Some(account) = &existing {
            self.check_binding(org_id, account, identity).await?;
        }
        let org_domain = self.repository.org_domain(org_id).await.map_err(boom)?;
        let org_domain = org_domain.ok_or_else(not_found)?;
        let verified = self.organizations.domain_is_verified(org_id).await?;
        let decision = rules::sso_login_decision(&identity.email, &org_domain, member, verified);
        if let SsoLoginDecision::Refuse(code) = decision {
            let who = existing.map(|a| a.id);
            return Err(self.refuse(org_id, who, identity, code).await);
        }
        let Some(account) = existing else {
            return self.provision(org_id, identity).await;
        };
        let _ = self.repository.bind(account.id, identity).await;
        Ok(account)
    }
}

impl<R, P, O, F, C, A> Sso for SsoService<R, P, O, F, C, A>
where
    R: rules::SsoRepository,
    P: rules::IdentityProvider,
    O: rules::OrganizationTrust,
    F: FactorSource,
    C: ChallengeSigner,
    A: AuditSink,
{
    async fn check(&self, domain: String) -> Result<SsoCheck, DomainError> {
        let domain = domain.trim().to_lowercase();
        let enforced = if domain.is_empty() {
            None
        } else {
            self.repository.enforcement(&domain).await.map_err(boom)?
        };
        Ok(SsoCheck {
            sso_enabled: enforced.is_some(),
            enforce_sso: enforced.unwrap_or(false),
        })
    }

    async fn start(&self, cmd: StartSso) -> Result<String, DomainError> {
        let domain = required(cmd.domain, "domain is required")?;
        let domain = domain.trim().to_lowercase();
        let config = self.repository.provider_by_domain(&domain).await;
        let config = config.map_err(boom)?.ok_or_else(not_found)?;
        let started = self.provider.start(&config).await?;
        let pending = rules::PendingSignIn {
            verifier: started.verifier,
            org_id: config.org_id,
            nonce: started.nonce,
            next: cmd.next.as_deref().and_then(rules::sso_safe_next),
        };
        self.repository
            .save_pending(&started.state, &pending)
            .await
            .map_err(boom)?;
        tracing::info!(%domain, org_id = %config.org_id, "SSO login redirect → IdP");
        Ok(started.url)
    }

    async fn finish(&self, cmd: SsoReturn) -> Result<SsoSignIn, DomainError> {
        let code = required(cmd.code, "code is required")?;
        let state = required(cmd.state, "state is required")?;
        let pending = self.repository.take_pending(&state).await.map_err(boom)?;
        let pending = pending.ok_or_else(|| {
            DomainError::new(
                ErrorKind::Unauthenticated,
                "auth.unauthenticated",
                "unauthorized",
            )
        })?;
        let org_id = pending.org_id;
        let config = self.repository.provider_of(org_id).await.map_err(boom)?;
        let config = config.ok_or_else(not_found)?;
        let identity = self.provider.finish(&config, &code, &pending).await?;
        let account = self.admit(org_id, &identity).await?;

        // O IdP ser o factor de quem o administra não é ser o segundo factor
        // DESTA conta: quem o activou aqui quer os dois (A4).
        let factors = self.factors.factors(account.id).await.map_err(boom)?;
        let mfa_token = if factors.any() {
            self.record(org_id, account.id, "auth.mfa_challenge", &identity.email)
                .await;
            Some(self.challenges.sign(account.id)?)
        } else {
            None
        };
        Ok(SsoSignIn {
            account: SignedInAccount {
                id: account.id,
                email: account.email,
                username: account.username,
                created_at: account.created_at,
                locale: account.locale,
            },
            org_id,
            next: pending.next,
            mfa_token,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::identity::factors::Factors;
    use rules::{
        AccountBinding, AuthorizationStart, FederatedAccount, IdentityProviderConfig,
        PendingSignIn, RepositoryError,
    };
    use seiva_core::testing::RecordingAuditSink;
    use std::collections::HashMap;
    use std::sync::Mutex;

    const IDP: &str = "https://idp.kaeso.ao";
    const EMAIL: &str = "ana@kaeso.ao";

    fn account(id: Uuid) -> Account {
        Account {
            id,
            email: EMAIL.into(),
            username: "ana".into(),
            created_at: Utc::now(),
            locale: "pt".into(),
        }
    }

    /// Uma organização (`kaeso.ao`) e as contas com o email de Ana.
    #[derive(Default)]
    struct FakeRepo {
        org: Uuid,
        accounts: Vec<(Uuid, AccountBinding)>,
        odoo_url: Option<String>,
        pending: Mutex<HashMap<String, PendingSignIn>>,
        bound: Mutex<Vec<Uuid>>,
        born: Mutex<usize>,
    }

    impl FakeRepo {
        fn config(&self) -> IdentityProviderConfig {
            IdentityProviderConfig {
                org_id: self.org,
                issuer_url: IDP.into(),
                client_id: "meet".into(),
                client_secret: String::new(),
            }
        }
    }

    #[async_trait::async_trait]
    impl rules::SsoRepository for FakeRepo {
        async fn enforcement(&self, domain: &str) -> Result<Option<bool>, RepositoryError> {
            Ok((domain == "kaeso.ao").then_some(true))
        }
        async fn provider_by_domain(
            &self,
            domain: &str,
        ) -> Result<Option<IdentityProviderConfig>, RepositoryError> {
            Ok((domain == "kaeso.ao").then(|| self.config()))
        }
        async fn provider_of(
            &self,
            _: Uuid,
        ) -> Result<Option<IdentityProviderConfig>, RepositoryError> {
            Ok(Some(self.config()))
        }
        async fn save_pending(&self, s: &str, p: &PendingSignIn) -> Result<(), RepositoryError> {
            self.pending.lock().unwrap().insert(s.into(), p.clone());
            Ok(())
        }
        async fn take_pending(&self, s: &str) -> Result<Option<PendingSignIn>, RepositoryError> {
            Ok(self.pending.lock().unwrap().remove(s))
        }
        async fn accounts_of_identity(
            &self,
            issuer: &str,
            subject: &str,
        ) -> Result<Vec<Account>, RepositoryError> {
            let mine = |b: &AccountBinding| b.provider == issuer && b.subject == subject;
            let found = self.accounts.iter().filter(|(_, b)| mine(b));
            Ok(found.map(|(id, _)| account(*id)).collect())
        }
        async fn account_by_email(&self, email: &str) -> Result<Option<Account>, RepositoryError> {
            let first = self.accounts.first().filter(|_| email == EMAIL);
            Ok(first.map(|(id, _)| account(*id)))
        }
        async fn binding(&self, id: Uuid) -> Result<Option<AccountBinding>, RepositoryError> {
            let found = self.accounts.iter().find(|(a, _)| *a == id);
            Ok(found.map(|(_, b)| b.clone()))
        }
        async fn org_domain(&self, _: Uuid) -> Result<Option<String>, RepositoryError> {
            Ok(Some("kaeso.ao".into()))
        }
        async fn odoo_url(&self, _: Uuid) -> Result<Option<String>, RepositoryError> {
            Ok(self.odoo_url.clone())
        }
        async fn bind(&self, id: Uuid, _: &FederatedIdentity) -> Result<(), RepositoryError> {
            self.bound.lock().unwrap().push(id);
            Ok(())
        }
        async fn provision(&self, _: &FederatedAccount<'_>) -> Result<Account, DomainError> {
            *self.born.lock().unwrap() += 1;
            Ok(account(Uuid::new_v4()))
        }
    }

    /// Afirma sempre a mesma identidade.
    struct FakeIdp(FederatedIdentity);

    #[async_trait::async_trait]
    impl rules::IdentityProvider for FakeIdp {
        async fn start(
            &self,
            _: &IdentityProviderConfig,
        ) -> Result<AuthorizationStart, DomainError> {
            Ok(AuthorizationStart {
                url: IDP.into(),
                state: "estado".into(),
                nonce: "n".into(),
                verifier: "v".into(),
            })
        }
        async fn finish(
            &self,
            _: &IdentityProviderConfig,
            _: &str,
            _: &PendingSignIn,
        ) -> Result<FederatedIdentity, DomainError> {
            Ok(self.0.clone())
        }
    }

    struct Trust {
        member: bool,
        verified: bool,
    }

    #[async_trait::async_trait]
    impl rules::OrganizationTrust for Trust {
        async fn is_full_member(&self, _: Uuid, _: Uuid) -> Result<bool, DomainError> {
            Ok(self.member)
        }
        async fn domain_is_verified(&self, _: Uuid) -> Result<bool, DomainError> {
            Ok(self.verified)
        }
        async fn on_join(&self, _: Uuid, _: Uuid) {}
    }

    struct FakeFactors(bool);

    #[async_trait::async_trait]
    impl FactorSource for FakeFactors {
        async fn factors(&self, _: Uuid) -> Result<Factors, RepositoryError> {
            Ok(Factors {
                totp_enabled: self.0,
                passkeys: 0,
            })
        }
    }

    struct Challenges;

    impl ChallengeSigner for Challenges {
        fn sign(&self, user_id: Uuid) -> Result<String, DomainError> {
            Ok(user_id.to_string())
        }
        fn verify(&self, _: &str) -> Option<Uuid> {
            None
        }
    }

    type Service =
        SsoService<FakeRepo, FakeIdp, Trust, FakeFactors, Challenges, RecordingAuditSink>;

    /// Organização com o domínio provado; Ana é membro de cada conta dada.
    fn service(accounts: Vec<AccountBinding>) -> Service {
        let accounts = accounts.into_iter().map(|b| (Uuid::new_v4(), b));
        SsoService {
            repository: FakeRepo {
                org: Uuid::new_v4(),
                accounts: accounts.collect(),
                ..FakeRepo::default()
            },
            provider: FakeIdp(FederatedIdentity {
                issuer: IDP.into(),
                subject: "7".into(),
                email: EMAIL.into(),
                email_verified: false,
                name: "Ana".into(),
            }),
            organizations: Trust {
                member: true,
                verified: true,
            },
            factors: FakeFactors(false),
            challenges: Challenges,
            audit: RecordingAuditSink::default(),
        }
    }

    fn bound_to(provider: &str, subject: &str) -> AccountBinding {
        AccountBinding {
            provider: provider.into(),
            subject: subject.into(),
            ..AccountBinding::default()
        }
    }

    async fn enter(s: &Service) -> Result<SsoSignIn, DomainError> {
        let cmd = StartSso {
            domain: Some(" Kaeso.AO ".into()),
            next: Some("/#/rooms".into()),
        };
        s.start(cmd).await?;
        back(s).await
    }

    async fn back(s: &Service) -> Result<SsoSignIn, DomainError> {
        s.finish(SsoReturn {
            code: Some("c".into()),
            state: Some("estado".into()),
        })
        .await
    }

    async fn refusal(s: &Service) -> &'static str {
        let code = enter(s).await.err().unwrap().code;
        assert!(s.repository.bound.lock().unwrap().is_empty());
        assert_eq!(*s.repository.born.lock().unwrap(), 0);
        code
    }

    #[tokio::test]
    async fn a_bound_account_enters_and_the_state_works_once() {
        let s = service(vec![bound_to(IDP, "7")]);
        let entered = enter(&s).await.ok().unwrap();
        assert_eq!(entered.account.id, s.repository.accounts[0].0);
        assert_eq!(entered.next.as_deref(), Some("/#/rooms"));
        assert!(entered.mfa_token.is_none());
        assert_eq!(back(&s).await.err().unwrap().code, "auth.unauthenticated");
    }

    #[tokio::test]
    async fn an_email_the_idp_does_not_vouch_for_does_not_take_over_an_account() {
        let mut s = service(vec![AccountBinding::default()]);
        assert_eq!(refusal(&s).await, rules::SSO_LINK_UNPROVEN);
        // Com o email garantido, liga-se.
        s.provider.0.email_verified = true;
        assert!(enter(&s).await.is_ok());
        assert_eq!(s.repository.bound.lock().unwrap().len(), 1);
        // Mas nunca uma conta gerida pelo Odoo de outra organização.
        let mut s = service(vec![AccountBinding {
            odoo_org_id: Some(Uuid::new_v4()),
            ..AccountBinding::default()
        }]);
        s.provider.0.email_verified = true;
        assert_eq!(refusal(&s).await, rules::SSO_LINK_UNPROVEN);
    }

    #[tokio::test]
    async fn the_directory_proves_its_own_accounts_only() {
        let managed = |uid| AccountBinding {
            odoo_uid: Some(uid),
            ..AccountBinding::default()
        };
        let with = |uid, url: &str| {
            let mut s = service(vec![managed(uid)]);
            s.repository.accounts[0].1.odoo_org_id = Some(s.repository.org);
            s.repository.odoo_url = Some(url.into());
            s
        };
        assert!(enter(&with(7, "https://IDP.kaeso.ao/web")).await.is_ok());
        for s in [with(8, IDP), with(7, "https://outro.kaeso.ao")] {
            assert_eq!(refusal(&s).await, rules::SSO_LINK_UNPROVEN);
        }
    }

    #[tokio::test]
    async fn another_identity_or_an_ambiguous_one_is_refused() {
        let other = service(vec![bound_to("https://outro.ao", "7")]);
        assert_eq!(refusal(&other).await, rules::SSO_IDENTITY_MISMATCH);
        let twice = service(vec![bound_to(IDP, "7"), bound_to(IDP, "7")]);
        assert_eq!(refusal(&twice).await, rules::SSO_IDENTITY_AMBIGUOUS);
    }

    #[tokio::test]
    async fn only_members_and_people_of_a_proven_domain_enter() {
        let mut stranger = service(vec![bound_to(IDP, "7")]);
        stranger.organizations.member = false;
        assert_eq!(refusal(&stranger).await, rules::SSO_ACCOUNT_NOT_IN_ORG);

        let mut unproven = service(vec![]);
        unproven.organizations.verified = false;
        assert_eq!(refusal(&unproven).await, rules::SSO_DOMAIN_NOT_VERIFIED);

        let mut outsider = service(vec![]);
        outsider.provider.0.email = "ana@outra.ao".into();
        assert_eq!(refusal(&outsider).await, rules::SSO_EMAIL_DOMAIN_MISMATCH);

        let newcomer = service(vec![]);
        assert!(enter(&newcomer).await.is_ok());
        assert_eq!(*newcomer.repository.born.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_local_second_factor_is_still_asked_for() {
        let mut s = service(vec![bound_to(IDP, "7")]);
        s.factors = FakeFactors(true);
        let entered = enter(&s).await.ok().unwrap();
        assert_eq!(entered.mfa_token, Some(entered.account.id.to_string()));
    }

    #[tokio::test]
    async fn the_domain_check_answers_no_for_what_it_does_not_know() {
        let s = service(vec![]);
        for (domain, expected) in [(" KAESO.ao", true), ("", false), ("outra.ao", false)] {
            let check = s.check(domain.into()).await.ok().unwrap();
            assert_eq!((check.sso_enabled, check.enforce_sso), (expected, expected));
        }
    }
}
