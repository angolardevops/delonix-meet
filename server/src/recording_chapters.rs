//! Capítulos de uma gravação.
//!
//! Dois caminhos para a mesma tabela (`recording_chapters`, migração 0056):
//! - **automático** — o LLM local (`ai::generate`, Ollama in-cluster) lê os
//!   segmentos da transcrição e propõe capítulos; corre sozinho depois da
//!   transcrição (`auto_chapters_sweep`) ou a pedido
//!   (`POST …/chapters/generate`);
//! - **manual** — quem gere a gravação cria, edita e apaga.
//!
//! Gerar outra vez substitui só os automáticos: um capítulo escrito ou
//! corrigido à mão nunca é apagado por uma máquina.
//!
//! O ESTADO da última geração (a correr, bem sucedida, falhada e porquê) vive
//! em `recording_chapter_generations` (migração 0076) e lê-se em
//! `GET …/chapters/generation`. `recordings.chapters_generated_at` só diz que
//! houve uma geração BEM SUCEDIDA: uma resposta do modelo sem capítulos
//! utilizáveis fica `failed`, não apaga os automáticos que havia nem marca a
//! gravação como gerada.

use axum::{
    extract::{Path, State},
    Json,
};
use delonix_meet_application::recording_chapters::RecordingChaptersService;
pub(crate) use delonix_meet_domain::content::recording_chapters::{
    parse_llm_chapters, transcript_digest,
};
use delonix_meet_domain::content::recording_chapters::{
    ChapterWriter, GENERATE_TIMEOUT, PROMPT_BUDGET_CHARS,
};
use delonix_meet_facade::recording_chapters::RecordingChapters;
pub use delonix_meet_facade::recording_chapters::{
    ChapterEntry, ChapterGeneration, PatchChapterReq,
};
use delonix_meet_store::content::{
    recording_chapters::{PgChapterQueue, PgGenerations},
    recording_notes::PgChapters,
    recording_reader::PgReader,
};
use std::sync::Arc;
use uuid::Uuid;

use crate::{auth::AuthUser, error::ApiError, recordings::Gate, AppState};

struct LocalLlm<'a>(&'a AppState);

#[async_trait::async_trait]
impl ChapterWriter for LocalLlm<'_> {
    fn is_available(&self) -> bool {
        self.0.config.ollama_url.is_some()
    }

    async fn answer(&self, prompt: String) -> Option<String> {
        // A janela PEDIDA ao modelo sai do orçamento do prompt. Sem a pedir, o
        // Ollama cortava o INÍCIO em silêncio — e o primeiro capítulo TEM de
        // começar em 00:00:00, exactamente o que se perdia.
        let limits = crate::ai::LlmLimits {
            timeout: GENERATE_TIMEOUT,
            num_ctx: Some(crate::ai::num_ctx_para(PROMPT_BUDGET_CHARS)),
        };
        let model = &self.0.config.ollama_model_summary;
        crate::ai::generate(self.0, model, prompt, limits).await
    }
}

fn service(
    state: &AppState,
) -> RecordingChaptersService<Gate<'_>, PgChapters, PgGenerations, PgReader, LocalLlm<'_>> {
    RecordingChaptersService {
        access: Gate(state),
        chapters: PgChapters::new(state.db.clone()),
        generations: PgGenerations(state.db.clone()),
        transcripts: PgReader(state.db.clone()),
        writer: LocalLlm(state),
    }
}

/// `PATCH /api/recordings/{id}/chapters/{chapter_id}` — corrigir um capítulo
/// torna-o manual (a próxima geração automática já não lhe toca). Um corpo
/// sem `t_ms` nem `title` não corrige nada e deixa a origem como está.
#[utoipa::path(
    patch, path = "/api/recordings/{recording_id}/chapters/{chapter_id}", operation_id = "update_recording_chapter", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação."), ("chapter_id" = Uuid, Path, description = "Capítulo.")),
    request_body = PatchChapterReq,
    responses(
        (status = 200, body = serde_json::Value, description = "O capítulo: `{id, recording_id, t_ms, title, source, ...}`. Corrigir um capítulo torna-o manual."),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "Já existe um capítulo nesse instante."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn patch(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, chapter_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<PatchChapterReq>,
) -> Result<Json<ChapterEntry>, ApiError> {
    let service = service(&state);
    Ok(Json(
        service.correct(auth.user_id, id, chapter_id, req).await?,
    ))
}

// ---------- geração automática ----------

/// `GET /api/recordings/{id}/chapters/generation` — o estado da última
/// geração de capítulos. Só quem gere a gravação.
#[utoipa::path(
    get, path = "/api/recordings/{recording_id}/chapters/generation", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação.")),
    responses(
        (status = 200, body = ChapterGeneration),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn generation(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<ChapterGeneration>, ApiError> {
    Ok(Json(service(&state).generation(auth.user_id, id).await?))
}

/// `POST /api/recordings/{id}/chapters/generate` — gera (ou volta a gerar) os
/// capítulos automáticos e devolve a lista completa.
///
/// Síncrono com tecto de 300 s: é o LLM local, e o resultado é o que o ecrã
/// mostra a seguir. Sem transcrição, ou com outra geração a decorrer → `409`;
/// sem LLM, ou com uma resposta sem capítulos utilizáveis → `503`. O estado da
/// última geração lê-se em `GET …/chapters/generation`.
#[utoipa::path(
    post, path = "/api/recordings/{recording_id}/chapters/generate", operation_id = "generate_recording_chapters", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação.")),
    responses(
        (status = 200, body = Vec<serde_json::Value>, description = "Os capítulos depois de gerar; os manuais nunca se apagam."),
        (status = 409, body = crate::openapi::ErrorBody, description = "Sem transcrição, ou já há uma geração a decorrer."),
        (status = 503, body = crate::openapi::ErrorBody, description = "IA local indisponível, ou resposta do modelo sem capítulos utilizáveis."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn generate(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<ChapterEntry>>, ApiError> {
    Ok(Json(service(&state).generate(auth.user_id, id).await?))
}

/// Uma volta da fila dos capítulos automáticos.
pub async fn auto_chapters_sweep(state: &Arc<AppState>) {
    let queue = PgChapterQueue(state.db.clone());
    if let Err(e) = service(state).sweep(&queue).await {
        tracing::warn!(error = %e.message, "auto chapters: reivindicação falhou");
    }
}

/// Documentação OpenAPI da edição e geração de capítulos (`openapi.rs` junta-a).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(patch, generate, generation),
    components(schemas(PatchChapterReq, ChapterGeneration))
)]
pub struct ApiDoc;
