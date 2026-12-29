//! Casos de uso da entrega de SMS: o relatório de um agente e o envio às
//! operadoras. Não são pedidos de uma pessoa; por isso não há contrato em
//! `facade` nem `Caller`: quem chama é um agente autenticado ou uma fila.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::{
        sms_codec,
        sms_delivery::{
            concat_reference, Agent, OperatorChannel, Outcome, Outgoing, SeenDevice,
            SmsAgentRepository, SmsOperatorQueue, MAX_DEVICES_PER_REPORT, STALE_MINUTES,
        },
        sms_sending::Operator,
    },
};
use uuid::Uuid;

/// Substitui o inventário do gateway. Um dispositivo inválido recusa tudo.
pub async fn report_devices<R: SmsAgentRepository>(
    agents: &R,
    agent: Agent,
    seen: Vec<SeenDevice>,
) -> Result<(), DomainError> {
    if seen.len() > MAX_DEVICES_PER_REPORT {
        return Err(DomainError::invalid(
            "invalid_argument",
            format!("no máximo {MAX_DEVICES_PER_REPORT} dispositivos por relatório"),
        ));
    }
    let seen: Result<Vec<_>, _> = seen.into_iter().map(SeenDevice::checked).collect();
    agents.report(agent, &seen?).await
}

/// O agente diz como acabou uma mensagem que tinha levado.
pub async fn report_result<R: SmsAgentRepository>(
    agents: &R,
    agent: Agent,
    message: Uuid,
    outcome: &Outcome,
) -> Result<(), DomainError> {
    if agents.finish_claimed(agent, message, outcome).await? {
        return Ok(());
    }
    Err(not_found())
}

async fn attempt<C: OperatorChannel>(channel: &C, m: &Outgoing) -> Result<String, String> {
    let operator = m.operator.as_deref().and_then(Operator::parse);
    let operator = operator.ok_or("mensagem de operador sem operador")?;
    // A configuração saiu entre o pedido e o envio (reinício sem a variável).
    if !channel.linked(operator) {
        return Err(format!(
            "a ligação à {} deixou de estar configurada",
            operator.label()
        ));
    }
    let text = sms_codec::encode(&m.body).map_err(|e| e.to_string())?;
    let reference = concat_reference(m.id);
    channel.send(operator, &m.to, &text, reference).await
}

/// Leva um lote às operadoras. Não conseguir gravar o resultado de uma não
/// deixa as outras por enviar: já saíram da fila, e ninguém as voltava a levar.
pub async fn send_to_operators<Q: SmsOperatorQueue, C: OperatorChannel>(
    queue: &Q,
    channel: &C,
) -> Result<usize, DomainError> {
    let claimed = queue.claim().await?;
    let mut failure = None;
    for message in &claimed {
        let outcome = Outcome::of(attempt(channel, message).await);
        if let Err(e) = queue.finish(message.id, &outcome).await {
            tracing::error!(message = %message.id, sent = outcome.sent, error = %e, "SMS: resultado por gravar");
            failure = failure.or(Some(e));
        }
    }
    match failure {
        Some(e) => Err(e),
        None => Ok(claimed.len()),
    }
}

pub async fn fail_stale<Q: SmsOperatorQueue>(queue: &Q) -> Result<(), DomainError> {
    queue.fail_stale(STALE_MINUTES).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::telephony::sms_codec::Encoded;
    use std::sync::Mutex;

    const AGENT: Agent = Agent {
        gateway_id: Uuid::from_u128(1),
        org_id: Uuid::from_u128(2),
    };

    #[derive(Default)]
    struct Desk {
        waiting: Mutex<Vec<Outgoing>>,
        finished: Mutex<Vec<(Uuid, Outcome)>>,
        reports: Mutex<usize>,
        broken: Option<Uuid>,
    }

    #[async_trait::async_trait]
    impl SmsOperatorQueue for Desk {
        async fn claim(&self) -> Result<Vec<Outgoing>, DomainError> {
            Ok(std::mem::take(&mut self.waiting.lock().unwrap()))
        }
        async fn finish(&self, message: Uuid, outcome: &Outcome) -> Result<(), DomainError> {
            if self.broken == Some(message) {
                return Err(DomainError::internal("base em baixo"));
            }
            self.finished
                .lock()
                .unwrap()
                .push((message, outcome.clone()));
            Ok(())
        }
        async fn fail_stale(&self, _: i32) -> Result<(), DomainError> {
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl SmsAgentRepository for Desk {
        async fn agent(&self, _: &str) -> Result<Option<Agent>, DomainError> {
            Ok(Some(AGENT))
        }
        async fn report(&self, _: Agent, _: &[SeenDevice]) -> Result<(), DomainError> {
            *self.reports.lock().unwrap() += 1;
            Ok(())
        }
        async fn finish_claimed(
            &self,
            agent: Agent,
            _: Uuid,
            _: &Outcome,
        ) -> Result<bool, DomainError> {
            Ok(agent == AGENT)
        }
    }

    /// Só há ligação à Unitel.
    struct Unitel;

    #[async_trait::async_trait]
    impl OperatorChannel for Unitel {
        fn linked(&self, operator: Operator) -> bool {
            operator == Operator::Unitel
        }
        async fn send(&self, _: Operator, to: &str, _: &Encoded, _: u8) -> Result<String, String> {
            Ok(format!("ref-{to}"))
        }
    }

    fn outgoing(id: u128, operator: Option<&str>) -> Outgoing {
        Outgoing {
            id: Uuid::from_u128(id),
            to: "+244923000111".into(),
            body: "ola".into(),
            operator: operator.map(Into::into),
        }
    }

    #[tokio::test]
    async fn every_claimed_message_ends_sent_or_failed_with_a_reason() {
        let desk = Desk::default();
        *desk.waiting.lock().unwrap() = vec![
            outgoing(1, Some("unitel")),
            outgoing(2, Some("africell")),
            outgoing(3, None),
        ];
        assert_eq!(send_to_operators(&desk, &Unitel).await.unwrap(), 3);
        let finished = desk.finished.lock().unwrap();
        assert_eq!(
            finished[0].1.provider_ref.as_deref(),
            Some("ref-+244923000111")
        );
        assert!(finished[1].1.error.as_ref().unwrap().contains("Africell"));
        assert!(!finished[2].1.sent);
    }

    #[tokio::test]
    async fn a_result_that_cannot_be_saved_does_not_strand_the_rest() {
        let desk = Desk {
            broken: Some(Uuid::from_u128(1)),
            ..Desk::default()
        };
        *desk.waiting.lock().unwrap() =
            vec![outgoing(1, Some("unitel")), outgoing(2, Some("unitel"))];
        assert!(send_to_operators(&desk, &Unitel).await.is_err());
        let finished = desk.finished.lock().unwrap();
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].0, Uuid::from_u128(2));
    }

    #[tokio::test]
    async fn one_bad_device_refuses_the_whole_report() {
        let desk = Desk::default();
        let device = |kind: &str| SeenDevice {
            device_key: "k".into(),
            kind: kind.into(),
            transport: "none".into(),
            ..SeenDevice::default()
        };
        let mixed = vec![device("modem"), device("torradeira")];
        assert!(report_devices(&desk, AGENT, mixed).await.is_err());
        let crowd = vec![device("modem"); 65];
        assert!(report_devices(&desk, AGENT, crowd).await.is_err());
        assert_eq!(*desk.reports.lock().unwrap(), 0);
        let fine = report_devices(&desk, AGENT, vec![device("modem")]).await;
        assert!(fine.is_ok());
    }

    #[tokio::test]
    async fn only_the_agent_that_took_it_reports_the_result() {
        let desk = Desk::default();
        let ok = Outcome::of(Ok("42".into()));
        let id = Uuid::from_u128(9);
        assert!(report_result(&desk, AGENT, id, &ok).await.is_ok());
        let other = Agent {
            gateway_id: Uuid::from_u128(66),
            ..AGENT
        };
        assert!(report_result(&desk, other, id, &ok).await.is_err());
    }
}
