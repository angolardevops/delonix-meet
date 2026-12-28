//! O que o leitor de gravações mostra à volta do vídeo: descrição e
//! etiquetas, publicação, miniatura, visualizações, participantes,
//! transcrição com tempos e comentários com marca temporal.
//!
//! Todo o acesso passa por `recordings::access`: quem não vê a gravação
//! recebe `404` (não se confirma a outra organização que o id existe); quem vê
//! mas não gere recebe `403` ao tentar escrever.
//!
//! Capítulos: `recording_chapters.rs`. Legendas: `recording_captions.rs`.

use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    Json,
};
use delonix_meet_application::recording_reader::RecordingReaderService;
use delonix_meet_domain::content::recording_reader::{ReaderRepository, Thumbnails};
pub(crate) use delonix_meet_domain::content::recording_reader::{
    Segment as StoredSegment, Transcript as StoredTranscript,
};
use delonix_meet_facade::recording_reader::{PageWanted, RecordingReader};
pub use delonix_meet_facade::recording_reader::{
    Participant, ParticipantPage, PublishReq, Segment, Transcript,
};
use delonix_meet_store::content::{recording_library::PgShelf, recording_reader::PgReader};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    recordings::{shelf, Gate, RecordingItem},
    seiva_ports::AuditTrail,
    AppState,
};

#[derive(Deserialize, Default)]
pub struct PageQuery {
    #[serde(default)]
    pub page_size: Option<i64>,
    #[serde(default)]
    pub page_token: Option<String>,
}

impl From<PageQuery> for PageWanted {
    fn from(q: PageQuery) -> Self {
        Self {
            page_size: q.page_size,
            page_token: q.page_token,
        }
    }
}

// ---------- descrição e etiquetas ----------

pub const MAX_TAGS: usize = 20;
pub const MAX_TAG_CHARS: usize = 40;

/// Normaliza etiquetas: sem `#`, minúsculas, sem espaços nas pontas, sem
/// repetidas. Recusa em vez de cortar em silêncio.
pub(crate) fn normalize_tags(raw: &[String]) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = Vec::new();
    for t in raw {
        let t = t.trim().trim_start_matches('#').trim().to_lowercase();
        if t.is_empty() {
            continue;
        }
        if t.chars().count() > MAX_TAG_CHARS {
            return Err(ApiError::BadRequest(format!(
                "cada etiqueta tem no máximo {MAX_TAG_CHARS} caracteres"
            )));
        }
        if t.chars().any(|c| c.is_control() || c == ',') {
            return Err(ApiError::BadRequest(
                "etiqueta com caracteres inválidos".into(),
            ));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    if out.len() > MAX_TAGS {
        return Err(ApiError::BadRequest(format!(
            "no máximo {MAX_TAGS} etiquetas"
        )));
    }
    Ok(out)
}

// ---------- publicação ----------

/// `POST /api/recordings/{id}/publish` — publica para a organização do autor.
#[utoipa::path(
    post, path = "/api/recordings/{recording_id}/publish", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação.")),
    request_body = PublishReq,
    responses(
        (status = 200, body = crate::recordings::RecordingItem),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "A gravação não tem ficheiro. `recording.processing`: o servidor ainda a está a compor. `recording.no_file`: falhou."),
    )
)]
pub async fn publish(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<PublishReq>,
) -> Result<Json<RecordingItem>, ApiError> {
    let service = service(&state);
    Ok(Json(service.publish(auth.user_id, id, req).await?))
}

/// `POST /api/recordings/{id}/unpublish` — volta a privada.
#[utoipa::path(
    post, path = "/api/recordings/{recording_id}/unpublish", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação.")),
    responses(
        (status = 200, body = crate::recordings::RecordingItem),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn unpublish(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<RecordingItem>, ApiError> {
    Ok(Json(service(&state).unpublish(auth.user_id, id).await?))
}

// ---------- miniatura e visualizações ----------

/// `GET /api/recordings/{id}/thumbnail` — JPEG gerado pelo servidor.
#[utoipa::path(
    get, path = "/api/recordings/{recording_id}/thumbnail", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação.")),
    responses(
        (status = 200, body = Vec<u8>, content_type = "image/jpeg", description = "Miniatura JPEG gerada pelo servidor."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn thumbnail(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let image = service(&state).thumbnail(auth.user_id, id).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "private, max-age=300"),
        ],
        image,
    ))
}

/// `POST /api/recordings/{id}/views` — regista uma visualização (uma por
/// pessoa por dia; repetir no mesmo dia não conta duas vezes).
#[utoipa::path(
    post, path = "/api/recordings/{recording_id}/views", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação.")),
    responses(
        (status = 204, description = "Visualização registada (no máximo uma por pessoa e período)."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "A gravação não tem ficheiro. `recording.processing`: o servidor ainda a está a compor. `recording.no_file`: falhou."),
    )
)]
pub async fn record_view(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    service(&state).count_view(auth.user_id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- participantes ----------

/// `GET /api/recordings/{id}/participants` — quem esteve na sala da gravação.
#[utoipa::path(
    get, path = "/api/recordings/{recording_id}/participants", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação."), ("page_size" = Option<u32>, Query, description = "Itens por página."), ("page_token" = Option<String>, Query, description = "Cursor da página seguinte.")),
    responses(
        (status = 200, body = ParticipantPage, description = "Por ordem de entrada (`joined_at`, `user_id`)."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "`recording.participants_forbidden`: chega à gravação por estar PUBLICADA, mas não participou — publicar dá reprodução, não a lista de presentes."),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn recording_participants(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<PageQuery>,
) -> Result<Json<ParticipantPage>, ApiError> {
    let service = service(&state);
    let page = service.participants(auth.user_id, id, q.into()).await?;
    Ok(Json(page))
}

/// `GET /api/rooms/{code}/participants` — só para quem esteve na sala.
#[utoipa::path(
    get, path = "/api/rooms/{room_code}/participants", tag = "rooms",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala."), ("page_size" = Option<u32>, Query, description = "Itens por página."), ("page_token" = Option<String>, Query, description = "Cursor da página seguinte.")),
    responses(
        (status = 200, body = ParticipantPage, description = "Por ordem de entrada (`joined_at`, `user_id`)."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn room_participants(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(code): Path<String>,
    Query(q): Query<PageQuery>,
) -> Result<Json<ParticipantPage>, ApiError> {
    let service = service(&state);
    let page = service
        .room_participants(auth.user_id, &code, q.into())
        .await?;
    Ok(Json(page))
}

// ---------- transcrição ----------

/// A transcrição guardada. **Não autoriza nada**: é de quem chama.
pub(crate) async fn load_transcript(
    state: &AppState,
    id: Uuid,
) -> Result<StoredTranscript, ApiError> {
    let found = PgReader(state.db.clone()).transcript(id).await?;
    found.ok_or(ApiError::NotFound)
}

/// As miniaturas vivem ao lado dos ficheiros das gravações.
struct ThumbnailFiles<'a>(&'a AppState);

#[async_trait::async_trait]
impl Thumbnails for ThumbnailFiles<'_> {
    async fn read(&self, recording_id: Uuid) -> Option<Vec<u8>> {
        let dir = &self.0.config.recordings_dir;
        let path = crate::media_probe::thumbnail_path(dir, recording_id);
        tokio::fs::read(path).await.ok()
    }
}

fn service(
    state: &AppState,
) -> RecordingReaderService<PgShelf, Gate<'_>, PgReader, ThumbnailFiles<'_>, AuditTrail> {
    RecordingReaderService {
        shelf: shelf(state),
        gate: Gate(state),
        repository: PgReader(state.db.clone()),
        thumbnails: ThumbnailFiles(state),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// `GET /api/recordings/{id}/transcript` — texto e segmentos com tempos.
#[utoipa::path(
    get, path = "/api/recordings/{recording_id}/transcript", tag = "recordings",
    security(("session" = [])),
    params(("recording_id" = Uuid, Path, description = "Gravação.")),
    responses(
        (status = 200, body = Transcript),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "`recording.transcript_forbidden`: chega à gravação por estar PUBLICADA, mas não participou — publicar dá reprodução, não a transcrição."),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn transcript(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Transcript>, ApiError> {
    Ok(Json(service(&state).transcript(auth.user_id, id).await?))
}

/// Valida o instante de um comentário/capítulo contra a duração medida.
pub(crate) fn check_t_ms(t_ms: i64, duration_ms: Option<i64>) -> Result<(), ApiError> {
    if t_ms < 0 {
        return Err(ApiError::BadRequest("t_ms must be >= 0".into()));
    }
    if let Some(d) = duration_ms {
        if t_ms > d {
            return Err(ApiError::BadRequest(format!(
                "t_ms ({t_ms}) passa do fim da gravação ({d} ms)"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etiquetas_normalizadas_e_limites_recusados() {
        let t =
            normalize_tags(&["#Aula".into(), " aula ".into(), "".into(), "Redes".into()]).unwrap();
        assert_eq!(t, vec!["aula".to_string(), "redes".to_string()]);
        assert!(normalize_tags(&["x".repeat(41)]).is_err());
        let muitas: Vec<String> = (0..21).map(|i| format!("t{i}")).collect();
        assert!(normalize_tags(&muitas).is_err());
        assert!(normalize_tags(&["a,b".into()]).is_err());
    }

    #[test]
    fn instante_depois_do_fim_e_recusado() {
        assert!(check_t_ms(1000, Some(2000)).is_ok());
        assert!(check_t_ms(3000, Some(2000)).is_err());
        assert!(check_t_ms(-1, None).is_err());
        assert!(check_t_ms(99_999_999, None).is_ok());
    }
}

/// Documentação OpenAPI do leitor de gravações (`openapi.rs` junta-a).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        publish,
        unpublish,
        thumbnail,
        record_view,
        recording_participants,
        room_participants,
        transcript
    ),
    components(schemas(PublishReq, Participant, ParticipantPage, Segment, Transcript))
)]
pub struct ApiDoc;
