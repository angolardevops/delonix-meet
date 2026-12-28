//! Prova do endereço de email de uma conta: prazos, texto do email e portos.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

pub use super::api_key::RepositoryError;

/// 24 h: chega para a pessoa ir à caixa de correio no mesmo dia, e não deixa
/// um link esquecido válido por uma semana.
pub const VALIDADE_HORAS: i64 = 24;

/// Entre dois pedidos da mesma pessoa. Sem isto, uma sessão roubada (ou um
/// clique repetido) enchia a caixa de correio da vítima e gastava o relay.
pub const INTERVALO_SEGUNDOS: i64 = 60;

/// O link que vai no email.
pub fn link(public_url: &str, token: &str) -> String {
    format!("{public_url}/#/verificar-email?token={token}")
}

/// O texto do email, na língua da conta (pt por omissão; en para quem a
/// escolheu). Texto simples: não há HTML a escapar nem imagens a seguir.
pub fn mensagem(locale: &str, email: &str, link: &str) -> (&'static str, String) {
    if locale.starts_with("en") {
        (
            "Confirm your email address",
            format!(
                "Someone (hopefully you) asked to confirm {email} as the address of a \
                 Delonix Meet account.\n\nOpen this link within {VALIDADE_HORAS} hours to \
                 confirm it:\n\n{link}\n\nIf it wasn't you, ignore this message: nothing \
                 changes until the link is opened.\n"
            ),
        )
    } else {
        (
            "Confirme o seu endereço de email",
            format!(
                "Alguém (esperamos que tenha sido você) pediu para confirmar {email} como \
                 endereço de uma conta do Delonix Meet.\n\nAbra este link nas próximas \
                 {VALIDADE_HORAS} horas para o confirmar:\n\n{link}\n\nSe não foi você, \
                 ignore esta mensagem: nada muda enquanto o link não for aberto.\n"
            ),
        )
    }
}

/// A conta e o que falta para o endereço dela estar provado.
#[derive(Clone, Debug)]
pub struct Account {
    pub email: String,
    pub locale: String,
    pub verified_at: Option<DateTime<Utc>>,
    /// Quando deixa de valer o link pendente, se houver um ainda válido.
    pub pending_until: Option<DateTime<Utc>>,
}

/// Um link a gravar. Leva o SHA-256 do token, nunca o token.
#[derive(Clone, Debug)]
pub struct NewLink {
    pub user_id: Uuid,
    pub email: String,
    pub token_hash: String,
    pub token_prefix: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueOutcome {
    Issued,
    /// Houve outro pedido há menos do que o intervalo; nada foi gravado.
    TooSoon {
        elapsed_secs: i64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcceptOutcome {
    Verified {
        user_id: Uuid,
        email: String,
        verified_at: DateTime<Utc>,
    },
    /// Errado, já usado, revogado ou inexistente. Não se distinguem.
    Unknown,
    Expired,
    /// A conta mudou de email depois do pedido.
    EmailChanged,
}

#[async_trait]
pub trait EmailProofRepository: Send + Sync {
    async fn account(&self, user_id: Uuid) -> Result<Option<Account>, RepositoryError>;
    /// Lê o intervalo, revoga o link pendente e grava o novo num só passo:
    /// dois pedidos simultâneos da mesma pessoa não passam os dois.
    async fn issue(
        &self,
        link: &NewLink,
        interval_secs: i64,
    ) -> Result<IssueOutcome, RepositoryError>;
    /// Consome o link uma única vez.
    async fn accept(&self, token_hash: &str) -> Result<AcceptOutcome, RepositoryError>;
}

/// O correio da plataforma para uma conta. Enfileira; não envia.
#[async_trait]
pub trait AccountMailer: Send + Sync {
    fn enabled(&self) -> bool;
    async fn enqueue(&self, to: &str, subject: &str, body: &str) -> Result<(), RepositoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o_token_vai_no_fragmento_e_nunca_na_query() {
        let l = link("https://meet.exemplo.ao", "dlxv_abc");
        assert_eq!(
            l,
            "https://meet.exemplo.ao/#/verificar-email?token=dlxv_abc"
        );
        // Tudo o que vem depois do `#` fica no browser: o `?` é do fragmento.
        let (antes, _) = l.split_once('#').unwrap();
        assert!(
            !antes.contains("dlxv_"),
            "o token não pode ir antes do #: {l}"
        );
    }

    #[test]
    fn a_mensagem_leva_o_link_nas_duas_linguas() {
        for locale in ["pt", "en", "fr"] {
            let (_, corpo) = mensagem(locale, "a@b.ao", "https://x/#/verificar-email?token=t");
            assert!(
                corpo.contains("https://x/#/verificar-email?token=t"),
                "{locale}: {corpo}"
            );
        }
    }
}
