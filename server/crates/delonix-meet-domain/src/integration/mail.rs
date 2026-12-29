//! Correio: a caixa de saída e a política de repetição.
//!
//! **Isto não sabe nada sobre convites nem sobre passwords.** Quem quer mandar
//! uma mensagem enfileira-a; os casos de uso vivem nos seus módulos.

use async_trait::async_trait;
use delonix_meet_core::{
    jobs::{Failure, Retry, RETRY_WEBHOOK},
    DomainError,
};
use uuid::Uuid;

use crate::scheduling::calendar::Method;

/// A política dos webhooks: cinco tentativas, 30 s a 1 h, ±20 % de espalhamento.
/// Um relay que esteve em baixo não recebe tudo o que falhou no mesmo segundo.
pub const RETRY: Retry = RETRY_WEBHOOK;

/// Para que serve uma mensagem. Fica em texto na base (uma mensagem nova não
/// exige migração), mas quem enfileira passa por aqui — assim a lista das
/// mensagens que existem está num só sítio e não espalhada por literais.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Reposição de password pedida pela própria pessoa (E3, por fazer).
    PasswordReset,
    /// Convite para uma organização (E2, por fazer).
    Invitation,
    /// Confirmação de endereço de email (pré-requisito do E3).
    EmailVerification,
    /// Convite de uma REUNIÃO para um endereço externo, que não tem conta aqui
    /// (`meeting_invite_mail`). Não passa pelo centro de notificações de
    /// propósito: esse exige conta, preferência por canal e endereço provado —
    /// e um convidado de fora não tem nenhuma das três.
    MeetingInvitation,
    /// Uma notificação do centro de notificações (G8) entregue por correio:
    /// convite para reunião, hora mudada, «a começar», gravação pronta. O que
    /// sai depende da preferência da pessoa por tipo e canal.
    Notification,
}

impl Purpose {
    /// O catálogo FECHADO, para quem valida um filtro.
    pub const ALL: [Purpose; 5] = [
        Purpose::PasswordReset,
        Purpose::Invitation,
        Purpose::EmailVerification,
        Purpose::MeetingInvitation,
        Purpose::Notification,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Purpose::PasswordReset => "password_reset",
            Purpose::Invitation => "invitation",
            Purpose::MeetingInvitation => "meeting_invitation",
            Purpose::EmailVerification => "email_verification",
            Purpose::Notification => "notification",
        }
    }

    pub fn parse(s: &str) -> Option<Purpose> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }
}

/// Um calendário a viajar DENTRO da mensagem.
///
/// Sem isto, um convite nosso é um link que alguém tem de copiar para a agenda à
/// mão — e é a razão número 2 por que se perde a comparação com o Teams
/// (levantamento de 2026-10-13). Com isto, o Outlook e o Google mostram
/// «aceitar/recusar» e, no remarcar, SUBSTITUEM o evento em vez de criar outro.
pub struct Calendar<'a> {
    /// O texto iCalendar já construído (`scheduling::calendar::ics`).
    pub ics: &'a str,
    /// O `METHOD` de dentro do texto. Vai TAMBÉM no `Content-Type` da parte,
    /// porque é de lá que os clientes de correio o lêem — um `REQUEST` sem ele
    /// é tratado como um anexo qualquer.
    pub method: Method,
}

/// Uma mensagem a enfileirar.
pub struct Outgoing<'a> {
    /// A organização em cujo nome se envia, quando há uma. `None` para correio
    /// da plataforma ou de uma conta sem org.
    pub org_id: Option<Uuid>,
    pub purpose: Purpose,
    pub to: &'a str,
    pub subject: &'a str,
    pub body: &'a str,
    /// Chave de dedupe, para quem enfileira a partir de um produtor
    /// **repetível** — o lembrete de reunião é um passo de varrimento e uma
    /// notificação pode nascer outra vez depois de um reinício. Com chave, a
    /// segunda tentativa para o mesmo endereço **não** cria mensagem nova.
    ///
    /// `None` para tudo o que é pedido à mão (reposição de password, convite,
    /// prova de endereço): aí quem pede outra vez QUER outra mensagem.
    pub dedupe_key: Option<&'a str>,
    /// Um convite de calendário a anexar. `None` na esmagadora maioria das
    /// mensagens — só as de reunião o levam.
    pub calendar: Option<Calendar<'a>>,
}

/// Uma mensagem levada da fila para enviar.
#[derive(Debug, Clone)]
pub struct QueuedMail {
    pub id: Uuid,
    /// Decide por que relay a mensagem sai: o da organização, se tiver um
    /// ligado; senão o do operador.
    pub org_id: Option<Uuid>,
    pub to: String,
    pub subject: String,
    pub body: String,
    /// O convite de calendário, quando a mensagem leva um.
    pub calendar_ics: Option<String>,
    /// O `METHOD` de dentro do `.ics`, para o pôr no `Content-Type` da parte.
    pub calendar_method: Option<String>,
    pub attempt: i32,
}

/// Porque é que uma mensagem não saiu.
///
/// `Permanent` é o que repetir não cura: endereço inválido, configuração errada.
/// Gastaria as tentativas que servem para o relay em baixo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendError {
    pub reason: String,
    pub failure: Failure,
}

impl SendError {
    pub fn permanent(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            failure: Failure::Permanent,
        }
    }

    pub fn transient(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            failure: Failure::Transient,
        }
    }
}

#[async_trait]
pub trait MailQueue: Send + Sync {
    async fn claim(&self) -> Result<Vec<QueuedMail>, DomainError>;
    async fn sent(&self, id: Uuid) -> Result<(), DomainError>;
    /// Marca a falha e agenda a repetição, se houver ([`RETRY`]). Um resultado
    /// que chega tarde não reescreve uma linha já dada por abandonada.
    async fn failed(&self, mail: &QueuedMail, error: &SendError) -> Result<(), DomainError>;
}

#[async_trait]
pub trait MailRelay: Send + Sync {
    async fn send(&self, mail: &QueuedMail) -> Result<(), SendError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O convite de uma reunião faltava no catálogo, e o filtro recusava-o.
    #[test]
    fn every_purpose_can_be_asked_for() {
        for p in Purpose::ALL {
            assert_eq!(Purpose::parse(p.as_str()), Some(p));
        }
        assert_eq!(
            Purpose::parse("meeting_invitation"),
            Some(Purpose::MeetingInvitation)
        );
        assert_eq!(Purpose::parse("lixo"), None);
    }
}
