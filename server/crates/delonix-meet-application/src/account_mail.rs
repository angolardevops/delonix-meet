//! O que a prova de email e a reposição da palavra-passe têm em comum: um token
//! que só viaja por email, e as pré-condições de o conseguir mandar.

use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::identity::email_proof::AccountMailer;
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

const PREFIX_LEN: usize = 12;

pub(crate) struct MailToken {
    pub token: String,
    pub hash: String,
    pub prefix: String,
}

impl MailToken {
    pub fn new(kind: &str) -> Self {
        let token = crypto::prefixed_token(kind);
        Self {
            hash: hash(&token),
            prefix: token.chars().take(PREFIX_LEN).collect(),
            token,
        }
    }
}

pub(crate) fn hash(token: &str) -> String {
    crypto::sha256_hex(token.trim())
}

/// O endereço público, se o servidor conseguir mandar um link. Corre ANTES de
/// criar o token: não se promete um email que não vai sair.
pub(crate) fn sendable<'a>(
    mailer: &impl AccountMailer,
    public_url: &'a Option<String>,
) -> Result<&'a str, DomainError> {
    if !mailer.enabled() {
        return Err(DomainError::precondition(
            "mail.disabled",
            "o correio não está configurado neste servidor",
        ));
    }
    public_url.as_deref().ok_or_else(|| {
        DomainError::precondition(
            "mail.public_url_missing",
            "o servidor não sabe o seu endereço público (PUBLIC_URL) e não escreve links",
        )
    })
}

/// Um acto da própria pessoa: sem organização, que a trilha resolve.
pub(crate) async fn record(audit: &impl AuditSink, user_id: Uuid, action: &str, summary: &str) {
    let entry = AuditEntry::new(user_id.to_string(), action, "ok")
        .with_detail("summary", summary)
        .redacted();
    let _ = audit.record(&entry).await;
}

#[cfg(test)]
pub(crate) mod testing {
    use super::AccountMailer;
    use delonix_meet_domain::identity::email_proof::RepositoryError;
    use std::sync::Mutex;

    pub struct FakeMailer {
        enabled: bool,
        sent: Mutex<Vec<(String, String)>>,
    }

    impl FakeMailer {
        pub fn on() -> Self {
            Self {
                enabled: true,
                sent: Mutex::default(),
            }
        }
        pub fn off() -> Self {
            Self {
                enabled: false,
                ..Self::on()
            }
        }
        /// (destinatário, corpo).
        pub fn sent(&self) -> Vec<(String, String)> {
            self.sent.lock().unwrap().clone()
        }
        /// O token do último email.
        pub fn token(&self) -> String {
            let sent = self.sent();
            let (_, body) = sent.last().expect("nenhum email");
            let (_, rest) = body.split_once("token=").expect("sem link");
            rest.split_whitespace().next().unwrap().to_string()
        }
    }

    #[async_trait::async_trait]
    impl AccountMailer for FakeMailer {
        fn enabled(&self) -> bool {
            self.enabled
        }
        async fn enqueue(&self, to: &str, _: &str, body: &str) -> Result<(), RepositoryError> {
            self.sent.lock().unwrap().push((to.into(), body.into()));
            Ok(())
        }
    }
}
