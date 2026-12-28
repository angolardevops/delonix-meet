//! O que o leitor mostra à volta do vídeo: publicação, miniatura,
//! visualizações, participantes e transcrição com tempos.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use serde::Deserialize;
use uuid::Uuid;

/// Ler a transcrição e a lista de presentes exige ligação DIRECTA.
///
/// Publicar a gravação abre a REPRODUÇÃO a toda a organização; não é convite
/// para um colega que nunca esteve na reunião ler a transcrição (que pode ter
/// nomes e decisões que ninguém reviu) nem saber quem esteve lá. Quem chega por
/// publicação recebe a recusa, não «não encontrada»: já sabe que ela existe.
pub fn ensure_direct_relation(direct: bool, code: &'static str) -> Result<(), DomainError> {
    direct.then_some(()).ok_or_else(|| {
        DomainError::forbidden(code).with_message(
            "a gravação está publicada para reprodução; \
             a transcrição e os presentes são de quem participou",
        )
    })
}

/// Só `org` por agora: publicar para a organização do autor.
pub fn check_visibility(visibility: &str) -> Result<(), DomainError> {
    (visibility == "org")
        .then_some(())
        .ok_or_else(|| DomainError::invalid("invalid_argument", "visibility must be 'org'"))
}

/// Um segmento da transcrição (forma guardada pelo ai-worker, migração 0054).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Segment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    #[serde(default)]
    pub confidence: Option<f32>,
}

/// Lê os segmentos guardados, deitando fora os que não fazem sentido
/// (texto vazio, fim antes do início) em vez de falhar o leitor inteiro.
pub fn parse_segments(v: serde_json::Value) -> Vec<Segment> {
    let raw: Vec<serde_json::Value> = serde_json::from_value(v).unwrap_or_default();
    let mut out: Vec<Segment> = raw
        .into_iter()
        .filter_map(|x| serde_json::from_value::<Segment>(x).ok())
        .filter(|s| s.start_ms >= 0 && s.end_ms >= s.start_ms && !s.text.trim().is_empty())
        .map(|mut s| {
            s.text = s.text.trim().to_string();
            s
        })
        .collect();
    out.sort_by_key(|s| s.start_ms);
    out
}

/// Como está a transcrição, a partir do que se guarda: o estado da gravação,
/// quando se transcreveu e com que erro.
#[must_use]
pub fn transcript_status(recording_status: &str, done: bool, failed: bool) -> &'static str {
    match (recording_status, done, failed) {
        ("transcribing", _, _) => "transcribing",
        (_, false, _) => "none",
        (_, true, true) => "failed",
        (_, true, false) => "ready",
    }
}

#[derive(Debug, Clone)]
pub struct Transcript {
    /// `none` | `transcribing` | `ready` | `failed`.
    pub status: &'static str,
    /// Só enquanto se transcreve.
    pub progress_pct: Option<i16>,
    pub language: Option<String>,
    pub confidence: Option<f32>,
    pub transcribed_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub text: String,
    pub segments: Vec<Segment>,
}

#[derive(Debug, Clone)]
pub struct Participant {
    pub user_id: Uuid,
    pub username: String,
    pub joined_at: DateTime<Utc>,
}

/// A posição na lista de participantes: entrada, pessoa.
pub type ParticipantPosition = (DateTime<Utc>, Uuid);

/// **Não autoriza nada**: é de quem chama.
#[async_trait]
pub trait ReaderRepository: Send + Sync {
    async fn set_published(&self, recording_id: Uuid, published: bool) -> Result<(), DomainError>;
    /// Uma por pessoa por dia; repetir no mesmo dia não conta duas vezes.
    async fn count_view(&self, recording_id: Uuid, viewer: Uuid) -> Result<(), DomainError>;
    /// Por ordem de entrada, a seguir a `after`.
    async fn participants(
        &self,
        room_id: Uuid,
        after: Option<ParticipantPosition>,
        limit: i64,
    ) -> Result<Vec<Participant>, DomainError>;
    async fn transcript(&self, recording_id: Uuid) -> Result<Option<Transcript>, DomainError>;
}

#[async_trait]
pub trait Thumbnails: Send + Sync {
    /// O JPEG, se já se gerou.
    async fn read(&self, recording_id: Uuid) -> Option<Vec<u8>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watching_a_published_recording_does_not_open_its_transcript() {
        let refused = ensure_direct_relation(false, "recording.transcript_forbidden");
        assert_eq!(refused.unwrap_err().code, "recording.transcript_forbidden");
        assert!(ensure_direct_relation(true, "x").is_ok());
    }

    #[test]
    fn segmentos_invalidos_saem_sem_partir_o_resto() {
        let v = serde_json::json!([
            {"start_ms": 5000, "end_ms": 6000, "text": " segundo ", "confidence": 0.8},
            {"start_ms": 0, "end_ms": 4000, "text": "primeiro"},
            {"start_ms": 7000, "end_ms": 6500, "text": "fim antes do início"},
            {"start_ms": 8000, "end_ms": 9000, "text": "   "},
            {"start_ms": "não é número", "text": "forma errada"}
        ]);
        let s = parse_segments(v);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].text, "primeiro");
        assert_eq!(s[1].text, "segundo");
        assert!(parse_segments(serde_json::json!({"não": "é lista"})).is_empty());
    }

    #[test]
    fn the_transcript_status_says_what_happened() {
        assert_eq!(
            transcript_status("transcribing", true, true),
            "transcribing"
        );
        assert_eq!(transcript_status("ready", false, false), "none");
        assert_eq!(transcript_status("ready", true, true), "failed");
        assert_eq!(transcript_status("ready", true, false), "ready");
    }
}
