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
    ChapterWriter, Outcome, GENERATE_TIMEOUT, PROMPT_BUDGET_CHARS,
};
use delonix_meet_facade::recording_chapters::RecordingChapters;
pub use delonix_meet_facade::recording_chapters::{
    ChapterEntry, ChapterGeneration, PatchChapterReq,
};
use delonix_meet_store::content::{
    recording_chapters::PgGenerations, recording_notes::PgChapters, recording_reader::PgReader,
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
    patch, path = "/api/recordings/{recording_id}/chapters/{chapter_id}", tag = "recordings",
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
    post, path = "/api/recordings/{recording_id}/chapters/generate", tag = "recordings",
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

/// Varredura: capítulos automáticos para as gravações transcritas que ainda
/// não os têm. Poucas por volta — é o mesmo LLM que resume as actas.
/// A fila dos capítulos automáticos, declarada uma vez.
///
/// O `NOT EXISTS` é a defesa que já existia: uma resposta inutilizável do modelo
/// (`ai.bad_response`) não se repete sozinha a cada volta — a gravação ficava à
/// frente da fila para sempre. Volta-se a pedir à mão.
///
/// O que é NOVO é o tecto e a espera: o braço de erro e o `ai.timeout` não
/// contavam nada, e uma gravação que estourasse o prazo do modelo era repetida
/// a cada 5 min **para sempre**, a ocupar 1 das 2 vagas por volta.
///
/// `tenant_column: None`: a selecção é por `transcribed_at` e o lote é de dois;
/// a justiça entre organizações aqui seria sobre a org da SALA, que exigiria
/// uma junção — fica anotado como o que falta se isto algum dia saturar.
const FILA: delonix_meet_core::jobs::Queue = delonix_meet_core::jobs::Queue {
    name: "auto_chapters",
    table: "recordings",
    id_column: "id",
    ready_when: "transcribed_at IS NOT NULL AND transcript_error IS NULL \
                 AND chapters_generated_at IS NULL AND status = 'ready' \
                 AND jsonb_array_length(transcript_segments) > 0 \
                 AND chapters_attempts < {max_attempts} \
                 AND (chapters_next_attempt_at IS NULL OR chapters_next_attempt_at <= now()) \
                 AND NOT EXISTS (SELECT 1 FROM recording_chapter_generations g \
                                  WHERE g.recording_id = recordings.id \
                                    AND g.status = 'failed' AND g.error_code = 'ai.bad_response')",
    claim_set: "chapters_attempts = chapters_attempts + 1, chapters_next_attempt_at = NULL",
    returning: "id",
    order_by: "transcribed_at",
    tenant_column: None,
    batch: 2,
};

/// Três tentativas, 5 e 20 minutos entre elas.
///
/// Mais longo do que o das exportações porque ninguém está à espera disto: os
/// capítulos são uma comodidade que aparece depois da transcrição, e um modelo
/// local que estourou o prazo tem mais chance de responder daqui a vinte
/// minutos do que daqui a trinta segundos.
const POLITICA: delonix_meet_core::jobs::Retry = delonix_meet_core::jobs::Retry {
    max_attempts: 3,
    delays: &[300, 1200],
    jitter: 0.2,
};

/// Uma gravação reivindicada para gerar capítulos.
#[derive(sqlx::FromRow)]
struct Reivindicada {
    id: Uuid,
}

pub async fn auto_chapters_sweep(state: &Arc<AppState>) {
    if state.config.ollama_url.is_none() {
        return;
    }
    let pending: Vec<Reivindicada> = match crate::jobs::claim(
        state,
        &crate::jobs::Worker {
            queue: FILA,
            retry: POLITICA,
            lease: None,
        },
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "auto chapters: reivindicação falhou");
            return;
        }
    };
    for Reivindicada { id } in pending {
        match service(state).run(id, None).await {
            Ok(Outcome::Generated(n)) => {
                tracing::info!(recording = %id, chapters = n, "capítulos automáticos gerados")
            }
            Ok(Outcome::LlmUnavailable) => {
                // O LLM em baixo NÃO é culpa desta gravação. A reivindicação já
                // contou a tentativa, por isso devolve-se: sem isto, uma avaria
                // do Ollama queimava as três tentativas de todas as gravações
                // em fila, e elas nunca mais teriam capítulos — exactamente o
                // tipo de dano que este trabalho existe para evitar.
                devolve_tentativa(state, id).await;
                tracing::warn!(recording = %id, "capítulos: LLM sem resposta — fica para a próxima volta");
                return;
            }
            Ok(Outcome::BadResponse) => {
                // Pílula envenenada: o `NOT EXISTS` da fila já a exclui para
                // sempre. A tentativa fica gasta, que é o correcto.
                tracing::warn!(recording = %id, "capítulos: resposta do modelo sem capítulos utilizáveis")
            }
            Ok(Outcome::NoTranscript | Outcome::AlreadyRunning) => {
                // Nada foi tentado: a tentativa volta.
                devolve_tentativa(state, id).await;
            }
            Err(e) => {
                tracing::warn!(recording = %id, error = %e.message, "capítulos: falhou");
                adia(state, id).await;
            }
        }
    }
}

/// Devolve a tentativa que a reivindicação contou, quando a falha não é desta
/// gravação (o LLM em baixo, nada que transcrever, outra geração já a correr).
async fn devolve_tentativa(state: &AppState, id: Uuid) {
    let _ = sqlx::query(
        "UPDATE recordings SET chapters_attempts = GREATEST(chapters_attempts - 1, 0)
          WHERE id = $1",
    )
    .bind(id)
    .execute(&state.db)
    .await;
}

/// Adia a próxima tentativa pelo backoff da política, com espalhamento.
///
/// Sem isto, um erro repetia-se a cada volta de 5 min para sempre — a gravação
/// ocupava 1 das 2 vagas e atrasava as que vinham atrás.
async fn adia(state: &AppState, id: Uuid) {
    let tentativas: i32 =
        sqlx::query_scalar("SELECT chapters_attempts FROM recordings WHERE id = $1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten()
            .unwrap_or(POLITICA.max_attempts);
    let Some(espera) = POLITICA.delay_after(tentativas) else {
        // Tentativas esgotadas: o `ready_when` da fila já não a selecciona.
        return;
    };
    let (lo, hi) = POLITICA.jitter_range();
    // Os `::float8` são obrigatórios: sem eles o Postgres não infere o tipo dos
    // parâmetros dentro da aritmética do `random()` e a instrução falha.
    let r = sqlx::query(
        "UPDATE recordings
            SET chapters_next_attempt_at = now() + make_interval(
                    secs => $2::float8 * ($3::float8 + random() * $4::float8))
          WHERE id = $1",
    )
    .bind(id)
    .bind(espera.as_secs() as f64)
    .bind(lo)
    .bind(hi - lo)
    .execute(&state.db)
    .await;
    match r {
        Ok(_) => {
            tracing::info!(recording = %id, tentativas, espera_s = espera.as_secs(), "capítulos: adiada")
        }
        // Não se cala: sem o adiamento, isto volta a cada 5 minutos.
        Err(e) => tracing::error!(recording = %id, error = %e, "capítulos: o adiamento falhou"),
    }
}

/// Documentação OpenAPI da edição e geração de capítulos (`openapi.rs` junta-a).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(patch, generate, generation),
    components(schemas(PatchChapterReq, ChapterGeneration))
)]
pub struct ApiDoc;
