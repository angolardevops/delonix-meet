//! Contrato da correcção e da geração dos capítulos de uma gravação.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize)]
/// Um capítulo, sem quem o criou: a forma destas duas rotas.
pub struct ChapterEntry {
    pub id: Uuid,
    pub recording_id: Uuid,
    pub t_ms: i64,
    pub title: String,
    /// `auto` | `manual`.
    pub source: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PatchChapterReq {
    #[serde(default)]
    pub t_ms: Option<i64>,
    #[serde(default)]
    pub title: Option<String>,
}

/// O estado da última geração de capítulos de uma gravação.
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[schema(as = RecordingChapterGeneration)]
pub struct ChapterGeneration {
    pub recording_id: Uuid,
    /// `idle` (nunca pedida) | `running` | `succeeded` | `failed`.
    pub status: String,
    /// Só com `failed`: `ai.unavailable`, `ai.bad_response`, `ai.interrupted`
    /// ou `internal`.
    pub error_code: Option<String>,
    pub error: Option<String>,
    /// Capítulos automáticos gravados. Só com `succeeded`.
    pub chapter_count: Option<i32>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// `#[public]` quer dizer «sem permissão de organização»: o que decide é a
/// relação de `user_id`, já autenticado, com a gravação. Só quem a gere.
#[facade(version = "v1")]
pub trait RecordingChapters {
    /// Corrigir um capítulo torna-o manual: a próxima geração já não lhe toca.
    #[public]
    async fn correct(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        chapter_id: Uuid,
        change: PatchChapterReq,
    ) -> Result<ChapterEntry, DomainError>;

    /// Gera, ou volta a gerar, e devolve a lista completa.
    #[public]
    async fn generate(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
    ) -> Result<Vec<ChapterEntry>, DomainError>;

    /// Como ficou a última geração.
    #[public]
    async fn generation(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
    ) -> Result<ChapterGeneration, DomainError>;
}
