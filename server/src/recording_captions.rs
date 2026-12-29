//! Legendas por língua, servidas ao leitor como WebVTT (`<track>`).
//!
//! Três origens para a mesma tabela (`recording_captions`, migração 0055):
//! - `upload` — um VTT enviado por quem gere a gravação (validado);
//! - `transcript` — construído dos segmentos da transcrição, na língua dela;
//! - `translation` — cada segmento traduzido pelo LLM local (`ai::translate`),
//!   em segundo plano, com progresso.
//!
//! Quem só vê a gravação vê só as legendas PUBLICADAS; rascunhos, falhadas e
//! as que estão a ser geradas são de quem gere.

use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::IntoResponse,
    Json,
};
use delonix_meet_application::recording_captions::{
    translate, RecordingCaptionsService, Translation, TranslationWork,
};
use delonix_meet_core::DomainError;
pub use delonix_meet_domain::content::recording_captions::{
    cues_to_vtt, parse_vtt, Cue, MAX_VTT_BYTES,
};
use delonix_meet_domain::content::recording_captions::{Speech, SpeechSource, Translator};
use delonix_meet_facade::recording_captions::RecordingCaptions;
pub use delonix_meet_facade::recording_captions::{
    CaptionFull, CaptionMeta, GenerateCaptionReq, PatchCaptionReq, PutCaptionReq,
};
use delonix_meet_store::content::recording_captions::PgCaptions;
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    auth::AuthUser, error::ApiError, recording_meta::load_transcript, recordings::Gate, AppState,
};

/// A transcrição guardada, com tempos.
struct StoredSpeech<'a>(&'a AppState);

#[async_trait::async_trait]
impl SpeechSource for StoredSpeech<'_> {
    async fn speech(&self, recording_id: Uuid) -> Result<Speech, DomainError> {
        let found = load_transcript(self.0, recording_id).await;
        let found = found.map_err(crate::sessions::to_domain)?;
        let spoken = found.segments.into_iter();
        Ok(Speech {
            language: found.language,
            cues: spoken
                .map(|s| Cue::spoken(s.start_ms, s.end_ms, s.text))
                .collect(),
        })
    }
}

struct LocalLlm<'a>(&'a AppState);

#[async_trait::async_trait]
impl Translator for LocalLlm<'_> {
    fn is_available(&self) -> bool {
        self.0.config.ollama_url.is_some()
    }

    fn targets(&self) -> &'static [&'static str] {
        crate::ai::TRANSLATE_TARGETS
    }

    async fn translate(&self, text: &str, target: &str) -> Option<String> {
        crate::ai::translate(self.0, text, target).await
    }
}

fn service(
    state: &AppState,
) -> RecordingCaptionsService<Gate<'_>, PgCaptions, StoredSpeech<'_>, LocalLlm<'_>> {
    RecordingCaptionsService {
        access: Gate(state),
        captions: PgCaptions(state.db.clone()),
        speech: StoredSpeech(state),
        translator: LocalLlm(state),
    }
}

// ---------- rotas ----------

/// `GET /api/recordings/{id}/captions`.
#[utoipa::path(
    get, path = "/api/recordings/{recording_id}/captions", operation_id = "list_recording_captions", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação.")),
    responses(
        (status = 200, body = Vec<CaptionMeta>),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<CaptionMeta>>, ApiError> {
    Ok(Json(service(&state).all(auth.user_id, id).await?))
}

/// `GET /api/recordings/{id}/captions/{lang}` — metadados e o VTT.
#[utoipa::path(
    get, path = "/api/recordings/{recording_id}/captions/{lang}", operation_id = "get_recording_captions", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação."), ("lang" = String, Path, description = "Língua BCP-47 (ex.: pt, en).")),
    responses(
        (status = 200, body = CaptionFull),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, lang)): Path<(Uuid, String)>,
) -> Result<Json<CaptionFull>, ApiError> {
    Ok(Json(service(&state).one(auth.user_id, id, &lang).await?))
}

/// `GET /api/recordings/{id}/captions/{lang}/vtt` — `text/vtt` para o `<track>`.
#[utoipa::path(
    get, path = "/api/recordings/{recording_id}/captions/{lang}/vtt", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação."), ("lang" = String, Path, description = "Língua BCP-47 (ex.: pt, en).")),
    responses(
        (status = 200, body = String, content_type = "text/vtt", description = "A legenda em WebVTT."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn vtt(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, lang)): Path<(Uuid, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let vtt = service(&state).content(auth.user_id, id, &lang).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/vtt; charset=utf-8"),
            (header::CACHE_CONTROL, "private, no-cache"),
        ],
        vtt,
    ))
}

/// `PUT /api/recordings/{id}/captions/{lang}` — envia (ou substitui) um VTT.
#[utoipa::path(
    put, path = "/api/recordings/{recording_id}/captions/{lang}", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação."), ("lang" = String, Path, description = "Língua BCP-47 (ex.: pt, en).")),
    request_body = PutCaptionReq,
    responses(
        (status = 200, body = CaptionMeta),
        (status = 400, body = crate::openapi::ErrorBody, description = "VTT inválido ou grande demais."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn put(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, lang)): Path<(Uuid, String)>,
    Json(req): Json<PutCaptionReq>,
) -> Result<Json<CaptionMeta>, ApiError> {
    let service = service(&state);
    Ok(Json(service.put(auth.user_id, id, &lang, req).await?))
}

/// `PATCH /api/recordings/{id}/captions/{lang}` — publicar ou despublicar.
#[utoipa::path(
    patch, path = "/api/recordings/{recording_id}/captions/{lang}", operation_id = "update_recording_captions", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação."), ("lang" = String, Path, description = "Língua BCP-47 (ex.: pt, en).")),
    request_body = PatchCaptionReq,
    responses(
        (status = 200, body = CaptionMeta),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn patch(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, lang)): Path<(Uuid, String)>,
    Json(req): Json<PatchCaptionReq>,
) -> Result<Json<CaptionMeta>, ApiError> {
    let service = service(&state);
    Ok(Json(service.publish(auth.user_id, id, &lang, req).await?))
}

/// `DELETE /api/recordings/{id}/captions/{lang}`.
#[utoipa::path(
    delete, path = "/api/recordings/{recording_id}/captions/{lang}", operation_id = "delete_recording_captions", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação."), ("lang" = String, Path, description = "Língua BCP-47 (ex.: pt, en).")),
    responses(
        (status = 204, description = "Legenda apagada."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, lang)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiError> {
    service(&state).delete(auth.user_id, id, &lang).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/recordings/{id}/captions/generate`.
///
/// - Na língua da transcrição: constrói o VTT dos segmentos já — `201` + rascunho.
/// - Noutra língua: tradução segmento a segmento pelo LLM local, em segundo
///   plano — `202` + a legenda em `generating`; o progresso lê-se em
///   `GET …/captions/{lang}`.
#[utoipa::path(
    post, path = "/api/recordings/{recording_id}/captions/generate", operation_id = "generate_recording_captions", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação.")),
    request_body = GenerateCaptionReq,
    responses(
        (status = 201, body = CaptionMeta, description = "Na língua da transcrição: rascunho construído dos segmentos."),
        (status = 202, body = CaptionMeta, description = "Noutra língua: tradução em segundo plano; o progresso lê-se na legenda."),
        (status = 409, body = crate::openapi::ErrorBody, description = "Sem transcrição com tempos, ou uma geração já a decorrer."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn generate(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<GenerateCaptionReq>,
) -> Result<impl IntoResponse, ApiError> {
    let made = service(&state).generate(auth.user_id, id, req).await?;
    let location = format!("/api/recordings/{id}/captions/{}", made.caption.lang);
    let status = match made.work {
        Some(work) => {
            spawn_translation(state.clone(), work);
            StatusCode::ACCEPTED
        }
        None => StatusCode::CREATED,
    };
    Ok((status, [(header::LOCATION, location)], Json(made.caption)))
}

fn spawn_translation(state: Arc<AppState>, work: TranslationWork) {
    tokio::spawn(async move {
        let (rec, lang, cues) = (work.recording_id, work.lang.clone(), work.cues.len());
        let captions = PgCaptions(state.db.clone());
        match translate(&captions, &LocalLlm(&state), work).await {
            Ok(Translation::Done) => {
                tracing::info!(recording = %rec, %lang, cues, "legendas traduzidas")
            }
            Ok(Translation::FailedAt { segment }) => {
                tracing::warn!(recording = %rec, %lang, segment, "tradução de legendas falhou")
            }
            Err(e) => {
                tracing::error!(recording = %rec, %lang, error = %e.message, "legendas: não gravou")
            }
        }
    });
}

/// Documentação OpenAPI das legendas (`openapi.rs` junta-a).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(list, get, vtt, put, patch, delete, generate),
    components(schemas(
        CaptionMeta,
        CaptionFull,
        PutCaptionReq,
        PatchCaptionReq,
        GenerateCaptionReq
    ))
)]
pub struct ApiDoc;
