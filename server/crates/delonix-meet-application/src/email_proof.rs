//! Casos de uso da prova do endereço de email.

use chrono::{Duration, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::email_proof as rules;
use delonix_meet_facade::email_proof::{
    AcceptEmailVerificationReq, AcceptedEmailVerification, EmailProof, EmailVerificationStatus,
    RequestOutcome, ACCOUNT_NOT_FOUND,
};
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::account_mail::{hash, record, sendable, MailToken};

pub struct EmailProofService<R, M, A> {
    pub repository: R,
    pub mailer: M,
    pub audit: A,
    pub public_url: Option<String>,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

impl<R: rules::EmailProofRepository, M, A> EmailProofService<R, M, A> {
    async fn account(&self, user_id: Uuid) -> Result<rules::Account, DomainError> {
        self.repository
            .account(user_id)
            .await
            .map_err(boom)?
            .ok_or_else(|| DomainError::not_found(ACCOUNT_NOT_FOUND))
    }
}

impl<R, M, A> EmailProof for EmailProofService<R, M, A>
where
    R: rules::EmailProofRepository,
    M: rules::AccountMailer,
    A: AuditSink,
{
    async fn status(&self, user_id: Uuid) -> Result<EmailVerificationStatus, DomainError> {
        let account = self.account(user_id).await?;
        let (status, expires_at) = match (account.verified_at, account.pending_until) {
            (Some(_), _) => ("verified", None),
            (None, Some(until)) => ("pending", Some(until)),
            (None, None) => ("unverified", None),
        };
        Ok(EmailVerificationStatus {
            status,
            email: account.email,
            expires_at,
        })
    }

    async fn request(&self, user_id: Uuid) -> Result<RequestOutcome, DomainError> {
        let account = self.account(user_id).await?;
        if account.verified_at.is_some() {
            return Ok(RequestOutcome::AlreadyVerified(EmailVerificationStatus {
                status: "verified",
                email: account.email,
                expires_at: None,
            }));
        }
        let public_url = sendable(&self.mailer, &self.public_url)?;
        let token = MailToken::new("dlxv_");
        let expires_at = Utc::now() + Duration::hours(rules::VALIDADE_HORAS);
        let link = rules::NewLink {
            user_id,
            email: account.email,
            token_hash: token.hash,
            token_prefix: token.prefix,
            expires_at,
        };
        if let rules::IssueOutcome::TooSoon { elapsed_secs } = self
            .repository
            .issue(&link, rules::INTERVALO_SEGUNDOS)
            .await
            .map_err(boom)?
        {
            return Ok(RequestOutcome::TooSoon {
                retry_after_secs: (rules::INTERVALO_SEGUNDOS - elapsed_secs) as u64,
            });
        }
        let (subject, body) = rules::mensagem(
            &account.locale,
            &link.email,
            &rules::link(public_url, &token.token),
        );
        self.mailer
            .enqueue(&link.email, subject, &body)
            .await
            .map_err(boom)?;
        record(
            &self.audit,
            user_id,
            "user.email_verification_sent",
            &link.token_prefix,
        )
        .await;
        Ok(RequestOutcome::Sent(EmailVerificationStatus {
            status: "sent",
            email: link.email,
            expires_at: Some(expires_at),
        }))
    }

    async fn accept(
        &self,
        cmd: AcceptEmailVerificationReq,
    ) -> Result<AcceptedEmailVerification, DomainError> {
        match self
            .repository
            .accept(&hash(&cmd.token))
            .await
            .map_err(boom)?
        {
            rules::AcceptOutcome::Verified {
                user_id,
                email,
                verified_at,
            } => {
                record(&self.audit, user_id, "user.email_verified", &email).await;
                Ok(AcceptedEmailVerification { email, verified_at })
            }
            rules::AcceptOutcome::Unknown => {
                Err(DomainError::not_found("email_verification.not_found"))
            }
            rules::AcceptOutcome::Expired => Err(DomainError::precondition(
                "email_verification.expired",
                "o link expirou — peça outro",
            )),
            rules::AcceptOutcome::EmailChanged => Err(DomainError::conflict(
                "email_verification.email_changed",
                "a conta mudou de email depois deste pedido — peça outro",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_mail::testing::FakeMailer;
    use chrono::{DateTime, Utc};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeRepo {
        verified_at: Option<DateTime<Utc>>,
        elapsed_secs: Option<i64>,
        issued: Mutex<Vec<rules::NewLink>>,
    }

    #[async_trait::async_trait]
    impl rules::EmailProofRepository for FakeRepo {
        async fn account(&self, _: Uuid) -> Result<Option<rules::Account>, rules::RepositoryError> {
            Ok(Some(rules::Account {
                email: "a@exemplo.ao".into(),
                locale: "pt".into(),
                verified_at: self.verified_at,
                pending_until: None,
            }))
        }
        async fn issue(
            &self,
            link: &rules::NewLink,
            _: i64,
        ) -> Result<rules::IssueOutcome, rules::RepositoryError> {
            if let Some(elapsed_secs) = self.elapsed_secs {
                return Ok(rules::IssueOutcome::TooSoon { elapsed_secs });
            }
            self.issued.lock().unwrap().push(link.clone());
            Ok(rules::IssueOutcome::Issued)
        }
        async fn accept(&self, h: &str) -> Result<rules::AcceptOutcome, rules::RepositoryError> {
            let all = self.issued.lock().unwrap();
            Ok(match all.iter().find(|l| l.token_hash == h) {
                Some(l) => rules::AcceptOutcome::Verified {
                    user_id: l.user_id,
                    email: l.email.clone(),
                    verified_at: Utc::now(),
                },
                None => rules::AcceptOutcome::Unknown,
            })
        }
    }

    fn service(
        repository: FakeRepo,
        mailer: FakeMailer,
    ) -> EmailProofService<FakeRepo, FakeMailer, RecordingAuditSink> {
        EmailProofService {
            repository,
            mailer,
            audit: RecordingAuditSink::default(),
            public_url: Some("https://meet.exemplo.ao".into()),
        }
    }

    #[tokio::test]
    async fn the_token_travels_only_by_email_and_proves_the_address() {
        let s = service(FakeRepo::default(), FakeMailer::on());
        let RequestOutcome::Sent(status) = s.request(Uuid::new_v4()).await.unwrap() else {
            panic!("o email devia ter saído");
        };
        let token = s.mailer.token();
        assert!(token.starts_with("dlxv_"));
        assert_eq!(
            (status.status, status.email.as_str()),
            ("sent", "a@exemplo.ao")
        );
        assert_ne!(s.repository.issued.lock().unwrap()[0].token_hash, token);
        assert!(!format!("{:?}", s.audit.entries()).contains(&token));
        let ok = s.accept(AcceptEmailVerificationReq { token }).await;
        assert_eq!(ok.ok().unwrap().email, "a@exemplo.ao");
        let wrong = AcceptEmailVerificationReq {
            token: "dlxv_x".into(),
        };
        assert_eq!(
            s.accept(wrong).await.err().unwrap().code,
            "email_verification.not_found"
        );
    }

    #[tokio::test]
    async fn without_mail_or_public_url_no_link_is_stored() {
        let s = service(FakeRepo::default(), FakeMailer::off());
        let e = s.request(Uuid::new_v4()).await.err().unwrap();
        assert_eq!(e.code, "mail.disabled");
        assert!(s.repository.issued.lock().unwrap().is_empty());
        let mut s = service(FakeRepo::default(), FakeMailer::on());
        s.public_url = None;
        let e = s.request(Uuid::new_v4()).await.err().unwrap();
        assert_eq!(e.code, "mail.public_url_missing");
        assert!(s.repository.issued.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_verified_or_repeated_request_sends_nothing() {
        let verified = FakeRepo {
            verified_at: Some(Utc::now()),
            ..FakeRepo::default()
        };
        let s = service(verified, FakeMailer::on());
        let out = s.request(Uuid::new_v4()).await.unwrap();
        assert!(matches!(out, RequestOutcome::AlreadyVerified(_)));
        assert!(s.mailer.sent().is_empty());
        let recent = FakeRepo {
            elapsed_secs: Some(43),
            ..FakeRepo::default()
        };
        let s = service(recent, FakeMailer::on());
        let out = s.request(Uuid::new_v4()).await.unwrap();
        assert!(matches!(
            out,
            RequestOutcome::TooSoon {
                retry_after_secs: 17
            }
        ));
        assert!(s.mailer.sent().is_empty());
    }
}
