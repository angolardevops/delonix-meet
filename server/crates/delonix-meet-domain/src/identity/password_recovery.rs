//! Reposição da palavra-passe pedida pela própria pessoa: prazos, texto do email
//! e portos.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

pub use super::api_key::RepositoryError;
pub use super::email_proof::IssueOutcome;

/// 1 h: um link que viaja por email vale menos tempo do que um token que o
/// administrador entrega à mão (24 h) — é o canal que mais fica esquecido numa
/// caixa de correio.
pub const VALIDADE_MINUTOS: i64 = 60;

/// Entre dois pedidos para a mesma conta. Sem isto, quem sabe um endereço
/// enchia a caixa de correio do dono e gastava o relay.
pub const INTERVALO_SEGUNDOS: i64 = 60;

/// O link que vai no email: o token no FRAGMENTO, que o browser não envia a
/// servidor nenhum.
pub fn link(public_url: &str, token: &str) -> String {
    format!("{public_url}/#/repor-password?token={token}")
}

pub fn mensagem(locale: &str, link: &str) -> (&'static str, String) {
    if locale.starts_with("en") {
        (
            "Reset your password",
            format!(
                "Someone (hopefully you) asked to reset the password of this Delonix Meet \
                 account.\n\nOpen this link within {VALIDADE_MINUTOS} minutes to choose a new \
                 one:\n\n{link}\n\nIf it wasn't you, ignore this message: your password stays \
                 the same until the link is used. Using it signs every session out.\n"
            ),
        )
    } else {
        (
            "Repor a palavra-passe",
            format!(
                "Alguém (esperamos que tenha sido você) pediu para repor a palavra-passe \
                 desta conta do Delonix Meet.\n\nAbra este link nos próximos \
                 {VALIDADE_MINUTOS} minutos para escolher uma nova:\n\n{link}\n\nSe não foi \
                 você, ignore esta mensagem: a palavra-passe não muda enquanto o link não for \
                 usado. Usá-lo termina todas as sessões.\n"
            ),
        )
    }
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub user_id: Uuid,
    pub locale: String,
    pub email_verified: bool,
}

/// Uma reposição a gravar. Leva o SHA-256 do token, nunca o token.
#[derive(Clone, Debug)]
pub struct NewReset {
    pub user_id: Uuid,
    pub token_hash: String,
    pub token_prefix: String,
    pub expires_at: DateTime<Utc>,
}

#[async_trait]
pub trait PasswordRecoveryRepository: Send + Sync {
    async fn find_by_email(&self, email: &str) -> Result<Option<Candidate>, RepositoryError>;
    /// Lê o intervalo, revoga a pendente de QUALQUER canal e grava a nova num só
    /// passo: dois tokens válidos para a mesma conta eram duas portas.
    async fn issue(
        &self,
        reset: &NewReset,
        interval_secs: i64,
    ) -> Result<IssueOutcome, RepositoryError>;
}

/// Quem manda na palavra-passe de uma conta (invariante 9).
#[async_trait]
pub trait PasswordAuthority: Send + Sync {
    /// A palavra-passe é a de um Odoo, e não a daqui?
    async fn is_external(&self, user_id: Uuid) -> Result<bool, RepositoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o_token_vai_no_fragmento() {
        let l = link("https://meet.exemplo.ao", "dlxr_abc");
        assert_eq!(l, "https://meet.exemplo.ao/#/repor-password?token=dlxr_abc");
        assert!(!l.split_once('#').unwrap().0.contains("dlxr_"));
    }

    #[test]
    fn a_mensagem_leva_o_link() {
        for locale in ["pt", "en", "zh"] {
            let (_, corpo) = mensagem(locale, "https://x/#/repor-password?token=t");
            assert!(
                corpo.contains("https://x/#/repor-password?token=t"),
                "{locale}"
            );
        }
    }
}
