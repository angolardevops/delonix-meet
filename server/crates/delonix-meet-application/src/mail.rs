//! O envio do que está na caixa de saída.

use delonix_meet_core::DomainError;
use delonix_meet_domain::integration::mail::{MailQueue, MailRelay};

pub struct MailSender<Q, R> {
    pub queue: Q,
    pub relay: R,
}

impl<Q: MailQueue, R: MailRelay> MailSender<Q, R> {
    /// Envia o que está por enviar. Devolve quantas saíram.
    ///
    /// O envio vem **depois** da reivindicação, para não segurar linhas durante
    /// uma conversa SMTP que pode levar 20 s. A entrega é «pelo menos uma vez»:
    /// se o processo morrer entre o envio e a escrita do resultado, a mensagem
    /// pode sair duas vezes — preferível a não sair.
    pub async fn run_due(&self) -> Result<usize, DomainError> {
        let mut sent = 0;
        for mail in self.queue.claim().await? {
            let id = mail.id;
            let recorded = match self.relay.send(&mail).await {
                Ok(()) => {
                    sent += 1;
                    self.queue.sent(id).await
                }
                Err(error) => self.queue.failed(&mail, &error).await,
            };
            // Não pára o lote: o varredor apanha a que ficou por fechar.
            if let Err(e) = recorded {
                tracing::error!(%id, error = %e.message, "correio: o resultado não ficou registado");
            }
        }
        Ok(sent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::integration::mail::{QueuedMail, SendError};
    use std::sync::Mutex;
    use uuid::Uuid;

    /// Três mensagens: `mau@` não tem endereço válido, `caiu@` apanha o relay em
    /// baixo. O que se registou, por ordem.
    #[derive(Default)]
    struct Outbox(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl MailQueue for &Outbox {
        async fn claim(&self) -> Result<Vec<QueuedMail>, DomainError> {
            let mail = |to: &str| QueuedMail {
                id: Uuid::nil(),
                org_id: None,
                to: to.into(),
                subject: String::new(),
                body: String::new(),
                calendar_ics: None,
                calendar_method: None,
                attempt: 1,
            };
            Ok(["mau@", "caiu@", "ana@"].map(mail).into())
        }
        async fn sent(&self, _: Uuid) -> Result<(), DomainError> {
            self.0.lock().unwrap().push("sent".into());
            Ok(())
        }
        async fn failed(&self, m: &QueuedMail, e: &SendError) -> Result<(), DomainError> {
            let line = format!("{} {:?}", m.to, e.failure);
            self.0.lock().unwrap().push(line);
            Err(DomainError::internal("a base caiu"))
        }
    }

    struct Relay;

    #[async_trait::async_trait]
    impl MailRelay for Relay {
        async fn send(&self, mail: &QueuedMail) -> Result<(), SendError> {
            match mail.to.as_str() {
                "mau@" => Err(SendError::permanent("destinatário")),
                "caiu@" => Err(SendError::transient("ligação")),
                _ => Ok(()),
            }
        }
    }

    #[tokio::test]
    async fn one_bad_message_does_not_stop_the_others() {
        let outbox = Outbox::default();
        let sender = MailSender {
            queue: &outbox,
            relay: Relay,
        };
        assert_eq!(sender.run_due().await.unwrap(), 1);
        assert_eq!(
            *outbox.0.lock().unwrap(),
            ["mau@ Permanent", "caiu@ Transient", "sent"]
        );
    }
}
