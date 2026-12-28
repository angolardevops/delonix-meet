//! Casos de uso da reposição da palavra-passe pedida pela própria pessoa.

use chrono::{Duration, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::{
    email_proof::AccountMailer, password_recovery as rules, validation::normalize_email,
};
use delonix_meet_facade::password_recovery::PasswordRecovery;
use seiva_core::ports::AuditSink;

use crate::account_mail::{record, sendable, MailToken};

pub struct PasswordRecoveryService<R, P, M, A> {
    pub repository: R,
    pub authority: P,
    pub mailer: M,
    pub audit: A,
    pub public_url: Option<String>,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

impl<R, P, M, A> PasswordRecovery for PasswordRecoveryService<R, P, M, A>
where
    R: rules::PasswordRecoveryRepository,
    P: rules::PasswordAuthority,
    M: AccountMailer,
    A: AuditSink,
{
    async fn ready(&self) -> Result<(), DomainError> {
        sendable(&self.mailer, &self.public_url).map(|_| ())
    }

    async fn issue(&self, email: String) -> Result<bool, DomainError> {
        let public_url = sendable(&self.mailer, &self.public_url)?;
        let email = normalize_email(&email);
        let account = self.repository.find_by_email(&email).await.map_err(boom)?;
        let Some(account) = account.filter(|a| a.email_verified) else {
            // Sem conta, ou com o endereço por provar: nada sai.
            return Ok(false);
        };
        // A palavra-passe de uma conta do Odoo é a do Odoo: um hash local novo
        // seria sobrescrito no próximo login.
        if self
            .authority
            .is_external(account.user_id)
            .await
            .map_err(boom)?
        {
            return Ok(false);
        }
        let token = MailToken::new("dlxr_");
        let reset = rules::NewReset {
            user_id: account.user_id,
            token_hash: token.hash,
            token_prefix: token.prefix,
            expires_at: Utc::now() + Duration::minutes(rules::VALIDADE_MINUTOS),
        };
        let outcome = self
            .repository
            .issue(&reset, rules::INTERVALO_SEGUNDOS)
            .await
            .map_err(boom)?;
        if outcome != rules::IssueOutcome::Issued {
            return Ok(false);
        }
        let (subject, body) =
            rules::mensagem(&account.locale, &rules::link(public_url, &token.token));
        self.mailer
            .enqueue(&email, subject, &body)
            .await
            .map_err(boom)?;
        record(
            &self.audit,
            account.user_id,
            "user.password_reset_requested",
            &reset.token_prefix,
        )
        .await;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_mail::testing::FakeMailer;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;
    use uuid::Uuid;

    struct FakeRepo {
        verified: bool,
        too_soon: bool,
        issued: Mutex<usize>,
    }

    #[async_trait::async_trait]
    impl rules::PasswordRecoveryRepository for FakeRepo {
        async fn find_by_email(
            &self,
            email: &str,
        ) -> Result<Option<rules::Candidate>, rules::RepositoryError> {
            Ok((email == "a@exemplo.ao").then(|| rules::Candidate {
                user_id: Uuid::nil(),
                locale: "pt".into(),
                email_verified: self.verified,
            }))
        }
        async fn issue(
            &self,
            _: &rules::NewReset,
            _: i64,
        ) -> Result<rules::IssueOutcome, rules::RepositoryError> {
            if self.too_soon {
                return Ok(rules::IssueOutcome::TooSoon { elapsed_secs: 1 });
            }
            *self.issued.lock().unwrap() += 1;
            Ok(rules::IssueOutcome::Issued)
        }
    }

    struct Odoo(bool);

    #[async_trait::async_trait]
    impl rules::PasswordAuthority for Odoo {
        async fn is_external(&self, _: Uuid) -> Result<bool, rules::RepositoryError> {
            Ok(self.0)
        }
    }

    type Service = PasswordRecoveryService<FakeRepo, Odoo, FakeMailer, RecordingAuditSink>;

    fn service(verified: bool, too_soon: bool, odoo: bool) -> Service {
        PasswordRecoveryService {
            repository: FakeRepo {
                verified,
                too_soon,
                issued: Mutex::new(0),
            },
            authority: Odoo(odoo),
            mailer: FakeMailer::on(),
            audit: RecordingAuditSink::default(),
            public_url: Some("https://meet.exemplo.ao".into()),
        }
    }

    #[tokio::test]
    async fn a_proven_address_gets_a_link() {
        let s = service(true, false, false);
        assert!(s.issue("  A@Exemplo.ao ".into()).await.unwrap());
        assert_eq!(s.mailer.sent()[0].0, "a@exemplo.ao");
        let token = s.mailer.token();
        assert!(token.starts_with("dlxr_"));
        assert!(!format!("{:?}", s.audit.entries()).contains(&token));
    }

    #[tokio::test]
    async fn nothing_leaves_for_unknown_unproven_odoo_or_repeated() {
        for (s, email) in [
            (service(true, false, false), "ninguem@exemplo.ao"),
            (service(false, false, false), "a@exemplo.ao"),
            (service(true, false, true), "a@exemplo.ao"),
            (service(true, true, false), "a@exemplo.ao"),
        ] {
            assert!(!s.issue(email.into()).await.unwrap());
            assert!(s.mailer.sent().is_empty());
            assert_eq!(*s.repository.issued.lock().unwrap(), 0);
            assert!(s.audit.entries().is_empty());
        }
    }

    #[tokio::test]
    async fn readiness_speaks_of_the_server_not_of_the_account() {
        let mut s = service(true, false, false);
        assert!(s.ready().await.is_ok());
        s.public_url = None;
        assert_eq!(s.ready().await.unwrap_err().code, "mail.public_url_missing");
        s.mailer = FakeMailer::off();
        assert_eq!(s.ready().await.unwrap_err().code, "mail.disabled");
    }
}
