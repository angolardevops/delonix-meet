//! Destinos de emissão em directo por organização (G1) — adaptador HTTP +
//! Postgres. As regras de forma estão em
//! `delonix_meet_domain::content::stream_destination`.
//!
//! Contrato (rotas NOVAS seguem as regras do ADR-0004 §4):
//! - `GET    /api/orgs/{org_id}/stream-destinations`          lista paginada (sem chaves)
//! - `POST   /api/orgs/{org_id}/stream-destinations`          `201` + `Location`, chave devolvida UMA vez
//! - `GET    /api/orgs/{org_id}/stream-destinations/{id}`     um destino (sem chave)
//! - `PATCH  /api/orgs/{org_id}/stream-destinations/{id}`     rótulo, URL, estado (nunca a chave)
//! - `POST   /api/orgs/{org_id}/stream-destinations/{id}/rotate-key`  método personalizado: nova chave, devolvida UMA vez
//! - `DELETE /api/orgs/{org_id}/stream-destinations/{id}`     `204`
//!
//! Só quem tem `broadcast.manage_rtmp_keys` (o `admin` de sistema, como antes). Um id de outra org e um id inexistente dão a
//! MESMA resposta (`404`).

use axum::{
    extract::{Path, Query, State},
    http::{header::LOCATION, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use delonix_meet_application::stream_destinations::StreamDestinationsService;
use delonix_meet_core::{page::PageRequest, DomainError};
use delonix_meet_domain::{
    content::stream_destination::{self as rules, DestinationRepository, DestinationVault},
    identity::authorization::{Capability, ResourceScope},
};
use delonix_meet_facade::{
    stream_destinations::{
        CreateStreamDestinationReq, RotateKeyReq, StreamDestination, StreamDestinationPage,
        StreamDestinationWithKey, StreamDestinations, UpdateStreamDestinationReq,
    },
    Caller,
};
use delonix_meet_store::content::stream_destination::PgStreamDestinations;
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    secrets_at_rest,
    seiva_ports::{AuditTrail, RandomIds},
    AppState,
};

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// 1-100, omissão 50.
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

/// Só quem tem `broadcast.manage_rtmp_keys` (ADR-0008 §4) passa daqui.
async fn manager(state: &AppState, org_id: Uuid, user_id: Uuid) -> Result<Caller, ApiError> {
    let capability = Capability::BroadcastManageRtmpKeys;
    let scope = ResourceScope::Organization;
    crate::org::require_capability(state, org_id, user_id, capability, scope).await?;
    Ok(Caller::verified(user_id, org_id))
}

struct Vault<'a>(&'a AppState);

#[async_trait::async_trait]
impl DestinationVault for Vault<'_> {
    async fn ensure_reachable(&self, url: &str) -> Result<(), DomainError> {
        let checked = self.0.outbound.check_tenant_stream_config_url(url).await;
        checked.map(|_| ()).map_err(crate::sessions::to_domain)
    }

    fn seal(&self, id: Uuid, key: &str) -> Result<String, DomainError> {
        let sealed = secrets_at_rest::seal(&self.0.config, key, &rules::key_aad(&id));
        sealed.map_err(crate::sessions::to_domain)
    }
}

type Service<'a> =
    StreamDestinationsService<PgStreamDestinations, Vault<'a>, RandomIds, AuditTrail>;

fn service(state: &AppState) -> Service<'_> {
    StreamDestinationsService {
        destinations: PgStreamDestinations {
            db: state.db.clone(),
        },
        vault: Vault(state),
        ids: RandomIds,
        audit: AuditTrail::new(state.db.clone()),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(list, create, get_one, update, rotate_key, delete),
    components(schemas(
        StreamDestination,
        StreamDestinationWithKey,
        StreamDestinationPage,
        CreateStreamDestinationReq,
        UpdateStreamDestinationReq,
        RotateKeyReq
    ))
)]
pub struct ApiDoc;

/// Destinos da organização, paginados por data de criação.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/stream-destinations", operation_id = "list_stream_destinations", tag = "stream-destinations",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ListQuery),
    responses(
        (status = 200, body = StreamDestinationPage),
        (status = 400, body = crate::openapi::ErrorBody, description = "page_token inválido"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> Result<Json<StreamDestinationPage>, ApiError> {
    let caller = manager(&state, org_id, auth.user_id).await?;
    let page = PageRequest {
        page_size: q.page_size,
        page_token: q.page_token,
    };
    Ok(Json(service(&state).list(&caller, page).await?))
}

/// Cria um destino. A chave (se vier) é cifrada e devolvida só nesta resposta.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/stream-destinations", operation_id = "create_stream_destination", tag = "stream-destinations",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = CreateStreamDestinationReq,
    responses(
        (status = 201, body = StreamDestinationWithKey, headers(("Location" = String))),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "sem DATA_ENCRYPTION_KEYS: não se guarda uma chave"),
    )
)]
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<CreateStreamDestinationReq>,
) -> Result<Response, ApiError> {
    let caller = manager(&state, org_id, auth.user_id).await?;
    let made = service(&state).create(&caller, req).await?;
    let id = made.destination.id;
    let location = format!("/api/orgs/{org_id}/stream-destinations/{id}");
    Ok((StatusCode::CREATED, [(LOCATION, location)], Json(made)).into_response())
}

/// Um destino (sem a chave).
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/stream-destinations/{dest_id}", operation_id = "get_stream_destination", tag = "stream-destinations",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("dest_id" = Uuid, Path)),
    responses(
        (status = 200, body = StreamDestination),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, dest_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<StreamDestination>, ApiError> {
    let caller = manager(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).one(&caller, dest_id).await?))
}

/// Altera rótulo, URL ou estado. A chave NÃO se altera aqui: é `rotate-key`.
#[utoipa::path(
    patch, path = "/api/orgs/{org_id}/stream-destinations/{dest_id}", operation_id = "update_stream_destination", tag = "stream-destinations",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("dest_id" = Uuid, Path)),
    request_body = UpdateStreamDestinationReq,
    responses(
        (status = 200, body = StreamDestination),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn update(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, dest_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateStreamDestinationReq>,
) -> Result<Json<StreamDestination>, ApiError> {
    let caller = manager(&state, org_id, auth.user_id).await?;
    let changed = service(&state).change(&caller, dest_id, req).await?;
    Ok(Json(changed))
}

/// Método personalizado: substitui a chave (cifrada) e devolve-a esta única vez.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/stream-destinations/{dest_id}/rotate-key", tag = "stream-destinations",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("dest_id" = Uuid, Path)),
    request_body = RotateKeyReq,
    responses(
        (status = 200, body = StreamDestinationWithKey),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "sem DATA_ENCRYPTION_KEYS"),
    )
)]
pub async fn rotate_key(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, dest_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<RotateKeyReq>,
) -> Result<Json<StreamDestinationWithKey>, ApiError> {
    let caller = manager(&state, org_id, auth.user_id).await?;
    let rotated = service(&state).rotate_key(&caller, dest_id, req).await?;
    Ok(Json(rotated))
}

/// Apaga um destino.
#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/stream-destinations/{dest_id}", operation_id = "delete_stream_destination", tag = "stream-destinations",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("dest_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Apagado."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, dest_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let caller = manager(&state, org_id, auth.user_id).await?;
    service(&state).delete(&caller, dest_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Para o directo (ADR-0003): os destinos guardados de uma org, com a chave
/// DECIFRADA no servidor — para o `ffmpeg` a receber sem ela ter de voltar ao
/// browser. `(id, url, chave, rótulo, kind)`.
pub(crate) async fn resolve_for_broadcast(
    state: &AppState,
    org_id: Uuid,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, String, String, String, String)>, ApiError> {
    let ready = service(state).destinations.ready(org_id, ids).await?;
    if ready.len() != ids.len() {
        return Err(ApiError::NotFound);
    }
    let opened = ready.into_iter().map(|d| {
        let key = secrets_at_rest::open(&state.config, &d.sealed_key, &rules::key_aad(&d.id))?;
        Ok((d.id, d.url, key, d.label, d.kind))
    });
    opened.collect()
}
