//! Legendas de uma gravação, por língua: o WebVTT, quem as lê e os portos.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub const MAX_VTT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_CUES: usize = 20_000;
/// Uma geração parada há mais do que isto conta como abandonada (pod reiniciado).
pub const STALE_GENERATING_MINUTES: i32 = 30;

// ---------- WebVTT ----------

#[derive(Debug, Clone, PartialEq)]
pub struct Cue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

impl Cue {
    /// Uma cue dura pelo menos 1 ms: há segmentos instantâneos.
    #[must_use]
    pub fn spoken(start_ms: i64, end_ms: i64, text: String) -> Self {
        Self {
            start_ms,
            end_ms: end_ms.max(start_ms + 1),
            text,
        }
    }
}

/// `hh:mm:ss.ttt` ou `mm:ss.ttt` → milissegundos (a forma que o WebVTT exige).
fn parse_timestamp(s: &str) -> Option<i64> {
    let (hms, frac) = s.split_once('.')?;
    if frac.len() != 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ms: i64 = frac.parse().ok()?;
    let parts: Vec<&str> = hms.split(':').collect();
    let nums: Vec<i64> = parts
        .iter()
        .map(|p| {
            (p.len() >= 2 && p.bytes().all(|b| b.is_ascii_digit()))
                .then(|| p.parse().ok())
                .flatten()
        })
        .collect::<Option<_>>()?;
    let (h, m, sec) = match nums.as_slice() {
        [m, s] => (0, *m, *s),
        [h, m, s] => (*h, *m, *s),
        _ => return None,
    };
    if m > 59 || sec > 59 {
        return None;
    }
    Some(((h * 60 + m) * 60 + sec) * 1000 + ms)
}

fn fmt_timestamp(ms: i64) -> String {
    let ms = ms.max(0);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

/// Valida um ficheiro WebVTT e devolve as cues. A mensagem de erro diz a linha.
pub fn parse_vtt(src: &str) -> Result<Vec<Cue>, String> {
    let src = src.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut lines = src.split('\n').enumerate().peekable();
    match lines.next() {
        Some((_, first))
            if first == "WEBVTT"
                || first.starts_with("WEBVTT ")
                || first.starts_with("WEBVTT\t") => {}
        _ => return Err("a primeira linha tem de ser WEBVTT".into()),
    }
    // Cabeçalho: até à primeira linha em branco.
    for (_, l) in lines.by_ref() {
        if l.trim().is_empty() {
            break;
        }
    }
    let mut cues = Vec::new();
    while let Some((n, line)) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        // Blocos que não são cues: saltam até à linha em branco.
        if line.starts_with("NOTE") || line == "STYLE" || line == "REGION" {
            for (_, l) in lines.by_ref() {
                if l.trim().is_empty() {
                    break;
                }
            }
            continue;
        }
        // Identificador opcional antes da linha de tempos.
        let (n, timing) = if line.contains("-->") {
            (n, line)
        } else {
            match lines.next() {
                Some((m, l)) if l.contains("-->") => (m, l),
                _ => return Err(format!("linha {}: falta a linha de tempos", n + 1)),
            }
        };
        let (a, rest) = timing
            .split_once("-->")
            .ok_or_else(|| format!("linha {}: tempos inválidos", n + 1))?;
        let b = rest.split_whitespace().next().unwrap_or("");
        let start =
            parse_timestamp(a.trim()).ok_or_else(|| format!("linha {}: início inválido", n + 1))?;
        let end = parse_timestamp(b).ok_or_else(|| format!("linha {}: fim inválido", n + 1))?;
        if end < start {
            return Err(format!("linha {}: o fim é anterior ao início", n + 1));
        }
        let mut text = Vec::new();
        while let Some((_, l)) = lines.peek() {
            if l.trim().is_empty() {
                break;
            }
            if l.contains("-->") {
                return Err(format!("linha {}: cue sem linha em branco antes", n + 2));
            }
            text.push(lines.next().map(|x| x.1).unwrap_or_default());
        }
        cues.push(Cue {
            start_ms: start,
            end_ms: end,
            text: text.join("\n"),
        });
        if cues.len() > MAX_CUES {
            return Err(format!("no máximo {MAX_CUES} legendas por ficheiro"));
        }
    }
    Ok(cues)
}

/// Texto de uma cue sem o que o WebVTT interpretaria como marcação ou fim de bloco.
fn cue_text(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace("-->", "→")
}

pub fn cues_to_vtt(cues: &[Cue]) -> String {
    let mut out = String::from("WEBVTT\n");
    for c in cues {
        out.push_str(&format!(
            "\n{} --> {}\n{}\n",
            fmt_timestamp(c.start_ms),
            fmt_timestamp(c.end_ms),
            cue_text(&c.text)
        ));
    }
    out
}

/// `pt-AO` → `pt`.
#[must_use]
pub fn primary(lang: &str) -> &str {
    lang.split('-').next().unwrap_or(lang)
}

fn valid_lang(lang: &str) -> bool {
    let mut parts = lang.split('-');
    let p = parts.next().unwrap_or("");
    let ok_primary = (2..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_lowercase());
    let ok_rest = match (parts.next(), parts.next()) {
        (None, _) => true,
        (Some(r), None) => {
            (2..=8).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        _ => false,
    };
    ok_primary && ok_rest
}

pub fn check_lang(lang: &str) -> Result<(), DomainError> {
    if valid_lang(lang) {
        Ok(())
    } else {
        Err(bad("lang must be a short BCP 47 tag (pt, pt-AO, en)"))
    }
}

fn bad(message: impl Into<String>) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

fn conflict(message: impl Into<String>) -> DomainError {
    DomainError::conflict("conflict", message)
}

/// Um ficheiro enviado por quem gere a gravação, validado.
pub fn upload(vtt: &str) -> Result<&str, DomainError> {
    if vtt.len() > MAX_VTT_BYTES {
        return Err(bad("VTT maior do que 2 MB"));
    }
    parse_vtt(vtt).map_err(|e| bad(format!("VTT inválido: {e}")))?;
    Ok(vtt.trim_start_matches('\u{feff}'))
}

/// `true` = publicar.
pub fn parse_publication(status: &str) -> Result<bool, DomainError> {
    match status {
        "published" => Ok(true),
        "draft" => Ok(false),
        _ => Err(bad("status must be 'draft' or 'published'")),
    }
}

/// Escrever legendas exige gerir a gravação. Quem só vê já sabe que existe.
pub fn ensure_manager(can_manage: bool) -> Result<(), DomainError> {
    can_manage
        .then_some(())
        .ok_or_else(|| DomainError::forbidden("permission_denied").with_message("forbidden"))
}

#[derive(Debug, Clone)]
pub struct Caption {
    pub recording_id: Uuid,
    pub lang: String,
    /// `upload` | `transcript` | `translation`.
    pub source: String,
    /// `generating` | `draft` | `published` | `failed`.
    pub status: String,
    pub progress_pct: Option<i16>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub published_at: Option<DateTime<Utc>>,
}

impl Caption {
    #[must_use]
    pub fn readable_by(&self, can_manage: bool) -> bool {
        can_manage || self.status == "published"
    }

    fn is_ready(&self) -> bool {
        matches!(self.status.as_str(), "draft" | "published")
    }

    pub fn ensure_content(&self) -> Result<(), DomainError> {
        let ready = self.is_ready().then_some(());
        ready.ok_or_else(|| conflict("esta legenda não tem conteúdo pronto"))
    }

    pub fn ensure_publishable(&self) -> Result<(), DomainError> {
        self.is_ready().then_some(()).ok_or_else(|| {
            conflict(format!(
                "a legenda está em «{}» e não se pode publicar",
                self.status
            ))
        })
    }
}

/// Uma legenda feita por nós.
#[derive(Debug, Clone, Copy)]
pub enum Generated<'a> {
    /// O VTT dos segmentos, na língua da transcrição: fica em rascunho.
    Transcript(&'a str),
    /// Uma tradução que vai começar.
    Translation,
}

pub fn no_timed_transcript() -> DomainError {
    conflict("a gravação ainda não tem transcrição com tempos")
}

pub fn already_generating() -> DomainError {
    conflict("já há uma geração a decorrer para esta língua")
}

pub fn unsupported_target(lang: &str, targets: &[&str]) -> DomainError {
    bad(format!(
        "tradução para «{lang}» não suportada; línguas: {}",
        targets.join(", ")
    ))
}

/// O que se disse, com tempos, e em que língua.
#[derive(Debug, Clone, Default)]
pub struct Speech {
    pub language: Option<String>,
    pub cues: Vec<Cue>,
}

#[async_trait]
pub trait SpeechSource: Send + Sync {
    async fn speech(&self, recording_id: Uuid) -> Result<Speech, DomainError>;
}

#[async_trait]
pub trait Translator: Send + Sync {
    /// Há um LLM local configurado.
    fn is_available(&self) -> bool;
    /// As línguas (primárias) para que traduz.
    fn targets(&self) -> &'static [&'static str];
    /// `None` = não conseguiu.
    async fn translate(&self, text: &str, target: &str) -> Option<String>;
}

#[async_trait]
pub trait CaptionRepository: Send + Sync {
    /// Por língua.
    async fn list(
        &self,
        recording_id: Uuid,
        only_published: bool,
    ) -> Result<Vec<Caption>, DomainError>;
    async fn find(&self, recording_id: Uuid, lang: &str) -> Result<Option<Caption>, DomainError>;
    async fn content(&self, recording_id: Uuid, lang: &str) -> Result<Option<String>, DomainError>;
    /// Cria ou substitui a desta língua.
    async fn put(
        &self,
        recording_id: Uuid,
        lang: &str,
        vtt: &str,
        publish: bool,
        by: Uuid,
    ) -> Result<Caption, DomainError>;
    async fn set_published(
        &self,
        recording_id: Uuid,
        lang: &str,
        publish: bool,
        by: Uuid,
    ) -> Result<Option<Caption>, DomainError>;
    /// `false` = não havia.
    async fn remove(&self, recording_id: Uuid, lang: &str) -> Result<bool, DomainError>;
    /// Há uma geração a decorrer que não foi abandonada.
    async fn is_generating(&self, recording_id: Uuid, lang: &str) -> Result<bool, DomainError>;
    /// Cria ou substitui a desta língua.
    async fn start(
        &self,
        recording_id: Uuid,
        lang: &str,
        how: Generated<'_>,
        by: Uuid,
    ) -> Result<Caption, DomainError>;
    async fn progress(&self, recording_id: Uuid, lang: &str, pct: i16) -> Result<(), DomainError>;
    async fn fail(&self, recording_id: Uuid, lang: &str, error: &str) -> Result<(), DomainError>;
    /// Passa a rascunho, se ainda estava a ser gerada.
    async fn finish(&self, recording_id: Uuid, lang: &str, vtt: &str) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vtt_valido_com_identificadores_notas_e_definicoes() {
        let src = "\u{feff}WEBVTT - legendas pt-AO\r\n\r\nNOTE isto é um comentário\r\nque continua\r\n\r\n1\r\n00:00:01.000 --> 00:00:04.500 line:90%\r\nOlá a todos\r\nsegunda linha\r\n\r\n01:05.250 --> 01:07.000\r\nBoa tarde\r\n";
        let c = parse_vtt(src).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].start_ms, 1000);
        assert_eq!(c[0].end_ms, 4500);
        assert_eq!(c[0].text, "Olá a todos\nsegunda linha");
        assert_eq!(c[1].start_ms, 65_250);
    }

    #[test]
    fn vtt_invalido_diz_a_linha() {
        assert!(parse_vtt("SRT\n\n1\n00:00:01,000 --> 00:00:02,000\nx").is_err());
        let e = parse_vtt("WEBVTT\n\n00:00:05.000 --> 00:00:01.000\nx\n").unwrap_err();
        assert!(e.contains("linha 3"), "{e}");
        assert!(parse_vtt("WEBVTT\n\n00:00:01,000 --> 00:00:02.000\nx\n").is_err());
        assert!(parse_vtt("WEBVTT\n\n00:61.000 --> 00:62.000\nx\n").is_err());
    }

    #[test]
    fn transcricao_vira_vtt_que_o_proprio_parser_aceita() {
        let cues = [
            Cue::spoken(
                0,
                3_725_004,
                "a <b>marcação</b> --> não passa & escapa".into(),
            ),
            Cue::spoken(5000, 5000, "instantâneo".into()),
        ];
        let vtt = cues_to_vtt(&cues);
        assert!(vtt.starts_with("WEBVTT\n"));
        assert!(vtt.contains("00:00:00.000 --> 01:02:05.004"));
        assert!(!vtt.contains("<b>"), "{vtt}");
        let back = parse_vtt(&vtt).unwrap();
        assert_eq!(back.len(), 2);
        assert!(back[1].end_ms > back[1].start_ms);
    }

    #[test]
    fn linguas_aceites() {
        for ok in ["pt", "pt-AO", "en", "zh", "kmb", "zh-Hans"] {
            assert!(valid_lang(ok), "{ok}");
        }
        for bad in ["", "PT", "portugues", "pt_AO", "pt-", "pt-AO-x", "../x"] {
            assert!(!valid_lang(bad), "{bad}");
        }
        assert_eq!(primary("pt-AO"), "pt");
    }

    fn caption(status: &str) -> Caption {
        Caption {
            recording_id: Uuid::nil(),
            lang: "pt".into(),
            source: "upload".into(),
            status: status.into(),
            progress_pct: None,
            error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            published_at: None,
        }
    }

    #[test]
    fn drafts_are_for_who_manages_and_unfinished_ones_have_no_content() {
        assert!(caption("published").readable_by(false));
        for hidden in ["draft", "generating", "failed"] {
            assert!(!caption(hidden).readable_by(false) && caption(hidden).readable_by(true));
        }
        for (status, content) in [
            ("draft", true),
            ("published", true),
            ("generating", false),
            ("failed", false),
        ] {
            assert_eq!(caption(status).ensure_content().is_ok(), content);
            assert_eq!(caption(status).ensure_publishable().is_ok(), content);
        }
    }

    #[test]
    fn an_uploaded_file_is_checked_before_it_is_kept() {
        assert_eq!(upload("\u{feff}WEBVTT\n").unwrap(), "WEBVTT\n");
        let huge = format!("WEBVTT\n\n{}", "x".repeat(MAX_VTT_BYTES));
        for refused in ["", "SRT", huge.as_str()] {
            assert_eq!(upload(refused).unwrap_err().code, "invalid_argument");
        }
    }
}
