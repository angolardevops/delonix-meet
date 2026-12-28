//! Corrigir um capítulo à mão, e gerá-los da transcrição com o LLM local.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{jobs::Retry, DomainError};
use serde::Deserialize;
use uuid::Uuid;

use super::{recording_notes::Chapter, recording_reader::Segment};

pub const MAX_CHAPTER_TITLE_CHARS: usize = 200;
/// Tecto de capítulos que se aceitam de uma resposta do LLM.
const MAX_AUTO_CHAPTERS: usize = 30;
/// Texto da transcrição que se envia ao LLM (janela de contexto do modelo pequeno).
pub const PROMPT_BUDGET_CHARS: usize = 24_000;
/// Tecto da chamada ao modelo numa geração de capítulos.
pub const GENERATE_TIMEOUT: Duration = Duration::from_secs(300);
/// Uma geração `running` sem sinal há mais do que o tecto da chamada mais esta
/// folga lê-se como interrompida (o pod morreu a meio), sem varredor.
const STALE_MARGIN_SECS: u64 = 60;

#[must_use]
pub fn stale_after_secs() -> f64 {
    (GENERATE_TIMEOUT.as_secs() + STALE_MARGIN_SECS) as f64
}

fn bad(message: impl Into<String>) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

/// Dois capítulos não começam no mesmo instante.
pub fn taken_instant() -> DomainError {
    DomainError::conflict("conflict", "já existe um capítulo nesse instante")
}

pub fn clean_title(raw: &str) -> Result<String, DomainError> {
    let title = raw.trim();
    if title.is_empty() || title.chars().count() > MAX_CHAPTER_TITLE_CHARS {
        return Err(bad(format!(
            "title must be 1-{MAX_CHAPTER_TITLE_CHARS} chars"
        )));
    }
    Ok(title.to_string())
}

/// Valida o instante de um comentário/capítulo contra a duração medida.
pub fn check_t_ms(t_ms: i64, duration_ms: Option<i64>) -> Result<(), DomainError> {
    if t_ms < 0 {
        return Err(bad("t_ms must be >= 0"));
    }
    if let Some(d) = duration_ms {
        if t_ms > d {
            return Err(bad(format!(
                "t_ms ({t_ms}) passa do fim da gravação ({d} ms)"
            )));
        }
    }
    Ok(())
}

fn fmt_secs(ms: i64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// Linhas `[hh:mm:ss] texto` que cabem no orçamento do prompt.
///
/// Uma transcrição longa não se corta no fim (os últimos capítulos
/// desapareciam): juntam-se segmentos seguidos em blocos maiores até caber.
pub fn transcript_digest(segments: &[Segment], budget: usize) -> String {
    let mut window_ms: i64 = 0;
    loop {
        let mut lines: Vec<String> = Vec::new();
        let mut cur: Option<(i64, i64, String)> = None;
        for s in segments {
            match &mut cur {
                Some((start, _end, text)) if s.start_ms - *start < window_ms => {
                    text.push(' ');
                    text.push_str(&s.text);
                }
                _ => {
                    if let Some((start, _, text)) = cur.take() {
                        lines.push(format!("[{}] {text}", fmt_secs(start)));
                    }
                    cur = Some((s.start_ms, s.end_ms, s.text.clone()));
                }
            }
        }
        if let Some((start, _, text)) = cur {
            lines.push(format!("[{}] {text}", fmt_secs(start)));
        }
        let out = lines.join("\n");
        if out.chars().count() <= budget || window_ms >= 600_000 {
            // Com blocos de 10 min e ainda grande demais, corta-se cada bloco.
            return if out.chars().count() <= budget {
                out
            } else {
                let per = budget / lines.len().max(1);
                lines
                    .iter()
                    .map(|l| l.chars().take(per.max(40)).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .chars()
                    .take(budget)
                    .collect()
            };
        }
        window_ms = if window_ms == 0 {
            30_000
        } else {
            window_ms * 2
        };
    }
}

#[derive(Deserialize)]
struct RawChapter {
    #[serde(alias = "t", alias = "time", alias = "start_seconds")]
    start: serde_json::Value,
    title: String,
}

/// `12`, `"12"`, `"00:12"`, `"01:02:03"` → milissegundos.
fn raw_time_ms(v: &serde_json::Value) -> Option<i64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64().map(|f| (f * 1000.0).round() as i64),
        serde_json::Value::String(s) => {
            let s = s.trim().trim_matches(|c| c == '[' || c == ']');
            if let Ok(f) = s.parse::<f64>() {
                return Some((f * 1000.0).round() as i64);
            }
            let parts: Vec<f64> = s
                .split(':')
                .map(|p| p.parse::<f64>())
                .collect::<Result<_, _>>()
                .ok()?;
            let secs = parts.iter().fold(0.0, |acc, p| acc * 60.0 + p);
            (parts.len() <= 3).then_some((secs * 1000.0).round() as i64)
        }
        _ => None,
    }
}

/// Lê a resposta do LLM: o primeiro array JSON, com `start` (segundos ou
/// `hh:mm:ss`) e `title`. O que não se aproveita sai, sem inventar nada.
pub fn parse_llm_chapters(answer: &str, duration_ms: i64) -> Vec<(i64, String)> {
    let (Some(a), Some(b)) = (answer.find('['), answer.rfind(']')) else {
        return vec![];
    };
    if b <= a {
        return vec![];
    }
    let raw: Vec<serde_json::Value> = serde_json::from_str(&answer[a..=b]).unwrap_or_default();
    let mut out: Vec<(i64, String)> = raw
        .into_iter()
        .filter_map(|v| serde_json::from_value::<RawChapter>(v).ok())
        .filter_map(|c| {
            let t = raw_time_ms(&c.start)?;
            let title: String = c
                .title
                .trim()
                .chars()
                .take(MAX_CHAPTER_TITLE_CHARS)
                .collect();
            (t >= 0 && t <= duration_ms && !title.is_empty()).then_some((t, title))
        })
        .collect();
    out.sort_by_key(|c| c.0);
    out.dedup_by_key(|c| c.0 / 1000);
    out.truncate(MAX_AUTO_CHAPTERS);
    out
}

/// O pedido ao modelo, com a transcrição já reduzida ao orçamento.
#[must_use]
pub fn prompt(segments: &[Segment]) -> String {
    let digest = transcript_digest(segments, PROMPT_BUDGET_CHARS);
    format!(
        "You split a recorded session into chapters. Below is its transcript; each line \
         starts with the time [hh:mm:ss] when that passage begins.\n\
         Return ONLY a JSON array, no prose, like \
         [{{\"start\": \"00:00:00\", \"title\": \"…\"}}]. Rules: 3 to 12 chapters; the \
         first starts at 00:00:00; every start MUST be one of the times shown in the \
         transcript; titles are short (max 8 words) and in the SAME language as the \
         transcript; never invent topics that are not in the text.\n\nTranscript:\n{digest}"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Generated(usize),
    /// Não há transcrição com segmentos: não há de onde gerar.
    NoTranscript,
    /// Sem LLM configurado, ou não respondeu.
    LlmUnavailable,
    /// O modelo respondeu, mas sem um único capítulo utilizável.
    BadResponse,
    /// Já há uma geração a decorrer para esta gravação.
    AlreadyRunning,
}

impl Outcome {
    /// Capítulos gravados, ou o código e o texto com que a geração fica
    /// fechada como falhada.
    pub fn closing(self) -> Result<usize, (&'static str, &'static str)> {
        match self {
            Self::Generated(n) => Ok(n),
            Self::BadResponse => Err((
                "ai.bad_response",
                "o modelo devolveu uma resposta sem capítulos utilizáveis",
            )),
            _ => Err(("ai.unavailable", "IA local não configurada ou sem resposta")),
        }
    }
}

/// Como fecha uma geração que rebentou.
pub const CRASHED: (&str, &str) = ("internal", "erro interno ao gerar os capítulos");

/// O estado da última geração.
#[derive(Debug, Clone)]
pub struct Generation {
    pub recording_id: Uuid,
    /// `idle` (nunca pedida) | `running` | `succeeded` | `failed`.
    pub status: String,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub chapter_count: Option<i32>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

impl Generation {
    #[must_use]
    pub fn never_asked(recording_id: Uuid) -> Self {
        Self {
            recording_id,
            status: "idle".into(),
            error_code: None,
            error: None,
            chapter_count: None,
            started_at: None,
            finished_at: None,
        }
    }
}

/// **Não autoriza nada**: é de quem chama.
#[async_trait]
pub trait ChapterEditing: Send + Sync {
    /// Por marca temporal.
    async fn all(&self, recording_id: Uuid) -> Result<Vec<Chapter>, DomainError>;
    /// O que vem ausente fica como está; mudar alguma coisa torna-o manual.
    /// `None` = não existe. Um instante ocupado é [`taken_instant`].
    async fn correct(
        &self,
        recording_id: Uuid,
        id: Uuid,
        t_ms: Option<i64>,
        title: Option<&str>,
    ) -> Result<Option<Chapter>, DomainError>;
    async fn exists(&self, recording_id: Uuid, id: Uuid) -> Result<bool, DomainError>;
}

#[async_trait]
pub trait GenerationRepository: Send + Sync {
    /// Uma geração `running` há tempo demais lê-se como interrompida.
    async fn state(&self, recording_id: Uuid) -> Result<Option<Generation>, DomainError>;
    /// `false` = já há uma viva: dois pedidos ao mesmo tempo não arrancam duas.
    async fn start(&self, recording_id: Uuid, by: Option<Uuid>) -> Result<bool, DomainError>;
    /// Só fecha uma geração que ainda está `running`.
    async fn finish(
        &self,
        recording_id: Uuid,
        result: Result<usize, (&str, &str)>,
    ) -> Result<(), DomainError>;
    async fn duration_ms(&self, recording_id: Uuid) -> Result<Option<i64>, DomainError>;
    /// Substitui os automáticos e marca a gravação como gerada, tudo ou nada.
    /// Os manuais ficam, e um instante que um deles ocupa não se repete.
    /// Devolve quantos gravou.
    async fn replace_automatic(
        &self,
        recording_id: Uuid,
        chapters: &[(i64, String)],
    ) -> Result<usize, DomainError>;
}

/// Três tentativas, 5 e 20 minutos entre elas.
///
/// Mais longo do que o das exportações porque ninguém está à espera disto: os
/// capítulos são uma comodidade que aparece depois da transcrição, e um modelo
/// local que estourou o prazo tem mais chance de responder daqui a vinte
/// minutos do que daqui a trinta segundos.
pub const RETRY: Retry = Retry {
    max_attempts: 3,
    delays: &[300, 1200],
    jitter: 0.2,
};

/// As gravações transcritas que ainda não têm capítulos.
#[async_trait]
pub trait ChapterQueue: Send + Sync {
    /// Leva as próximas. Conta já uma tentativa a cada uma.
    async fn claim(&self) -> Result<Vec<Uuid>, DomainError>;
    /// Devolve a tentativa contada, quando a falha não é desta gravação.
    async fn give_back(&self, recording_id: Uuid) -> Result<(), DomainError>;
    /// Adia pela política [`RETRY`]. Sem isto um erro repetia-se a cada volta e
    /// atrasava as que vinham atrás.
    async fn postpone(&self, recording_id: Uuid) -> Result<(), DomainError>;
}

/// O LLM local.
#[async_trait]
pub trait ChapterWriter: Send + Sync {
    fn is_available(&self) -> bool;
    /// `None` = não respondeu.
    async fn answer(&self, prompt: String) -> Option<String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start: i64, text: &str) -> Segment {
        Segment {
            start_ms: start,
            end_ms: start + 4000,
            text: text.into(),
            confidence: None,
        }
    }

    #[test]
    fn resposta_do_llm_com_prosa_a_volta() {
        let a = r#"Aqui estão os capítulos:
        [{"start": "00:00:00", "title": "Abertura"},
         {"start": 95, "title": "  Rede de Luanda  "},
         {"t": "00:05:10", "title": "Perguntas"},
         {"start": "99:00:00", "title": "Depois do fim"},
         {"start": "00:05:10.4", "title": "Repetido no mesmo segundo"},
         {"start": 30, "title": ""},
         {"title": "Sem instante"}]
        Espero que ajude."#;
        let c = parse_llm_chapters(a, 600_000);
        assert_eq!(
            c,
            vec![
                (0, "Abertura".to_string()),
                (95_000, "Rede de Luanda".to_string()),
                (310_000, "Perguntas".to_string()),
            ]
        );
    }

    #[test]
    fn resposta_sem_json_nao_inventa_capitulos() {
        assert!(parse_llm_chapters("Não consegui.", 1000).is_empty());
        assert!(parse_llm_chapters("] [", 1000).is_empty());
    }

    #[test]
    fn digest_curto_fica_linha_a_linha() {
        let s = vec![seg(0, "olá"), seg(65_000, "segundo tema")];
        assert_eq!(
            transcript_digest(&s, 1000),
            "[00:00:00] olá\n[00:01:05] segundo tema"
        );
    }

    #[test]
    fn digest_longo_junta_blocos_e_cobre_ate_ao_fim() {
        let s: Vec<Segment> = (0..2000)
            .map(|i| seg(i * 5000, "uma frase razoavelmente comprida da transcrição"))
            .collect();
        let d = transcript_digest(&s, 24_000);
        assert!(d.chars().count() <= 24_000, "{}", d.chars().count());
        // O último bloco (perto de 2h46) tem de lá estar: cortar no fim perdia capítulos.
        assert!(d.contains("[02:4"), "o fim da sessão desapareceu do prompt");
    }

    #[test]
    fn instante_depois_do_fim_e_recusado() {
        assert!(check_t_ms(1000, Some(2000)).is_ok());
        assert!(check_t_ms(3000, Some(2000)).is_err());
        assert!(check_t_ms(-1, None).is_err());
        assert!(check_t_ms(99_999_999, None).is_ok());
    }
}
