//! Capítulos e comentários de uma gravação: quem os escreve, e os portos.
//! Os limites do texto e das marcas temporais vivem em [`super::recording`].

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::recording::MAX_CHAPTERS;

/// O que uma pessoa que VÊ a gravação precisa de saber dela.
#[derive(Debug, Clone, Copy)]
pub struct Seen {
    pub duration_ms: Option<i64>,
    pub can_manage: bool,
}

fn not_found() -> DomainError {
    DomainError::not_found("not_found").with_message("not found")
}

/// Não existir e não chegar lá respondem o mesmo.
pub fn ensure_seen(seen: Option<Seen>) -> Result<Seen, DomainError> {
    seen.ok_or_else(not_found)
}

pub fn ensure_manager(can_manage: bool) -> Result<(), DomainError> {
    can_manage.then_some(()).ok_or_else(|| {
        DomainError::forbidden("recording.not_manager")
            .with_message("só o dono da gravação ou um administrador da organização a altera")
    })
}

/// Um comentário escrito por outra pessoa não se altera nem se apaga.
pub fn ensure_author(comment: &Comment, user_id: Uuid) -> Result<(), DomainError> {
    (comment.user_id == user_id).then_some(()).ok_or_else(|| {
        DomainError::forbidden("recording.not_comment_author")
            .with_message("só quem escreveu o comentário o altera ou apaga")
    })
}

pub fn too_many_chapters() -> DomainError {
    DomainError::precondition(
        "recording.too_many_chapters",
        format!("uma gravação tem no máximo {MAX_CHAPTERS} capítulos"),
    )
}

#[derive(Debug, Clone)]
pub struct Chapter {
    pub id: Uuid,
    pub recording_id: Uuid,
    pub t_ms: i64,
    pub title: String,
    /// `auto` | `manual`.
    pub source: String,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Comment {
    pub id: Uuid,
    pub recording_id: Uuid,
    pub t_ms: Option<i64>,
    pub body: String,
    pub user_id: Uuid,
    pub username: String,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
}

/// A chave de ordem dos comentários sem marca temporal: no fim.
pub const NO_TIMESTAMP_KEY: i64 = i64::MAX;

/// A posição de um comentário na lista: marca temporal, criação, id.
pub type CommentPosition = (i64, DateTime<Utc>, Uuid);

impl Comment {
    #[must_use]
    pub fn position(&self) -> CommentPosition {
        let key = self.t_ms.unwrap_or(NO_TIMESTAMP_KEY);
        (key, self.created_at, self.id)
    }
}

#[async_trait]
pub trait RecordingAccess: Send + Sync {
    /// `None` = não existe, ou `viewer` não a vê.
    async fn seen(&self, recording_id: Uuid, viewer: Uuid) -> Result<Option<Seen>, DomainError>;
}

#[async_trait]
pub trait ChapterRepository: Send + Sync {
    /// Por marca temporal e id, a seguir a `after`.
    async fn list(
        &self,
        recording_id: Uuid,
        after: Option<(i64, Uuid)>,
        limit: i64,
    ) -> Result<Vec<Chapter>, DomainError>;
    async fn find(&self, recording_id: Uuid, id: Uuid) -> Result<Option<Chapter>, DomainError>;
    /// `None` = a gravação já tem [`MAX_CHAPTERS`].
    async fn add(
        &self,
        recording_id: Uuid,
        t_ms: i64,
        title: &str,
        author: Uuid,
    ) -> Result<Option<Chapter>, DomainError>;
    /// `false` = não havia.
    async fn remove(&self, recording_id: Uuid, id: Uuid) -> Result<bool, DomainError>;
}

/// Os comentários apagados nunca saem daqui.
#[async_trait]
pub trait CommentRepository: Send + Sync {
    async fn list(
        &self,
        recording_id: Uuid,
        after: Option<CommentPosition>,
        limit: i64,
    ) -> Result<Vec<Comment>, DomainError>;
    async fn find(&self, recording_id: Uuid, id: Uuid) -> Result<Option<Comment>, DomainError>;
    async fn add(
        &self,
        recording_id: Uuid,
        t_ms: Option<i64>,
        body: &str,
        author: Uuid,
    ) -> Result<Uuid, DomainError>;
    /// O que vem ausente fica como está.
    async fn edit(
        &self,
        recording_id: Uuid,
        id: Uuid,
        body: Option<&str>,
        t_ms: Option<i64>,
    ) -> Result<(), DomainError>;
    /// `false` = já não havia.
    async fn remove(&self, recording_id: Uuid, id: Uuid) -> Result<bool, DomainError>;
}
