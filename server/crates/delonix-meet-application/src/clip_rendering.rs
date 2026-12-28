//! A fila que compõe os recortes: o que fazer com cada resultado.

use delonix_meet_core::DomainError;
use delonix_meet_domain::content::recording_clips::{
    ClipFiles, ClipRenderer, Finish, RenderJob, RenderQueue,
};

pub struct ClipRendering<Q, R, F> {
    pub queue: Q,
    pub renderer: R,
    pub files: F,
}

impl<Q: RenderQueue, R: ClipRenderer, F: ClipFiles> ClipRendering<Q, R, F> {
    /// Uma volta da fila. Um render por vez: o tecto de processos pesados é o
    /// das vagas do gravador, não o do tamanho do lote.
    pub async fn render_due(&self) -> Result<usize, DomainError> {
        let jobs = self.queue.claim().await?;
        for job in &jobs {
            self.render(job).await;
        }
        Ok(jobs.len())
    }

    async fn render(&self, job: &RenderJob) {
        let clip = job.id;
        let size = match self.renderer.render(job).await {
            Ok(size) => size,
            Err(code) => {
                if let Err(e) = self.queue.fail(job, code).await {
                    tracing::warn!(%clip, error = %e.message, "recorte: a falha não ficou registada");
                }
                return self.renderer.drop_partial(clip).await;
            }
        };
        match self.queue.finish(job, size).await {
            Ok(Finish::Done) => tracing::info!(%clip, size, "recorte composto"),
            Ok(Finish::TakenOver) => {
                tracing::warn!(%clip, "a reivindicação já não é desta volta — o ficheiro fica para quem a tem")
            }
            Ok(Finish::Gone) => {
                tracing::warn!(%clip, "o recorte deixou de existir enquanto compunha — o ficheiro é descartado");
                self.files.discard(clip).await;
            }
            // Não se sabe de quem é: não se apaga nada. O prazo da posse acaba e
            // o recorte volta a ser composto.
            Err(e) => tracing::error!(%clip, error = %e.message, "recorte: o fecho falhou"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::content::clip::{Focus, Kind};
    use std::sync::Mutex;
    use uuid::Uuid;

    /// Um recorte na fila. O que se fez, por ordem.
    struct Desk {
        rendered: Result<i64, &'static str>,
        finish: Option<Finish>,
        log: Mutex<Vec<String>>,
    }

    impl Desk {
        fn add(&self, what: impl Into<String>) {
            self.log.lock().unwrap().push(what.into());
        }
    }

    #[async_trait::async_trait]
    impl RenderQueue for &Desk {
        async fn claim(&self) -> Result<Vec<RenderJob>, DomainError> {
            Ok(vec![RenderJob {
                id: Uuid::nil(),
                recording_id: Uuid::nil(),
                created_by: Uuid::nil(),
                kind: Kind::Clip,
                focus: Focus::default(),
                start_ms: 0,
                end_ms: 5000,
                captions_lang: None,
                mark: Utc::now(),
            }])
        }
        async fn finish(&self, _: &RenderJob, size: i64) -> Result<Finish, DomainError> {
            self.add(format!("finish {size}"));
            self.finish
                .ok_or_else(|| DomainError::internal("base em baixo"))
        }
        async fn fail(&self, _: &RenderJob, code: &'static str) -> Result<(), DomainError> {
            self.add(format!("fail {code}"));
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl ClipRenderer for &Desk {
        async fn render(&self, _: &RenderJob) -> Result<i64, &'static str> {
            self.rendered
        }
        async fn drop_partial(&self, _: Uuid) {
            self.add("drop partial");
        }
    }

    #[async_trait::async_trait]
    impl ClipFiles for &Desk {
        async fn video(&self, _: Uuid) -> Option<Vec<u8>> {
            None
        }
        async fn subtitles(&self, _: Uuid) -> Option<String> {
            None
        }
        async fn discard(&self, _: Uuid) {
            self.add("discard");
        }
    }

    async fn done(rendered: Result<i64, &'static str>, finish: Option<Finish>) -> Vec<String> {
        let d = Desk {
            rendered,
            finish,
            log: Mutex::default(),
        };
        let rendering = ClipRendering {
            queue: &d,
            renderer: &d,
            files: &d,
        };
        assert_eq!(rendering.render_due().await.unwrap(), 1);
        d.log.into_inner().unwrap()
    }

    #[tokio::test]
    async fn a_file_is_only_discarded_when_its_clip_is_gone() {
        assert_eq!(done(Ok(7), Some(Finish::Done)).await, ["finish 7"]);
        assert_eq!(done(Ok(7), Some(Finish::TakenOver)).await, ["finish 7"]);
        assert_eq!(done(Ok(7), None).await, ["finish 7"]);
        let gone = done(Ok(7), Some(Finish::Gone)).await;
        assert_eq!(gone, ["finish 7", "discard"]);
    }

    #[tokio::test]
    async fn a_failure_goes_back_to_the_queue_without_its_partial_file() {
        let log = done(Err("clip.timeout"), None).await;
        assert_eq!(log, ["fail clip.timeout", "drop partial"]);
    }
}
