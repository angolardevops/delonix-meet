//! Biblioteca de quadros brancos: guardados como PNG por organização.
//!
//! Isolamento multi-tenant: um quadro pertence a uma organização e só é
//! listado/acedido por membros dessa org (via [`crate::org::orgs_of_user`]).
//! Partilha só-leitura por link público com token (`share_token`).
//!
//! **URL assinado (G11).** `POST /api/whiteboards/{id}/signed-url` devolve um
//! `/png?exp=…&sig=…` de no máximo 15 minutos, para um `<img>` o carregar sem
//! sessão. Só o emite quem já pode ver o quadro; as regras estão em
//! `delonix_meet_domain::content::whiteboard`.

use axum::{
    extract::{Path, Query, State},
    http::header,
    response::IntoResponse,
    Json,
};
use delonix_meet_application::whiteboard_library::WhiteboardService;
use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::content::{whiteboard as rules, whiteboard_library::Standing};
use delonix_meet_facade::whiteboard_library::Whiteboards;
pub use delonix_meet_facade::whiteboard_library::{SaveReq, ShareReq, SignedUrl, WhiteboardMeta};
use delonix_meet_store::content::whiteboard_library::PgWhiteboards;
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

use crate::{auth::AuthUser, error::ApiError, AppState};

/// Imagem PNG em bruto (só para o spec).
#[derive(utoipa::ToSchema)]
#[schema(value_type = String, format = Binary)]
#[allow(dead_code)]
pub struct PngBytes(Vec<u8>);

/// Documentação OpenAPI das rotas deste módulo (`openapi.rs` junta-as).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(list, get_one, save, delete, png, signed_url, set_share, shared_png),
    components(schemas(WhiteboardMeta, SaveReq, ShareReq, SignedUrl))
)]
pub struct ApiDoc;

/// Guarda um quadro na biblioteca da organização do utilizador (a primeira,
/// se tiver várias). PNG até 8 MiB, validado pela assinatura.
#[utoipa::path(
    post, path = "/api/whiteboards", operation_id = "save_whiteboard", tag = "whiteboards",
    security(("session" = [])),
    request_body = SaveReq,
    responses(
        (status = 200, body = WhiteboardMeta),
        (status = 400, description = "Utilizador sem organização, base64 inválido, acima de 8 MiB, ou não é PNG.", body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 413, description = "Corpo acima do limite do router (texto simples)."),
    )
)]
pub async fn save(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<SaveReq>,
) -> Result<Json<WhiteboardMeta>, ApiError> {
    Ok(Json(service(&state).save(auth.user_id, req).await?))
}

/// Lista os quadros das organizações a que o utilizador pertence (máx. 200,
/// mais recentes primeiro).
#[utoipa::path(
    get, path = "/api/whiteboards", operation_id = "list_whiteboards", tag = "whiteboards",
    security(("session" = [])),
    params(crate::search::SearchParams),
    responses(
        (status = 200, body = Vec<WhiteboardMeta>, description = "Sem parâmetros: até 200, mais recentes primeiro. Com parâmetros de pesquisa: a página do ADR-0007."),
        (status = 400, description = "Códigos `search.*` e `page.invalid_token`.", body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(params): Query<crate::search::SearchParams>,
) -> Result<axum::response::Response, ApiError> {
    if params.is_search() {
        let page = crate::search::list_whiteboards(&state, auth.user_id, &params).await?;
        return Ok(Json(page).into_response());
    }
    Ok(Json(service(&state).all(auth.user_id).await?).into_response())
}

/// Metadados de um quadro (sem a imagem).
#[utoipa::path(
    get, path = "/api/whiteboards/{whiteboard_id}", operation_id = "get_whiteboard", tag = "whiteboards",
    security(("session" = [])),
    params(("whiteboard_id" = Uuid, Path)),
    responses(
        (status = 200, body = WhiteboardMeta),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe, ou é de uma organização de que não és membro"),
    )
)]
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<WhiteboardMeta>, ApiError> {
    Ok(Json(service(&state).one(auth.user_id, id).await?))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PngQuery {
    /// Prazo (segundos Unix) de um URL assinado. Só com `sig`.
    pub exp: Option<String>,
    /// Assinatura de um URL assinado (ver `POST /api/whiteboards/{id}/signed-url`).
    pub sig: Option<String>,
}

/// `org.rs` continua a decidir quem pertence e quem administra.
struct OrgStanding<'a>(&'a AppState);

#[async_trait::async_trait]
impl Standing for OrgStanding<'_> {
    async fn orgs_of(&self, user_id: Uuid) -> Result<Vec<Uuid>, DomainError> {
        Ok(crate::org::orgs_of_user(self.0, user_id).await)
    }

    async fn role_in(&self, org_id: Uuid, user_id: Uuid) -> Result<Option<String>, DomainError> {
        let role = crate::org::role_in_org(self.0, org_id, user_id).await;
        role.map_err(crate::sessions::to_domain)
    }

    async fn administers(&self, org_id: Uuid, user_id: Uuid) -> Result<bool, DomainError> {
        let allowed = crate::org::require_admin_pub(self.0, org_id, user_id).await;
        Ok(allowed.is_ok())
    }
}

fn service(state: &AppState) -> WhiteboardService<PgWhiteboards, OrgStanding<'_>> {
    WhiteboardService {
        boards: PgWhiteboards(state.db.clone()),
        standing: OrgStanding(state),
        signing_key: crypto::derive_key(&state.config.jwt_secret, rules::KEY_PURPOSE),
    }
}

/// Imagem PNG de um quadro.
///
/// - **Com sessão** (sem `sig`): apenas membros da org dona.
/// - **Com `exp` e `sig`** (URL assinado): sem sessão. Assinatura errada, prazo
///   expirado ou quadro inexistente dão todos `404`.
#[utoipa::path(
    get, path = "/api/whiteboards/{whiteboard_id}/image", tag = "whiteboards",
    security((), ("session" = [])),
    params(("whiteboard_id" = Uuid, Path), PngQuery),
    responses(
        (status = 200, body = inline(PngBytes), content_type = "image/png"),
        (status = 400, description = "Com sessão: `id` que não é UUID.", body = crate::openapi::ErrorBody),
        (status = 401, description = "Sem `sig` e sem sessão válida.", body = crate::openapi::ErrorBody),
        (status = 404, description = "Não existe, é de uma organização de que não és membro, ou o URL assinado é inválido ou expirou.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn png(
    State(state): State<Arc<AppState>>,
    // A sessão só se exige sem URL assinado: a rejeição do extractor fica
    // guardada e devolve-se tal e qual nesse caso (o comportamento de sempre).
    auth: Result<AuthUser, ApiError>,
    Path(id): Path<String>,
    Query(q): Query<PngQuery>,
) -> Result<impl IntoResponse, ApiError> {
    if q.sig.is_some() || q.exp.is_some() {
        let png = service(&state)
            .signed_image(&id, q.exp.as_deref(), q.sig.as_deref())
            .await?;
        return Ok((
            [
                (header::CONTENT_TYPE, "image/png"),
                // O URL é uma credencial de curta duração: nenhuma cache
                // partilhada o guarda, e o browser não o reenvia como Referer.
                (header::CACHE_CONTROL, "private, no-store"),
                (header::REFERRER_POLICY, "no-referrer"),
            ],
            png,
        )
            .into_response());
    }
    let auth = auth?;
    let id =
        Uuid::parse_str(&id).map_err(|_| ApiError::BadRequest("id de quadro inválido".into()))?;
    let png = service(&state).image(auth.user_id, id).await?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png).into_response())
}

/// Método personalizado: emite um URL assinado do PNG, válido 15 minutos, para
/// quem JÁ pode ver o quadro. Quem não pode recebe `404`, como no PNG.
#[utoipa::path(
    post, path = "/api/whiteboards/{whiteboard_id}/signed-url", tag = "whiteboards",
    security(("session" = [])),
    params(("whiteboard_id" = Uuid, Path)),
    responses(
        (status = 200, body = SignedUrl),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, description = "Não existe, ou é de uma organização de que não és membro.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn signed_url(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<SignedUrl>, ApiError> {
    Ok(Json(service(&state).signed_url(auth.user_id, id).await?))
}

/// Apaga um quadro — dono ou admin da org.
#[utoipa::path(
    delete, path = "/api/whiteboards/{whiteboard_id}", operation_id = "delete_whiteboard", tag = "whiteboards",
    security(("session" = [])),
    params(("whiteboard_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Quadro apagado."),
        (status = 401, description = "Sessão inválida.", body = crate::openapi::ErrorBody),
        (status = 403, description = "`whiteboard.not_manager`: membro da organização, mas nem dono nem admin.", body = crate::openapi::ErrorBody),
        (status = 404, description = "Não existe, ou não é membro activo da organização do quadro.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<axum::http::StatusCode, ApiError> {
    service(&state).delete(auth.user_id, id).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Ativa/desativa a partilha por link público. Dono ou admin.
/// Desativar roda o token: o link antigo deixa de funcionar.
#[utoipa::path(
    put, path = "/api/whiteboards/{whiteboard_id}/public-link", tag = "whiteboards",
    security(("session" = [])),
    params(("whiteboard_id" = Uuid, Path)),
    request_body = ShareReq,
    responses(
        (status = 200, body = WhiteboardMeta),
        (status = 401, description = "Sessão inválida.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Nem dono nem admin.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn set_share(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<ShareReq>,
) -> Result<Json<WhiteboardMeta>, ApiError> {
    let service = service(&state);
    Ok(Json(service.set_public(auth.user_id, id, req).await?))
}

/// Vista pública só-leitura por token — sem autenticação, se `is_public`.
#[utoipa::path(
    get, path = "/api/public/whiteboards/{token}/image", tag = "whiteboards",
    params(("token" = String, Path, description = "`share_token` do quadro.")),
    responses(
        (status = 200, body = inline(PngBytes), content_type = "image/png"),
        (status = 404, description = "Token inexistente ou quadro não público.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn shared_png(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let png = service(&state).public_image(&token).await?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png))
}

/// Os quadros de uma página de pesquisa, pelos ids e na ordem pedida; só dos
/// das organizações activas de `user_id` (defesa em profundidade).
pub(crate) async fn metas_by_ids(
    state: &AppState,
    user_id: Uuid,
    ids: &[Uuid],
) -> Result<Vec<WhiteboardMeta>, ApiError> {
    Ok(service(state).pick(user_id, ids).await?)
}
