//! Casos de uso das legendas de uma gravação.

use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::{
    content::{
        recording_captions::{
            self as rules, Caption, CaptionRepository, Cue, Generated, SpeechSource, Translator,
        },
        recording_notes::{ensure_seen, RecordingAccess, Seen},
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::recording_captions::{
    CaptionFull, CaptionMeta, GenerateCaptionReq, PatchCaptionReq, PutCaptionReq, RecordingCaptions,
};
use uuid::Uuid;

/// Um segmento maior do que isto não cabe no pedido de tradução.
const MAX_TRANSLATED_CHARS: usize = 500;

pub struct RecordingCaptionsService<G, C, S, T> {
    pub access: G,
    pub captions: C,
    pub speech: S,
    pub translator: T,
}

/// Uma tradução por fazer, em segundo plano. Ver [`translate`].
#[derive(Debug)]
pub struct TranslationWork {
    pub recording_id: Uuid,
    pub lang: String,
    pub cues: Vec<Cue>,
}

pub struct Generation {
    pub caption: CaptionMeta,
    /// Ausente = a legenda já está feita.
    pub work: Option<TranslationWork>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Translation {
    Done,
    FailedAt { segment: usize },
}

fn meta(c: Caption) -> CaptionMeta {
    CaptionMeta {
        recording_id: c.recording_id,
        lang: c.lang,
        source: c.source,
        status: c.status,
        progress_pct: c.progress_pct,
        error: c.error,
        created_at: c.created_at,
        updated_at: c.updated_at,
        published_at: c.published_at,
    }
}

/// Traduz as cues uma a uma e guarda o VTT como rascunho.
///
/// Uma cue que o LLM não traduz faz FALHAR a legenda inteira: uma legenda com
/// buracos na língua de chegada, ou com frases deixadas na original, é pior do
/// que dizer que falhou.
pub async fn translate(
    captions: &impl CaptionRepository,
    translator: &impl Translator,
    work: TranslationWork,
) -> Result<Translation, DomainError> {
    let TranslationWork {
        recording_id,
        lang,
        cues,
    } = work;
    let total = cues.len().max(1);
    let mut translated = Vec::with_capacity(cues.len());
    let mut last_pct = 0;
    for (i, cue) in cues.into_iter().enumerate() {
        let text: String = cue.text.chars().take(MAX_TRANSLATED_CHARS).collect();
        let Some(text) = translator.translate(&text, rules::primary(&lang)).await else {
            let segment = i + 1;
            let error = format!("o LLM local não traduziu o segmento {segment} de {total}");
            captions.fail(recording_id, &lang, &error).await?;
            return Ok(Translation::FailedAt { segment });
        };
        translated.push(Cue { text, ..cue });
        let pct = ((i + 1) * 100 / total) as i16;
        if pct >= last_pct + 5 && pct < 100 {
            last_pct = pct;
            // O progresso é informativo: não o gravar não estraga a tradução.
            let _ = captions.progress(recording_id, &lang, pct).await;
        }
    }
    let vtt = rules::cues_to_vtt(&translated);
    captions.finish(recording_id, &lang, &vtt).await?;
    Ok(Translation::Done)
}

impl<G: RecordingAccess, C: CaptionRepository, S, T> RecordingCaptionsService<G, C, S, T> {
    async fn seen(&self, recording_id: Uuid, user_id: Uuid) -> Result<Seen, DomainError> {
        ensure_seen(self.access.seen(recording_id, user_id).await?)
    }

    async fn ensure_manager(&self, recording_id: Uuid, user_id: Uuid) -> Result<(), DomainError> {
        rules::ensure_manager(self.seen(recording_id, user_id).await?.can_manage)
    }

    async fn readable(
        &self,
        recording_id: Uuid,
        user_id: Uuid,
        lang: &str,
    ) -> Result<Caption, DomainError> {
        let seen = self.seen(recording_id, user_id).await?;
        let found = self.captions.find(recording_id, lang).await?;
        found
            .filter(|c| c.readable_by(seen.can_manage))
            .ok_or_else(not_found)
    }

    async fn text(&self, recording_id: Uuid, lang: &str) -> Result<String, DomainError> {
        let vtt = self.captions.content(recording_id, lang).await?;
        vtt.ok_or_else(not_found)
    }
}

impl<G, C, S, T> RecordingCaptionsService<G, C, S, T>
where
    G: RecordingAccess,
    C: CaptionRepository,
    S: SpeechSource,
    T: Translator,
{
    /// Na língua da transcrição a legenda faz-se já; noutra, começa uma
    /// tradução, que quem chama corre em segundo plano com [`translate`].
    pub async fn generate(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        wanted: GenerateCaptionReq,
    ) -> Result<Generation, DomainError> {
        self.ensure_manager(recording_id, user_id).await?;
        let speech = self.speech.speech(recording_id).await?;
        if speech.cues.is_empty() {
            return Err(rules::no_timed_transcript());
        }
        let spoken = speech.language.unwrap_or_default();
        let lang = wanted.lang.unwrap_or_else(|| spoken.clone());
        rules::check_lang(&lang)?;
        if self.captions.is_generating(recording_id, &lang).await? {
            return Err(rules::already_generating());
        }
        let target = rules::primary(&lang);
        if !spoken.is_empty() && target == rules::primary(&spoken) {
            let vtt = rules::cues_to_vtt(&speech.cues);
            let how = Generated::Transcript(&vtt);
            let made = self.captions.start(recording_id, &lang, how, user_id);
            return Ok(Generation {
                caption: meta(made.await?),
                work: None,
            });
        }
        if !self.translator.is_available() {
            return Err(DomainError::new(
                ErrorKind::Unavailable,
                "unavailable",
                "tradução indisponível (sem LLM local)",
            ));
        }
        let targets = self.translator.targets();
        if !targets.contains(&target) {
            return Err(rules::unsupported_target(&lang, targets));
        }
        let how = Generated::Translation;
        let started = self.captions.start(recording_id, &lang, how, user_id);
        Ok(Generation {
            caption: meta(started.await?),
            work: Some(TranslationWork {
                recording_id,
                lang,
                cues: speech.cues,
            }),
        })
    }
}

impl<G, C, S, T> RecordingCaptions for RecordingCaptionsService<G, C, S, T>
where
    G: RecordingAccess,
    C: CaptionRepository,
    S: SpeechSource,
    T: Translator,
{
    async fn all(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
    ) -> Result<Vec<CaptionMeta>, DomainError> {
        let seen = self.seen(recording_id, user_id).await?;
        let found = self.captions.list(recording_id, !seen.can_manage).await?;
        Ok(found.into_iter().map(meta).collect())
    }

    async fn one(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        lang: &str,
    ) -> Result<CaptionFull, DomainError> {
        let found = self.readable(recording_id, user_id, lang).await?;
        Ok(CaptionFull {
            meta: meta(found),
            vtt: self.text(recording_id, lang).await?,
        })
    }

    async fn content(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        lang: &str,
    ) -> Result<String, DomainError> {
        let found = self.readable(recording_id, user_id, lang).await?;
        found.ensure_content()?;
        self.text(recording_id, lang).await
    }

    async fn put(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        lang: &str,
        caption: PutCaptionReq,
    ) -> Result<CaptionMeta, DomainError> {
        self.ensure_manager(recording_id, user_id).await?;
        rules::check_lang(lang)?;
        let vtt = rules::upload(&caption.vtt)?;
        let saved = self
            .captions
            .put(recording_id, lang, vtt, caption.publish, user_id);
        Ok(meta(saved.await?))
    }

    async fn publish(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        lang: &str,
        change: PatchCaptionReq,
    ) -> Result<CaptionMeta, DomainError> {
        self.ensure_manager(recording_id, user_id).await?;
        let publish = rules::parse_publication(&change.status)?;
        let current = self.captions.find(recording_id, lang).await?;
        current.ok_or_else(not_found)?.ensure_publishable()?;
        let changed = self
            .captions
            .set_published(recording_id, lang, publish, user_id);
        Ok(meta(changed.await?.ok_or_else(not_found)?))
    }

    async fn delete(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        lang: &str,
    ) -> Result<(), DomainError> {
        self.ensure_manager(recording_id, user_id).await?;
        let removed = self.captions.remove(recording_id, lang).await?;
        removed.then_some(()).ok_or_else(not_found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::content::recording_captions::Speech;
    use std::sync::Mutex;

    const OWNER: Uuid = Uuid::from_u128(1);
    const GUEST: Uuid = Uuid::from_u128(2);
    const STRANGER: Uuid = Uuid::from_u128(3);
    const TAPE: Uuid = Uuid::from_u128(9);

    /// `(estado, VTT, erro)` da única legenda, se houver.
    #[derive(Default)]
    struct OneCaption(Mutex<Option<(String, String, Option<String>)>>);

    impl OneCaption {
        fn with(status: &str) -> Self {
            Self(Mutex::new(Some((status.into(), "WEBVTT\n".into(), None))))
        }
        fn set(&self, status: &str, vtt: &str, error: Option<&str>) {
            let new = (status.into(), vtt.into(), error.map(Into::into));
            *self.0.lock().unwrap() = Some(new);
        }
        fn get(&self) -> Option<Caption> {
            let now = self.0.lock().unwrap().clone();
            now.map(|(status, _, error)| Caption {
                recording_id: TAPE,
                lang: "pt".into(),
                source: "upload".into(),
                status,
                progress_pct: None,
                error,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                published_at: None,
            })
        }
    }

    #[async_trait::async_trait]
    impl CaptionRepository for OneCaption {
        async fn list(&self, _: Uuid, only_published: bool) -> Result<Vec<Caption>, DomainError> {
            let shown = self.get().filter(|c| c.readable_by(!only_published));
            Ok(shown.into_iter().collect())
        }
        async fn find(&self, _: Uuid, _: &str) -> Result<Option<Caption>, DomainError> {
            Ok(self.get())
        }
        async fn content(&self, _: Uuid, _: &str) -> Result<Option<String>, DomainError> {
            Ok(self.0.lock().unwrap().clone().map(|c| c.1))
        }
        async fn put(
            &self,
            _: Uuid,
            _: &str,
            vtt: &str,
            publish: bool,
            _: Uuid,
        ) -> Result<Caption, DomainError> {
            self.set(if publish { "published" } else { "draft" }, vtt, None);
            Ok(self.get().unwrap())
        }
        async fn set_published(
            &self,
            _: Uuid,
            _: &str,
            publish: bool,
            _: Uuid,
        ) -> Result<Option<Caption>, DomainError> {
            self.set(
                if publish { "published" } else { "draft" },
                "WEBVTT\n",
                None,
            );
            Ok(self.get())
        }
        async fn remove(&self, _: Uuid, _: &str) -> Result<bool, DomainError> {
            Ok(self.0.lock().unwrap().take().is_some())
        }
        async fn is_generating(&self, _: Uuid, _: &str) -> Result<bool, DomainError> {
            Ok(self.get().is_some_and(|c| c.status == "generating"))
        }
        async fn start(
            &self,
            _: Uuid,
            _: &str,
            how: Generated<'_>,
            _: Uuid,
        ) -> Result<Caption, DomainError> {
            match how {
                Generated::Transcript(vtt) => self.set("draft", vtt, None),
                Generated::Translation => self.set("generating", "", None),
            }
            Ok(self.get().unwrap())
        }
        async fn progress(&self, _: Uuid, _: &str, _: i16) -> Result<(), DomainError> {
            Ok(())
        }
        async fn fail(&self, _: Uuid, _: &str, error: &str) -> Result<(), DomainError> {
            self.set("failed", "", Some(error));
            Ok(())
        }
        async fn finish(&self, _: Uuid, _: &str, vtt: &str) -> Result<(), DomainError> {
            self.set("draft", vtt, None);
            Ok(())
        }
    }

    struct Door;

    #[async_trait::async_trait]
    impl RecordingAccess for Door {
        async fn seen(&self, _: Uuid, viewer: Uuid) -> Result<Option<Seen>, DomainError> {
            Ok((viewer != STRANGER).then_some(Seen {
                duration_ms: None,
                can_manage: viewer == OWNER,
            }))
        }
    }

    /// O que se disse em português, uma cue por frase.
    struct Said(&'static [&'static str]);

    #[async_trait::async_trait]
    impl SpeechSource for Said {
        async fn speech(&self, _: Uuid) -> Result<Speech, DomainError> {
            let cues = self.0.iter().map(|t| Cue::spoken(0, 1000, (*t).into()));
            Ok(Speech {
                language: Some("pt".into()),
                cues: cues.collect(),
            })
        }
    }

    /// Não traduz «?». `false` = sem LLM.
    struct Upper(bool);

    #[async_trait::async_trait]
    impl Translator for Upper {
        fn is_available(&self) -> bool {
            self.0
        }
        fn targets(&self) -> &'static [&'static str] {
            &["pt", "en"]
        }
        async fn translate(&self, text: &str, _: &str) -> Option<String> {
            (text != "?").then(|| text.to_uppercase())
        }
    }

    type Service = RecordingCaptionsService<Door, OneCaption, Said, Upper>;

    fn service(captions: OneCaption, said: &'static [&'static str], llm: bool) -> Service {
        RecordingCaptionsService {
            access: Door,
            captions,
            speech: Said(said),
            translator: Upper(llm),
        }
    }

    fn code<T>(r: Result<T, DomainError>) -> String {
        r.err().unwrap().code.to_string()
    }

    fn wanted(lang: &str) -> GenerateCaptionReq {
        GenerateCaptionReq {
            lang: Some(lang.into()),
        }
    }

    #[tokio::test]
    async fn a_draft_is_invisible_to_who_only_watches() {
        let s = service(OneCaption::with("draft"), &[], true);
        assert!(s.all(GUEST, TAPE).await.unwrap().is_empty());
        assert_eq!(code(s.one(GUEST, TAPE, "pt").await), "not_found");
        assert_eq!(code(s.content(GUEST, TAPE, "pt").await), "not_found");
        assert!(s.content(OWNER, TAPE, "pt").await.is_ok());
        let publish = || PatchCaptionReq {
            status: "published".into(),
        };
        let refused = s.publish(GUEST, TAPE, "pt", publish()).await;
        assert_eq!(code(refused), "permission_denied");
        assert_eq!(code(s.delete(GUEST, TAPE, "pt").await), "permission_denied");
        s.publish(OWNER, TAPE, "pt", publish()).await.unwrap();
        assert!(s.one(GUEST, TAPE, "pt").await.is_ok());
        assert_eq!(code(s.all(STRANGER, TAPE).await), "not_found");
        assert_eq!(code(s.delete(STRANGER, TAPE, "pt").await), "not_found");
        s.delete(OWNER, TAPE, "pt").await.unwrap();
        assert_eq!(code(s.delete(OWNER, TAPE, "pt").await), "not_found");
    }

    #[tokio::test]
    async fn the_spoken_language_is_ready_at_once_and_another_is_translated() {
        let s = service(OneCaption::default(), &["olá", "adeus"], true);
        let refused = s.generate(GUEST, TAPE, wanted("pt")).await;
        assert_eq!(code(refused), "permission_denied");
        let now = s.generate(OWNER, TAPE, wanted("pt-AO")).await.unwrap();
        assert!(now.work.is_none() && now.caption.status == "draft");
        let later = s.generate(OWNER, TAPE, wanted("en")).await.unwrap();
        assert_eq!(later.caption.status, "generating");
        assert_eq!(
            code(s.generate(OWNER, TAPE, wanted("en")).await),
            "conflict"
        );
        assert_eq!(code(s.content(OWNER, TAPE, "en").await), "conflict");
        let done = translate(&s.captions, &s.translator, later.work.unwrap()).await;
        assert_eq!(done.unwrap(), Translation::Done);
        let vtt = s.content(OWNER, TAPE, "en").await.unwrap();
        assert!(vtt.contains("OLÁ") && vtt.contains("ADEUS"));
    }

    #[tokio::test]
    async fn one_untranslated_line_fails_the_whole_caption() {
        let s = service(OneCaption::default(), &["olá", "?"], true);
        let started = s.generate(OWNER, TAPE, wanted("en")).await.unwrap();
        let end = translate(&s.captions, &s.translator, started.work.unwrap()).await;
        assert_eq!(end.unwrap(), Translation::FailedAt { segment: 2 });
        let failed = s.captions.get().unwrap();
        assert_eq!(failed.status, "failed");
        assert!(failed.error.unwrap().contains("segmento 2 de 2"));
    }

    #[tokio::test]
    async fn what_cannot_be_generated_is_refused_before_anything_is_written() {
        let silent = service(OneCaption::default(), &[], true);
        let no_llm = service(OneCaption::default(), &["olá"], false);
        let s = service(OneCaption::default(), &["olá"], true);
        assert_eq!(
            code(silent.generate(OWNER, TAPE, wanted("pt")).await),
            "conflict"
        );
        assert_eq!(
            code(no_llm.generate(OWNER, TAPE, wanted("en")).await),
            "unavailable"
        );
        for lang in ["ja", "PT", "../x"] {
            let refused = s.generate(OWNER, TAPE, wanted(lang)).await;
            assert_eq!(code(refused), "invalid_argument");
        }
        for s in [silent, no_llm, s] {
            assert!(s.captions.get().is_none());
        }
    }
}
