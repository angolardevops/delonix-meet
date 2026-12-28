//! Caso de uso do registo de conta. O QUE acontece decide-o
//! [`registration::plan`]; aqui executa-se.

use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::identity::registration::{
    self, NewAccount, RegistrationPlan, RegistrationPolicy, RegistrationRepository,
    RegistrationRequest,
};
use delonix_meet_domain::identity::validation;
use delonix_meet_facade::registration::{RegisterReq, Registration};
use delonix_meet_facade::sign_in::SignedInAccount;
use seiva_core::ports::{AuditEntry, AuditSink};

const USERNAME_MIN: usize = 2;

pub struct RegistrationService<R, A> {
    pub repository: R,
    pub policy: RegistrationPolicy,
    pub audit: A,
}

fn request(cmd: RegisterReq) -> RegistrationRequest {
    let email = validation::normalize_email(&cmd.email);
    // Sem nome de utilizador, deriva da parte local do email.
    let typed = cmd.username.trim();
    let username = if typed.len() >= USERNAME_MIN {
        typed.to_string()
    } else {
        email.split('@').next().unwrap_or("admin").to_string()
    };
    RegistrationRequest {
        email,
        org_name: Some(cmd.org_name).filter(|n| !n.trim().is_empty()),
        username,
        password: cmd.password,
    }
}

impl<R, A> Registration for RegistrationService<R, A>
where
    R: RegistrationRepository,
    A: AuditSink,
{
    async fn register(&self, cmd: RegisterReq) -> Result<SignedInAccount, DomainError> {
        let request = request(cmd);
        // Recusa cedo, antes do argon2 (caro), o que já se sabe que não entra.
        // A decisão que conta é a segunda, dentro da transação.
        let now = self.repository.snapshot(&request.email).await?;
        registration::plan(&self.policy, &request, &now)?;
        let new = NewAccount {
            email: request.email.clone(),
            username: request.username.clone(),
            password_hash: crypto::hash_password(&request.password)
                .map_err(DomainError::internal)?,
        };
        let decide = |snapshot: &_| registration::plan(&self.policy, &request, snapshot);
        let (registered, plan) = self.repository.register(&new, &decide).await?;

        let (action, target) = match plan {
            RegistrationPlan::CreateOrganization { name, .. } => ("org.created", name),
            RegistrationPlan::JoinOrganization { .. } => {
                ("member.registered", request.email.clone())
            }
        };
        let account = registered.account;
        let entry = AuditEntry::new(account.id.to_string(), action, "ok")
            .in_tenant(Some(registered.org_id.to_string()))
            .with_detail("summary", target)
            .redacted();
        let _ = self.audit.record(&entry).await;
        // O auto-registo NÃO dá ramal (R278): ninguém da organização decidiu
        // esta entrada e o email não foi verificado.
        Ok(SignedInAccount {
            id: account.id,
            email: account.email,
            username: account.username,
            created_at: account.created_at,
            locale: account.locale,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_core::edition::{Edition, RegistrationMode, TenancyMode};
    use delonix_meet_domain::identity::registration::{Decision, InstallationSnapshot, Registered};
    use delonix_meet_domain::identity::sign_in::Account;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;
    use uuid::Uuid;

    /// O que se vê antes do trinco e o que se vê lá dentro.
    struct FakeRepo {
        before: InstallationSnapshot,
        locked: InstallationSnapshot,
        created: Mutex<Vec<(String, RegistrationPlan)>>,
    }

    #[async_trait::async_trait]
    impl RegistrationRepository for FakeRepo {
        async fn snapshot(&self, _: &str) -> Result<InstallationSnapshot, DomainError> {
            Ok(self.before.clone())
        }
        async fn register(
            &self,
            new: &NewAccount,
            decide: Decision<'_>,
        ) -> Result<(Registered, RegistrationPlan), DomainError> {
            let plan = decide(&self.locked)?;
            assert!(crypto::verify_password(
                "Uma-Frase-Boa-123",
                &new.password_hash
            ));
            let created = (new.username.clone(), plan.clone());
            self.created.lock().unwrap().push(created);
            let account = Account {
                id: Uuid::new_v4(),
                email: new.email.clone(),
                username: new.username.clone(),
                created_at: Utc::now(),
                locale: "pt".into(),
            };
            let org_id = Uuid::new_v4();
            Ok((Registered { account, org_id }, plan))
        }
    }

    fn service(
        mode: RegistrationMode,
        before: InstallationSnapshot,
        locked: InstallationSnapshot,
    ) -> RegistrationService<FakeRepo, RecordingAuditSink> {
        RegistrationService {
            repository: FakeRepo {
                before,
                locked,
                created: Mutex::default(),
            },
            policy: RegistrationPolicy {
                edition: Edition::Saas,
                mode,
                tenancy: TenancyMode::Single,
                allowed_domains: vec![],
            },
            audit: RecordingAuditSink::default(),
        }
    }

    fn with_users(single_org: Option<Uuid>) -> InstallationSnapshot {
        InstallationSnapshot {
            has_users: true,
            domain_taken: false,
            single_org,
        }
    }

    fn cmd(password: &str) -> RegisterReq {
        RegisterReq {
            org_name: "Kaeso Lda".into(),
            email: " Ana@Kaeso.ao ".into(),
            username: "a".into(),
            password: password.into(),
        }
    }

    #[tokio::test]
    async fn the_decision_that_counts_is_the_one_under_the_lock() {
        // Vazia ao espreitar, mas outra pessoa registou-se entretanto.
        let org = Uuid::new_v4();
        let s = service(
            RegistrationMode::Open,
            InstallationSnapshot::default(),
            with_users(Some(org)),
        );
        let account = s.register(cmd("Uma-Frase-Boa-123")).await.unwrap();
        assert_eq!(
            (&*account.email, &*account.username),
            ("ana@kaeso.ao", "ana")
        );
        let created = s.repository.created.lock().unwrap();
        let joined = RegistrationPlan::JoinOrganization {
            org_id: org,
            as_admin: false,
        };
        assert_eq!(created[0].1, joined);
    }

    #[tokio::test]
    async fn a_refused_registration_creates_nothing() {
        let closed = service(RegistrationMode::Closed, with_users(None), with_users(None));
        let e = closed.register(cmd("Uma-Frase-Boa-123")).await.unwrap_err();
        assert_eq!(e.code, "registration.closed");
        // Fechou entre a primeira decisão e a segunda.
        let raced = service(
            RegistrationMode::Closed,
            InstallationSnapshot::default(),
            with_users(None),
        );
        let e = raced.register(cmd("Uma-Frase-Boa-123")).await.unwrap_err();
        assert_eq!(e.code, "registration.closed");
        let weak = service(
            RegistrationMode::Open,
            InstallationSnapshot::default(),
            InstallationSnapshot::default(),
        );
        let e = weak.register(cmd("x")).await.unwrap_err();
        assert_eq!(e.code, "registration.invalid_password");
        for s in [closed, raced, weak] {
            assert!(s.repository.created.lock().unwrap().is_empty());
        }
    }
}
