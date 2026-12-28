//! Os ficheiros de uma gravação: o composto e as pistas por fonte (gravação
//! ISO, ADR-0014 §2.3). Uma pista é a mesma gravação vista por uma câmara: a
//! autorização é a mesma, e levá-la exige a permissão de descarregar.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::{
    recording::{file_status, processing_conflict, FileStatus},
    recording_library::Entry,
};

#[derive(Debug, Clone)]
pub struct Track {
    pub id: Uuid,
    pub kind: String,
    pub size_bytes: i64,
    pub starts_at_ms: i64,
    pub source_number: Option<i32>,
    pub source_label: Option<String>,
    pub publisher_id: Uuid,
}

/// O ficheiro de uma pista.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackFile {
    pub filename: String,
    pub kind: String,
}

impl TrackFile {
    /// O vídeo é IVF, que nenhum browser toca: sai como descarga.
    #[must_use]
    pub fn content_type(&self) -> &'static str {
        if self.kind.ends_with("audio") {
            "audio/ogg"
        } else {
            "application/octet-stream"
        }
    }
}

/// O ficheiro composto pode servir-se? Diz porquê quando não: a compor não é
/// uma falha, e uma falha responde com a sua causa.
pub fn ensure_playable(entry: &Entry) -> Result<(), DomainError> {
    if file_status(entry.processing_facts()) == FileStatus::Processing {
        return Err(processing_conflict());
    }
    if entry.status == "ready" {
        return Ok(());
    }
    let cause = entry.failure_reason.as_deref();
    Err(DomainError::invalid(
        "invalid_argument",
        cause.unwrap_or("Esta gravação falhou e não tem ficheiro."),
    ))
}

/// Chegar à gravação não chega: quem a gere sem lá ter estado leva o ficheiro,
/// mas não a reproduz nem lhe vê as pistas.
pub fn ensure_viewer(
    entry: &Entry,
    code: &'static str,
    refusal: &'static str,
) -> Result<(), DomainError> {
    let allowed = entry.facts().can_view();
    allowed
        .then_some(())
        .ok_or_else(|| DomainError::forbidden(code).with_message(refusal))
}

pub fn ensure_downloads(entry: &Entry, refusal: &'static str) -> Result<(), DomainError> {
    let allowed = entry.facts().can_download();
    allowed
        .then_some(())
        .ok_or_else(|| DomainError::forbidden("recording.download_forbidden").with_message(refusal))
}

/// **Não autoriza nada**: é de quem chama.
#[async_trait]
pub trait TrackRepository: Send + Sync {
    /// Por número da câmara; as que não o têm, no fim.
    async fn all(&self, recording_id: Uuid) -> Result<Vec<Track>, DomainError>;
    /// Só uma pista DESTA gravação.
    async fn file(&self, recording_id: Uuid, id: Uuid) -> Result<Option<TrackFile>, DomainError>;
}
