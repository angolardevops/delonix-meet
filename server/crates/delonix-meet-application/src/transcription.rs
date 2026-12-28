//! A fila da transcrição, vista pelo ai-worker: reservar, entregar, desistir.
//!
//! O servidor é o dono do estado: o worker não escreve na base, e o que entrega
//! passa pelo DLP antes de lá chegar.

use delonix_meet_core::DomainError;
use delonix_meet_domain::content::transcription::{
    lease_duration, lease_lost, sanitize_reason, should_retry, Delivery, Job, Transcript,
    TranscriptionQueue, TranscriptionReady,
};
use delonix_meet_domain::scheduling::minutes::Redactor;
use uuid::Uuid;

pub struct TranscriptionJobs<Q, D, N> {
    pub queue: Q,
    pub dlp: D,
    pub notifier: N,
}

impl<Q: TranscriptionQueue, D: Redactor, N: TranscriptionReady> TranscriptionJobs<Q, D, N> {
    /// `lease_seconds` é o que o worker pede; o domínio prende-o a 1 min..2 h.
    pub async fn claim(
        &self,
        worker_id: &str,
        lease_seconds: i32,
    ) -> Result<Option<Job>, DomainError> {
        let job = self.queue.claim(lease_duration(lease_seconds)).await?;
        if let Some(j) = &job {
            tracing::info!(recording_id = %j.recording_id, worker = worker_id, attempt = j.attempt, "transcrição reservada");
        }
        Ok(job)
    }

    /// Só quem tem a reserva em vigor entrega.
    pub async fn complete(
        &self,
        recording_id: Uuid,
        lease_token: &str,
        delivery: Delivery,
    ) -> Result<(), DomainError> {
        let transcript = Transcript::from_delivery(delivery, &self.dlp);
        let saved = self
            .queue
            .complete(recording_id, lease_token, &transcript)
            .await?;
        if !saved {
            return Err(lease_lost());
        }
        tracing::info!(%recording_id, chars = transcript.text.len(), "transcrição entregue");
        self.notifier.announce(recording_id).await;
        Ok(())
    }

    /// Desiste do trabalho: volta à fila, ou sai dela de vez.
    pub async fn fail(
        &self,
        recording_id: Uuid,
        lease_token: &str,
        reason: &str,
        retryable: bool,
    ) -> Result<(), DomainError> {
        let attempts = self
            .queue
            .attempts(recording_id, lease_token)
            .await?
            .ok_or_else(lease_lost)?;
        let retry = should_retry(retryable, attempts);
        self.queue
            .release(recording_id, lease_token, &sanitize_reason(reason), retry)
            .await?;
        tracing::warn!(%recording_id, attempts, retry, "transcrição falhou");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::content::transcription::MAX_ATTEMPTS;
    use std::sync::Mutex;
    use std::time::Duration;

    const TOKEN: &str = "o-meu";

    /// Uma gravação reservada com `TOKEN`; o que se fez, por ordem.
    struct Desk {
        attempts: i32,
        log: Mutex<Vec<String>>,
    }

    impl Desk {
        fn new(attempts: i32) -> Self {
            Self {
                attempts,
                log: Mutex::default(),
            }
        }
        fn add(&self, what: String) {
            self.log.lock().unwrap().push(what);
        }
        fn jobs(&self) -> TranscriptionJobs<&Self, &Self, &Self> {
            TranscriptionJobs {
                queue: self,
                dlp: self,
                notifier: self,
            }
        }
    }

    #[async_trait::async_trait]
    impl TranscriptionQueue for &Desk {
        async fn claim(&self, lease: Duration) -> Result<Option<Job>, DomainError> {
            self.add(format!("claim {}s", lease.as_secs()));
            Ok(None)
        }
        async fn complete(
            &self,
            _: Uuid,
            token: &str,
            t: &Transcript,
        ) -> Result<bool, DomainError> {
            if token == TOKEN {
                self.add(format!("save {}", t.text));
            }
            Ok(token == TOKEN)
        }
        async fn attempts(&self, _: Uuid, token: &str) -> Result<Option<i32>, DomainError> {
            Ok((token == TOKEN).then_some(self.attempts))
        }
        async fn release(
            &self,
            _: Uuid,
            _: &str,
            reason: &str,
            retry: bool,
        ) -> Result<(), DomainError> {
            self.add(format!("release {reason} {retry}"));
            Ok(())
        }
    }

    impl Redactor for &Desk {
        fn redact(&self, text: &str) -> String {
            text.replace("4111", "[cartão]")
        }
    }

    #[async_trait::async_trait]
    impl TranscriptionReady for &Desk {
        async fn announce(&self, _: Uuid) {
            self.add("announce".into());
        }
    }

    fn delivery() -> Delivery {
        Delivery {
            transcript: "é o 4111".into(),
            ..Delivery::default()
        }
    }

    #[tokio::test]
    async fn only_the_holder_delivers_and_what_is_saved_is_censored() {
        let d = Desk::new(1);
        let id = Uuid::nil();
        let e = d.jobs().complete(id, "de-outro", delivery()).await;
        assert_eq!(e.unwrap_err().code, "transcription.lease_lost");
        assert!(d.log.lock().unwrap().is_empty(), "nem grava nem avisa");
        d.jobs().complete(id, TOKEN, delivery()).await.unwrap();
        assert_eq!(*d.log.lock().unwrap(), ["save é o [cartão]", "announce"]);
    }

    #[tokio::test]
    async fn giving_up_goes_back_to_the_queue_until_attempts_run_out() {
        let d = Desk::new(1);
        let id = Uuid::nil();
        let e = d.jobs().fail(id, "de-outro", "x", true).await;
        assert_eq!(e.unwrap_err().code, "transcription.lease_lost");
        d.jobs()
            .fail(id, TOKEN, " sem\n memória ", true)
            .await
            .unwrap();
        d.jobs().fail(id, TOKEN, "estragada", false).await.unwrap();
        assert_eq!(
            *d.log.lock().unwrap(),
            ["release sem memória true", "release estragada false"]
        );
        let worn = Desk::new(MAX_ATTEMPTS);
        worn.jobs()
            .fail(id, TOKEN, "outra vez", true)
            .await
            .unwrap();
        assert_eq!(*worn.log.lock().unwrap(), ["release outra vez false"]);
    }

    #[tokio::test]
    async fn the_lease_a_worker_asks_for_is_bounded() {
        let d = Desk::new(0);
        assert!(d.jobs().claim("w", 5).await.unwrap().is_none());
        assert_eq!(*d.log.lock().unwrap(), ["claim 60s"]);
    }
}
