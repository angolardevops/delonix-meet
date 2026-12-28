//! A biblioteca de gravações: cada gravação com os factos de acesso de quem
//! pede, e o porto que a lê.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::recording::{require_file, AccessFacts, Kind, LibraryScope, ProcessingFacts};

/// Uma gravação vista por uma pessoa.
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: Uuid,
    pub room_id: Uuid,
    pub room_code: String,
    pub uploader_id: Uuid,
    pub uploader_name: String,
    pub filename: String,
    pub size_bytes: i64,
    pub created_at: DateTime<Utc>,
    pub status: String,
    pub failure_reason: Option<String>,
    pub transcribed: bool,
    pub transcription_failed: bool,
    pub lease_active: bool,
    pub kind: String,
    pub duration_ms: Option<i64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub fps: Option<f32>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub has_thumbnail: bool,
    pub progress_pct: Option<i16>,
    pub transcript_language: Option<String>,
    pub transcribed_at: Option<DateTime<Utc>>,
    pub description: String,
    pub tags: Vec<String>,
    pub visibility: String,
    pub published_at: Option<DateTime<Utc>>,
    pub published: bool,
    pub is_uploader: bool,
    pub participant: bool,
    pub shared: bool,
    pub org_admin: bool,
    pub active_member: bool,
    pub archived_member: bool,
    pub published_to_my_org: bool,
    pub share_count: i64,
    pub chapter_count: i64,
    pub comment_count: i64,
    pub view_count: i64,
    pub participant_count: i64,
    pub caption_languages: Vec<String>,
    pub uploader_org_id: Option<Uuid>,
    pub uploader_org_name: Option<String>,
}

impl Entry {
    #[must_use]
    pub fn facts(&self) -> AccessFacts {
        AccessFacts {
            is_uploader: self.is_uploader,
            participant: self.participant,
            shared: self.shared,
            org_admin: self.org_admin,
            active_member: self.active_member,
            archived_member: self.archived_member,
            published_to_my_org: self.published_to_my_org,
        }
    }

    #[must_use]
    pub fn processing_facts(&self) -> ProcessingFacts<'_> {
        ProcessingFacts {
            status: &self.status,
            transcribed: self.transcribed,
            transcription_failed: self.transcription_failed,
            lease_active: self.lease_active,
        }
    }

    /// Recusa o que só faz sentido sobre uma gravação com ficheiro.
    pub fn require_file(&self) -> Result<(), DomainError> {
        require_file(self.processing_facts())
    }
}

/// O que vem ausente fica como está.
#[derive(Debug, Clone, Default)]
pub struct Change {
    pub filename: Option<String>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub kind: Option<Kind>,
}

/// Uma sala, e se quem pede lá esteve.
#[derive(Debug, Clone, Copy)]
pub struct RoomVisit {
    pub room_id: Uuid,
    pub was_there: bool,
}

pub fn ensure_was_there(visit: RoomVisit) -> Result<(), DomainError> {
    visit.was_there.then_some(()).ok_or_else(|| {
        DomainError::forbidden("room.not_participant").with_message("só quem participou na sala")
    })
}

/// Só [`Shelf::library`] filtra por acesso. O resto devolve a gravação com os
/// factos de `viewer`, e quem chama decide por eles.
#[async_trait]
pub trait Shelf: Send + Sync {
    async fn find(&self, id: Uuid, viewer: Uuid) -> Result<Option<Entry>, DomainError>;
    async fn by_ids(&self, ids: &[Uuid], viewer: Uuid) -> Result<Vec<Entry>, DomainError>;
    async fn room(&self, code: &str, viewer: Uuid) -> Result<Option<RoomVisit>, DomainError>;
    /// Mais recentes primeiro.
    async fn in_room(&self, room_id: Uuid, viewer: Uuid) -> Result<Vec<Entry>, DomainError>;
    /// As que `viewer` vê nessa biblioteca, mais recentes primeiro.
    async fn library(
        &self,
        viewer: Uuid,
        scope: LibraryScope,
        search: Option<&str>,
    ) -> Result<Vec<Entry>, DomainError>;
    /// O excerto que responde à pesquisa, por gravação.
    async fn snippets(
        &self,
        ids: &[Uuid],
        search: &str,
    ) -> Result<Vec<(Uuid, String)>, DomainError>;
    async fn update(&self, id: Uuid, change: &Change) -> Result<(), DomainError>;
}
