//! Contrato dos capítulos e dos comentários de uma gravação.

use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[schema(as = RecordingChapter)]
pub struct Chapter {
    pub id: Uuid,
    pub recording_id: Uuid,
    /// Milissegundos desde o início.
    pub t_ms: i64,
    pub title: String,
    /// `auto` (gerado do texto pelo LLM local) | `manual` (escrito à mão).
    /// Voltar a gerar apaga os `auto` e nunca toca nos `manual`.
    pub source: String,
    /// `null` num capítulo automático, ou de uma conta já apagada.
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = RecordingChapterPage)]
pub struct ChapterPage {
    pub items: Vec<Chapter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = RecordingChapterReq)]
pub struct CreateChapterReq {
    /// Milissegundos desde o início; `0..=duration_ms` (ou `0..=172800000`
    /// quando a duração não é conhecida).
    pub t_ms: i64,
    /// 1-200 caracteres, uma linha.
    pub title: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[schema(as = RecordingComment)]
pub struct Comment {
    pub id: Uuid,
    pub recording_id: Uuid,
    /// Milissegundos desde o início; `null` = sobre a gravação inteira.
    pub t_ms: Option<i64>,
    /// Já censurado pelo DLP.
    pub body: String,
    pub user_id: Uuid,
    pub username: String,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = RecordingCommentPage)]
pub struct CommentPage {
    pub items: Vec<Comment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = RecordingCommentReq)]
pub struct CreateCommentReq {
    /// 1-2000 caracteres. Passa pelo DLP antes de ser guardado.
    pub body: String,
    /// Milissegundos desde o início; omisso ou `null` = à gravação inteira.
    #[serde(default)]
    pub t_ms: Option<i64>,
}

#[derive(Deserialize, Default, utoipa::ToSchema)]
#[schema(as = RecordingCommentUpdateReq)]
pub struct UpdateCommentReq {
    pub body: Option<String>,
    /// Muda a marca temporal. Não se retira a marca por aqui.
    pub t_ms: Option<i64>,
}

/// `#[public]` quer dizer «sem permissão de organização»: decide a relação de
/// `user_id`, já autenticado, com a gravação. Quem não a vê recebe «não
/// encontrada».
#[facade(version = "v1")]
pub trait RecordingNotes {
    #[public]
    async fn chapters(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        page: PageRequest,
    ) -> Result<ChapterPage, DomainError>;
    #[public]
    async fn chapter(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        chapter_id: Uuid,
    ) -> Result<Chapter, DomainError>;
    /// Só quem gere a gravação.
    #[public]
    async fn create_chapter(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        request: CreateChapterReq,
    ) -> Result<Chapter, DomainError>;
    /// Só quem gere a gravação.
    #[public]
    async fn delete_chapter(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        chapter_id: Uuid,
    ) -> Result<(), DomainError>;
    #[public]
    async fn comments(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        page: PageRequest,
    ) -> Result<CommentPage, DomainError>;
    #[public]
    async fn comment(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        comment_id: Uuid,
    ) -> Result<Comment, DomainError>;
    #[public]
    async fn create_comment(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        request: CreateCommentReq,
    ) -> Result<Comment, DomainError>;
    /// Só o autor.
    #[public]
    async fn update_comment(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        comment_id: Uuid,
        request: UpdateCommentReq,
    ) -> Result<Comment, DomainError>;
    /// Só o autor. O comentário deixa de aparecer.
    #[public]
    async fn delete_comment(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        comment_id: Uuid,
    ) -> Result<(), DomainError>;
}
