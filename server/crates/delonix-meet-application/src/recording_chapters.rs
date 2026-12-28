//! Casos de uso da correcção e da geração dos capítulos de uma gravação.

use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::{
    content::{
        recording_captions::{ensure_manager, no_timed_transcript},
        recording_chapters::{
            self as rules, ChapterEditing, ChapterQueue, ChapterWriter, Generation,
            GenerationRepository, Outcome,
        },
        recording_notes::{ensure_seen, Chapter, RecordingAccess, Seen},
        recording_reader::{ReaderRepository, Segment},
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::recording_chapters::{
    ChapterEntry, ChapterGeneration, PatchChapterReq, RecordingChapters,
};
use uuid::Uuid;

pub struct RecordingChaptersService<G, C, E, R, W> {
    pub access: G,
    pub chapters: C,
    pub generations: E,
    pub transcripts: R,
    pub writer: W,
}

fn entry(c: Chapter) -> ChapterEntry {
    ChapterEntry {
        id: c.id,
        recording_id: c.recording_id,
        t_ms: c.t_ms,
        title: c.title,
        source: c.source,
        created_at: c.created_at,
    }
}

fn unavailable(message: &'static str) -> DomainError {
    DomainError::new(ErrorKind::Unavailable, "unavailable", message)
}

impl<G, C, E, R, W> RecordingChaptersService<G, C, E, R, W>
where
    G: RecordingAccess,
    C: ChapterEditing,
    E: GenerationRepository,
    R: ReaderRepository,
    W: ChapterWriter,
{
    async fn managed(&self, recording_id: Uuid, user_id: Uuid) -> Result<Seen, DomainError> {
        let seen = ensure_seen(self.access.seen(recording_id, user_id).await?)?;
        ensure_manager(seen.can_manage)?;
        Ok(seen)
    }

    /// Gera os capítulos automáticos e substitui os anteriores automáticos (os
    /// manuais ficam). `by` é quem pediu; ausente, é a varredura. **Não
    /// autoriza nada.**
    pub async fn run(&self, recording_id: Uuid, by: Option<Uuid>) -> Result<Outcome, DomainError> {
        let found = self.transcripts.transcript(recording_id).await?;
        let segments = found.ok_or_else(not_found)?.segments;
        if segments.is_empty() {
            return Ok(Outcome::NoTranscript);
        }
        if !self.writer.is_available() {
            return Ok(Outcome::LlmUnavailable);
        }
        if !self.generations.start(recording_id, by).await? {
            return Ok(Outcome::AlreadyRunning);
        }
        let outcome = self.write(recording_id, &segments).await;
        let closing = match &outcome {
            Ok(outcome) => outcome.closing(),
            Err(_) => Err(rules::CRASHED),
        };
        if let Err(e) = self.generations.finish(recording_id, closing).await {
            tracing::error!(recording = %recording_id, error = %e.message, "capítulos: estado não gravado");
        }
        outcome
    }

    /// O trabalho em si: chamada, leitura da resposta e só depois a escrita.
    async fn write(
        &self,
        recording_id: Uuid,
        segments: &[Segment],
    ) -> Result<Outcome, DomainError> {
        let measured = self.generations.duration_ms(recording_id).await?;
        let last = segments.iter().map(|s| s.end_ms).max();
        let end = measured.or(last).unwrap_or(0);
        let Some(answer) = self.writer.answer(rules::prompt(segments)).await else {
            return Ok(Outcome::LlmUnavailable);
        };
        let chapters = rules::parse_llm_chapters(&answer, end);
        // Sem um único capítulo utilizável não se toca em nada: os automáticos
        // que havia ficam e a gravação NÃO fica marcada como gerada.
        if chapters.is_empty() {
            return Ok(Outcome::BadResponse);
        }
        let saved = self.generations.replace_automatic(recording_id, &chapters);
        Ok(Outcome::Generated(saved.await?))
    }
}

impl<G, C, E, R, W> RecordingChaptersService<G, C, E, R, W>
where
    G: RecordingAccess,
    C: ChapterEditing,
    E: GenerationRepository,
    R: ReaderRepository,
    W: ChapterWriter,
{
    /// Uma volta da fila: gera os capítulos das gravações que ainda não os têm.
    pub async fn sweep(&self, queue: &impl ChapterQueue) -> Result<(), DomainError> {
        if !self.writer.is_available() {
            return Ok(());
        }
        let mut down = false;
        for id in queue.claim().await? {
            // Com o modelo em baixo não se tenta mais nada nesta volta, mas
            // TODAS as levadas recuperam a tentativa: sem isso, uma avaria do
            // modelo queimava as três e elas nunca mais tinham capítulos.
            if down {
                give_back(queue, id).await;
                continue;
            }
            match self.run(id, None).await {
                Ok(Outcome::Generated(n)) => {
                    tracing::info!(recording = %id, chapters = n, "capítulos automáticos gerados")
                }
                Ok(Outcome::LlmUnavailable) => {
                    down = true;
                    give_back(queue, id).await;
                    tracing::warn!(recording = %id, "capítulos: LLM sem resposta — fica para a próxima volta")
                }
                // A fila já a exclui para sempre. A tentativa fica gasta.
                Ok(Outcome::BadResponse) => {
                    tracing::warn!(recording = %id, "capítulos: resposta do modelo sem capítulos utilizáveis")
                }
                // Nada foi tentado.
                Ok(Outcome::NoTranscript | Outcome::AlreadyRunning) => give_back(queue, id).await,
                Err(e) => {
                    tracing::warn!(recording = %id, error = %e.message, "capítulos: falhou");
                    // Não se cala: sem o adiamento, isto volta a cada 5 minutos.
                    if let Err(e) = queue.postpone(id).await {
                        tracing::error!(recording = %id, error = %e.message, "capítulos: o adiamento falhou");
                    }
                }
            }
        }
        Ok(())
    }
}

async fn give_back(queue: &impl ChapterQueue, id: Uuid) {
    if let Err(e) = queue.give_back(id).await {
        tracing::warn!(recording = %id, error = %e.message, "capítulos: a tentativa não foi devolvida");
    }
}

/// O que se responde a quem pediu uma geração que não deu capítulos.
pub fn refusal(outcome: Outcome) -> Result<(), DomainError> {
    match outcome {
        Outcome::Generated(_) => Ok(()),
        Outcome::AlreadyRunning => Err(DomainError::conflict(
            "conflict",
            "já há uma geração de capítulos a decorrer para esta gravação",
        )),
        Outcome::BadResponse => Err(unavailable(
            "o modelo devolveu uma resposta sem capítulos utilizáveis",
        )),
        Outcome::NoTranscript => Err(no_timed_transcript()),
        Outcome::LlmUnavailable => Err(unavailable(
            "geração de capítulos indisponível (LLM local não configurado ou sem resposta)",
        )),
    }
}

impl<G, C, E, R, W> RecordingChapters for RecordingChaptersService<G, C, E, R, W>
where
    G: RecordingAccess,
    C: ChapterEditing,
    E: GenerationRepository,
    R: ReaderRepository,
    W: ChapterWriter,
{
    async fn correct(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        chapter_id: Uuid,
        change: PatchChapterReq,
    ) -> Result<ChapterEntry, DomainError> {
        let seen = self.managed(recording_id, user_id).await?;
        if !self.chapters.exists(recording_id, chapter_id).await? {
            return Err(not_found());
        }
        if let Some(t_ms) = change.t_ms {
            rules::check_t_ms(t_ms, seen.duration_ms)?;
        }
        let title = change.title.as_deref();
        let title = title.map(rules::clean_title).transpose()?;
        let corrected =
            self.chapters
                .correct(recording_id, chapter_id, change.t_ms, title.as_deref());
        Ok(entry(corrected.await?.ok_or_else(not_found)?))
    }

    async fn generate(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
    ) -> Result<Vec<ChapterEntry>, DomainError> {
        self.managed(recording_id, user_id).await?;
        refusal(self.run(recording_id, Some(user_id)).await?)?;
        let chapters = self.chapters.all(recording_id).await?;
        Ok(chapters.into_iter().map(entry).collect())
    }

    async fn generation(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
    ) -> Result<ChapterGeneration, DomainError> {
        self.managed(recording_id, user_id).await?;
        let last = self.generations.state(recording_id).await?;
        let last = last.unwrap_or_else(|| Generation::never_asked(recording_id));
        Ok(ChapterGeneration {
            recording_id: last.recording_id,
            status: last.status,
            error_code: last.error_code,
            error: last.error,
            chapter_count: last.chapter_count,
            started_at: last.started_at,
            finished_at: last.finished_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::content::recording_reader::{
        Participant, ParticipantPosition, Transcript,
    };
    use std::sync::Mutex;

    const OWNER: Uuid = Uuid::from_u128(1);
    const GUEST: Uuid = Uuid::from_u128(2);
    const STRANGER: Uuid = Uuid::from_u128(3);
    const TAPE: Uuid = Uuid::from_u128(9);

    struct Door;

    #[async_trait::async_trait]
    impl RecordingAccess for Door {
        async fn seen(&self, _: Uuid, viewer: Uuid) -> Result<Option<Seen>, DomainError> {
            Ok((viewer != STRANGER).then_some(Seen {
                duration_ms: Some(60_000),
                can_manage: viewer == OWNER,
            }))
        }
    }

    /// Um capítulo aos 0 s; o instante 5000 está ocupado.
    struct OneChapter;

    #[async_trait::async_trait]
    impl ChapterEditing for OneChapter {
        async fn all(&self, _: Uuid) -> Result<Vec<Chapter>, DomainError> {
            Ok(vec![])
        }
        async fn correct(
            &self,
            recording_id: Uuid,
            id: Uuid,
            t_ms: Option<i64>,
            title: Option<&str>,
        ) -> Result<Option<Chapter>, DomainError> {
            if t_ms == Some(5000) {
                return Err(rules::taken_instant());
            }
            Ok(Some(Chapter {
                id,
                recording_id,
                t_ms: t_ms.unwrap_or(0),
                title: title.unwrap_or("antes").into(),
                source: "manual".into(),
                created_by: None,
                created_at: Utc::now(),
            }))
        }
        async fn exists(&self, _: Uuid, id: Uuid) -> Result<bool, DomainError> {
            Ok(id == TAPE)
        }
    }

    /// O que se escreveu, por ordem. `busy` = já há uma geração.
    #[derive(Default)]
    struct Log {
        written: Mutex<Vec<String>>,
        busy: bool,
    }

    impl Log {
        fn add(&self, what: impl Into<String>) {
            self.written.lock().unwrap().push(what.into());
        }
    }

    #[async_trait::async_trait]
    impl GenerationRepository for Log {
        async fn state(&self, _: Uuid) -> Result<Option<Generation>, DomainError> {
            Ok(None)
        }
        async fn start(&self, _: Uuid, _: Option<Uuid>) -> Result<bool, DomainError> {
            Ok(!self.busy)
        }
        async fn finish(
            &self,
            _: Uuid,
            result: Result<usize, (&str, &str)>,
        ) -> Result<(), DomainError> {
            self.add(match result {
                Ok(n) => format!("ok {n}"),
                Err((code, _)) => code.to_string(),
            });
            Ok(())
        }
        async fn duration_ms(&self, _: Uuid) -> Result<Option<i64>, DomainError> {
            Ok(Some(60_000))
        }
        async fn replace_automatic(
            &self,
            _: Uuid,
            chapters: &[(i64, String)],
        ) -> Result<usize, DomainError> {
            self.add("replaced");
            Ok(chapters.len())
        }
    }

    /// A transcrição, com ou sem falas.
    struct Said(bool);

    #[async_trait::async_trait]
    impl ReaderRepository for Said {
        async fn set_published(&self, _: Uuid, _: bool) -> Result<(), DomainError> {
            Ok(())
        }
        async fn count_view(&self, _: Uuid, _: Uuid) -> Result<(), DomainError> {
            Ok(())
        }
        async fn participants(
            &self,
            _: Uuid,
            _: Option<ParticipantPosition>,
            _: i64,
        ) -> Result<Vec<Participant>, DomainError> {
            Ok(vec![])
        }
        async fn transcript(&self, _: Uuid) -> Result<Option<Transcript>, DomainError> {
            let line = self.0.then(|| Segment {
                start_ms: 0,
                end_ms: 4000,
                text: "olá".into(),
                confidence: None,
            });
            Ok(Some(Transcript {
                status: "ready",
                progress_pct: None,
                language: None,
                confidence: None,
                transcribed_at: None,
                error: None,
                text: String::new(),
                segments: line.into_iter().collect(),
            }))
        }
    }

    /// O que o modelo responde. `None` = não está configurado.
    struct Model(Option<&'static str>);

    #[async_trait::async_trait]
    impl ChapterWriter for Model {
        fn is_available(&self) -> bool {
            self.0.is_some()
        }
        async fn answer(&self, prompt: String) -> Option<String> {
            assert!(prompt.contains("[00:00:00] olá"));
            self.0.filter(|a| !a.is_empty()).map(Into::into)
        }
    }

    type Service = RecordingChaptersService<Door, OneChapter, Log, Said, Model>;

    const GOOD: &str = r#"[{"start": 0, "title": "Abertura"}]"#;

    fn service(said: bool, model: Option<&'static str>, busy: bool) -> Service {
        RecordingChaptersService {
            access: Door,
            chapters: OneChapter,
            generations: Log {
                busy,
                ..Log::default()
            },
            transcripts: Said(said),
            writer: Model(model),
        }
    }

    fn code<T>(r: Result<T, DomainError>) -> String {
        r.err().unwrap().code.to_string()
    }

    fn change(t_ms: Option<i64>, title: Option<&str>) -> PatchChapterReq {
        PatchChapterReq {
            t_ms,
            title: title.map(Into::into),
        }
    }

    #[tokio::test]
    async fn only_who_manages_it_corrects_or_generates() {
        let s = service(true, Some(GOOD), false);
        for (who, refused) in [(GUEST, "permission_denied"), (STRANGER, "not_found")] {
            let corrected = s.correct(who, TAPE, TAPE, change(None, Some("x"))).await;
            assert_eq!(code(corrected), refused);
            assert_eq!(code(s.generate(who, TAPE).await), refused);
            assert_eq!(code(s.generation(who, TAPE).await), refused);
        }
        assert!(s.generations.written.lock().unwrap().is_empty());
        assert_eq!(s.generation(OWNER, TAPE).await.unwrap().status, "idle");
    }

    #[tokio::test]
    async fn a_correction_is_checked_before_it_is_written() {
        let s = service(true, None, false);
        let ok = s
            .correct(OWNER, TAPE, TAPE, change(Some(1000), Some(" b ")))
            .await;
        assert_eq!(ok.unwrap().title, "b");
        for (id, change, refused) in [
            (OWNER, change(None, None), "not_found"),
            (TAPE, change(Some(-1), None), "invalid_argument"),
            (TAPE, change(Some(60_001), None), "invalid_argument"),
            (TAPE, change(None, Some("  ")), "invalid_argument"),
            (TAPE, change(Some(5000), None), "conflict"),
        ] {
            assert_eq!(code(s.correct(OWNER, TAPE, id, change).await), refused);
        }
    }

    #[tokio::test]
    async fn a_generation_replaces_nothing_without_a_usable_answer() {
        for (said, model, busy, refused, written) in [
            (true, Some(GOOD), false, None, vec!["replaced", "ok 1"]),
            (
                true,
                Some("não sei"),
                false,
                Some("unavailable"),
                vec!["ai.bad_response"],
            ),
            (
                true,
                Some(""),
                false,
                Some("unavailable"),
                vec!["ai.unavailable"],
            ),
            (true, None, false, Some("unavailable"), vec![]),
            (false, Some(GOOD), false, Some("conflict"), vec![]),
            (true, Some(GOOD), true, Some("conflict"), vec![]),
        ] {
            let s = service(said, model, busy);
            let made = s.generate(OWNER, TAPE).await;
            assert_eq!(made.err().map(|e| e.code.to_string()).as_deref(), refused);
            assert_eq!(*s.generations.written.lock().unwrap(), written);
        }
    }

    /// Duas gravações na fila; o que se fez a cada uma.
    #[derive(Default)]
    struct Line(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl ChapterQueue for Line {
        async fn claim(&self) -> Result<Vec<Uuid>, DomainError> {
            Ok(vec![Uuid::from_u128(1), Uuid::from_u128(2)])
        }
        async fn give_back(&self, id: Uuid) -> Result<(), DomainError> {
            self.0
                .lock()
                .unwrap()
                .push(format!("back {}", id.as_u128()));
            Ok(())
        }
        async fn postpone(&self, id: Uuid) -> Result<(), DomainError> {
            self.0
                .lock()
                .unwrap()
                .push(format!("later {}", id.as_u128()));
            Ok(())
        }
    }

    /// Configurado, mas não responde. Conta as perguntas.
    #[derive(Default)]
    struct Down(Mutex<usize>);

    #[async_trait::async_trait]
    impl ChapterWriter for &Down {
        fn is_available(&self) -> bool {
            true
        }
        async fn answer(&self, _: String) -> Option<String> {
            *self.0.lock().unwrap() += 1;
            None
        }
    }

    #[tokio::test]
    async fn a_model_that_is_down_costs_no_recording_an_attempt() {
        let (line, model) = (Line::default(), Down::default());
        let service = RecordingChaptersService {
            access: Door,
            chapters: OneChapter,
            generations: Log::default(),
            transcripts: Said(true),
            writer: &model,
        };
        service.sweep(&line).await.unwrap();
        assert_eq!(*line.0.lock().unwrap(), ["back 1", "back 2"]);
        assert_eq!(*model.0.lock().unwrap(), 1, "não insiste nesta volta");
    }
}
