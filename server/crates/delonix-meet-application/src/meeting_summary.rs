//! A fila que resume as atas com o modelo local.

use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::minutes::{
    Summariser, SummaryAnnouncer, SummaryJob, SummaryQueue,
};

pub struct SummaryService<Q, M, N> {
    pub queue: Q,
    pub model: M,
    pub announcer: N,
}

impl<Q: SummaryQueue, M: Summariser, N: SummaryAnnouncer> SummaryService<Q, M, N> {
    /// Uma volta da fila. Devolve quantas reuniões levou.
    pub async fn run_due(&self) -> Result<usize, DomainError> {
        if !self.model.is_available() {
            return Ok(0);
        }
        let jobs = self.queue.claim().await?;
        for job in &jobs {
            self.summarise(job).await;
        }
        Ok(jobs.len())
    }

    /// Se falhar, a ata por regras fica: nunca se perde nada.
    async fn summarise(&self, job: &SummaryJob) {
        let meeting_id = job.meeting_id;
        let answer = self.model.summarise(&job.title, &job.transcript).await;
        let Some(summary) = answer else {
            // O modelo em baixo NÃO é culpa desta reunião: a tentativa volta. Sem
            // isto, uma avaria queimava as três e ela nunca mais tinha ata final.
            if let Err(e) = self.queue.give_back(job).await {
                tracing::warn!(%meeting_id, error = %e.message, "MoM: a tentativa não foi devolvida");
            }
            return tracing::warn!(%meeting_id, "MoM AI: Ollama indisponível — mantém ata por regras");
        };
        match self.record(job, &summary).await {
            Ok(Some(queued)) => {
                tracing::info!(%meeting_id, "MoM AI: ata resumida via Ollama");
                self.announcer.send(queued).await;
            }
            Ok(None) => {
                tracing::warn!(%meeting_id, "MoM AI: a reivindicação já não era a actual — escrita descartada")
            }
            // A base falhou: pode passar sozinha.
            Err(e) => {
                tracing::error!(%meeting_id, error = %e.message, "MoM AI: a ata não ficou gravada");
                if let Err(e) = self.queue.postpone(job).await {
                    tracing::error!(%meeting_id, error = %e.message, "MoM: o adiamento falhou");
                }
            }
        }
    }

    async fn record(
        &self,
        job: &SummaryJob,
        summary: &str,
    ) -> Result<Option<Vec<delonix_meet_domain::integration::webhooks::Attempt>>, DomainError> {
        let Some(owner) = self.queue.owner(job.meeting_id).await? else {
            return Ok(None);
        };
        let audience = self.announcer.audience(owner).await;
        self.queue.complete(job, summary, &audience).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::integration::webhooks::Attempt;
    use std::sync::Mutex;
    use uuid::Uuid;

    const ORG: Uuid = Uuid::from_u128(5);

    /// Uma reunião na fila; o que se fez, por ordem.
    struct Desk {
        answer: Option<&'static str>,
        /// O que dá gravar: `None` = a base falha; `Some(false)` = posse perdida.
        saved: Option<bool>,
        log: Mutex<Vec<String>>,
    }

    impl Desk {
        fn add(&self, what: impl Into<String>) {
            self.log.lock().unwrap().push(what.into());
        }
    }

    #[async_trait::async_trait]
    impl SummaryQueue for &Desk {
        async fn claim(&self) -> Result<Vec<SummaryJob>, DomainError> {
            Ok(vec![SummaryJob {
                meeting_id: Uuid::nil(),
                title: "Conselho".into(),
                transcript: "falou-se".into(),
                mark: Utc::now(),
            }])
        }
        async fn owner(&self, _: Uuid) -> Result<Option<Uuid>, DomainError> {
            Ok(Some(Uuid::nil()))
        }
        async fn complete(
            &self,
            _: &SummaryJob,
            summary: &str,
            audience: &[Uuid],
        ) -> Result<Option<Vec<Attempt>>, DomainError> {
            assert_eq!(audience, [ORG]);
            self.add(format!("save {summary}"));
            let mine = self.saved.ok_or_else(|| DomainError::internal("fora"))?;
            Ok(mine.then(Vec::new))
        }
        async fn give_back(&self, _: &SummaryJob) -> Result<(), DomainError> {
            self.add("give back");
            Ok(())
        }
        async fn postpone(&self, _: &SummaryJob) -> Result<(), DomainError> {
            self.add("postpone");
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl Summariser for &Desk {
        fn is_available(&self) -> bool {
            true
        }
        async fn summarise(&self, _: &str, _: &str) -> Option<String> {
            self.answer.map(Into::into)
        }
    }

    #[async_trait::async_trait]
    impl SummaryAnnouncer for &Desk {
        async fn audience(&self, _: Uuid) -> Vec<Uuid> {
            vec![ORG]
        }
        async fn send(&self, _: Vec<Attempt>) {
            self.add("send");
        }
    }

    async fn done(answer: Option<&'static str>, saved: Option<bool>) -> Vec<String> {
        let d = Desk {
            answer,
            saved,
            log: Mutex::default(),
        };
        let service = SummaryService {
            queue: &d,
            model: &d,
            announcer: &d,
        };
        assert_eq!(service.run_due().await.unwrap(), 1);
        d.log.into_inner().unwrap()
    }

    #[tokio::test]
    async fn only_a_saved_summary_is_announced() {
        assert_eq!(done(Some("ata"), Some(true)).await, ["save ata", "send"]);
        assert_eq!(done(Some("ata"), Some(false)).await, ["save ata"]);
        assert_eq!(done(Some("ata"), None).await, ["save ata", "postpone"]);
    }

    #[tokio::test]
    async fn a_model_that_is_down_costs_no_attempt() {
        assert_eq!(done(None, Some(true)).await, ["give back"]);
    }
}
