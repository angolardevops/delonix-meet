//! Camada `interface` dos canais de TV (RFC-0001, Fase 1) — o bordo HTTP.
//!
//! **Este módulo é o piloto do padrão Seiva neste repositório**
//! (`docs/padrao-seiva-no-delonix-meet.md`). Aqui ficou só o que é do
//! transporte; tudo o resto saiu para as outras quatro camadas:
//!
//! | Camada | Onde |
//! |---|---|
//! | `domain` | `delonix_meet_domain::content::tv_channel` — entidade, regras, portos |
//! | `facade` | `delonix_meet_facade::tv_channel` — o contrato e as permissões |
//! | `application` | `delonix_meet_application::tv_channel` — os casos de uso |
//! | `infrastructure` | `delonix_meet_store::content::tv_channel` — o Postgres |
//! | `interface` | este ficheiro |
//!
//! Contrato (ADR-0004 §4) — inalterado por esta migração:
//! - `GET    /api/orgs/{org_id}/tv/channels`               lista paginada
//! - `POST   /api/orgs/{org_id}/tv/channels`               `201` + `Location`
//! - `GET    /api/orgs/{org_id}/tv/channels/{channel_id}`  um canal
//! - `PATCH  /api/orgs/{org_id}/tv/channels/{channel_id}`  exige `version`; `409` se estiver velha
//! - `DELETE /api/orgs/{org_id}/tv/channels/{channel_id}`  `204`
//!
//! A permissão NÃO está escrita aqui: lê-se do descritor da facade, para
//! haver um só sítio onde ela se decide. Um id de outra org e um id
//! inexistente dão a MESMA resposta (`404`).

use axum::{
    extract::{Path, Query, State},
    http::{header::LOCATION, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::identity::authorization::{Capability, ResourceScope};
use seiva_core::contract::Facade;
use std::sync::Arc;
use uuid::Uuid;

use delonix_meet_application::tv_channel::TvChannelService;
use delonix_meet_facade::tv_channel::{
    CreateTvChannelReq, ListQuery, TvChannel, TvChannelPage, TvChannels, TvChannelsFacade,
    UpdateTvChannelReq, NOT_FOUND,
};
use delonix_meet_facade::Caller;
use delonix_meet_store::content::tv_channel::{PgTimezones, PgTvChannels};

use crate::{auth::AuthUser, error::ApiError, AppState};

/// Gerador de ids da composição real: aleatório (UUID v4), como sempre foi. O
/// caso de uso recebe-o por porto só para um teste poder prever a sequência.
struct Uuids;

impl seiva_core::ports::IdGenerator for Uuids {
    fn new_id(&self) -> seiva_core::ports::Id {
        seiva_core::ports::Id(*Uuid::new_v4().as_bytes())
    }
}

/// A trilha imutável que já existe (`audit_logs`), vista pelo porto do
/// framework. O `summary` é a descrição legível que o caso de uso escreveu; é
/// ele que vai para a coluna `detail`, com o formato de sempre.
struct Trilha {
    db: sqlx::PgPool,
}

#[async_trait::async_trait]
impl seiva_core::ports::AuditSink for Trilha {
    async fn record(
        &self,
        entry: &seiva_core::ports::AuditEntry,
    ) -> seiva_core::ports::PortResult<()> {
        let org = entry.tenant.as_deref().and_then(|t| t.parse().ok());
        let actor: Uuid = entry.actor.parse()?;
        let detail = entry
            .details
            .iter()
            .find(|(k, _)| k == "summary")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        crate::audit::log(&self.db, org, actor, &entry.operation, &detail).await;
        Ok(())
    }
}

/// A composição deste contexto. Fica aqui enquanto o bordo HTTP for o
/// monólito; muda-se de sítio (para `delonix-meet-server`) sem tocar numa
/// linha das outras camadas, que é o ponto de as ter separado.
fn service(state: &AppState) -> TvChannelService<PgTvChannels, PgTimezones, Trilha, Uuids> {
    TvChannelService {
        repository: PgTvChannels::new(state.db.clone()),
        timezones: PgTimezones::new(state.db.clone()),
        audit: Trilha {
            db: state.db.clone(),
        },
        ids: Uuids,
    }
}

/// A permissão que o método `name` da facade exige, lida do DESCRITOR — nunca
/// uma cadeia escrita outra vez aqui. Se o `#[requires(..)]` mudar na facade,
/// muda aqui sem ninguém se lembrar do segundo sítio; e um nome de método que
/// não exista no descritor faz o pedido falhar fechado, nunca abrir.
fn declared_capability(method: &str) -> Result<Capability, ApiError> {
    let requires = <TvChannelsFacade as Facade>::DESCRIPTOR
        .method(method)
        .map(|m| m.requires)
        .ok_or_else(|| ApiError::internal(format!("a facade TvChannels não declara «{method}»")))?;
    Capability::parse(requires).map_err(ApiError::from)
}

/// Autentica, autoriza e devolve o contexto que a facade exige. O `org_id` vem
/// do CAMINHO e a pertença decide-se em `org.rs` (invariante 2 do
/// `AGENTS.md`): nenhuma das outras camadas pode construir um [`Caller`] sem
/// isto ter corrido.
async fn caller(
    state: &AppState,
    org_id: Uuid,
    auth: &AuthUser,
    method: &str,
) -> Result<Caller, ApiError> {
    crate::org::require_capability(
        state,
        org_id,
        auth.user_id,
        declared_capability(method)?,
        ResourceScope::Organization,
    )
    .await?;
    Ok(Caller::verified(auth.user_id, org_id))
}

/// Traduz o erro do domínio para a resposta HTTP. «Não existe» continua a dar
/// o envelope genérico que o cliente web já lê (`code: "not_found"`), e não um
/// código novo: esta migração não muda o contrato.
fn to_api(e: DomainError) -> ApiError {
    if e.kind == ErrorKind::NotFound && e.code == NOT_FOUND {
        ApiError::NotFound
    } else {
        ApiError::Domain(e)
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(list, create, get_one, update, delete),
    components(schemas(TvChannel, TvChannelPage, CreateTvChannelReq, UpdateTvChannelReq))
)]
pub struct ApiDoc;

/// Canais da organização, paginados por data de criação.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/tv/channels", tag = "tv-channels",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ListQuery),
    responses(
        (status = 200, body = TvChannelPage),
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
) -> Result<Json<TvChannelPage>, ApiError> {
    let who = caller(&state, org_id, &auth, "list").await?;
    service(&state)
        .list(&who, q.into())
        .await
        .map(Json)
        .map_err(to_api)
}

/// Cria um canal (em `draft`).
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/tv/channels", tag = "tv-channels",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = CreateTvChannelReq,
    responses(
        (status = 201, body = TvChannel, headers(("Location" = String))),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`tv.channel.slug_taken`"),
    )
)]
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<CreateTvChannelReq>,
) -> Result<Response, ApiError> {
    let who = caller(&state, org_id, &auth, "create").await?;
    let channel = service(&state).create(&who, req).await.map_err(to_api)?;
    let location = format!("/api/orgs/{org_id}/tv/channels/{}", channel.id);
    Ok((StatusCode::CREATED, [(LOCATION, location)], Json(channel)).into_response())
}

/// Um canal.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/tv/channels/{channel_id}", tag = "tv-channels",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("channel_id" = Uuid, Path)),
    responses(
        (status = 200, body = TvChannel),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, channel_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<TvChannel>, ApiError> {
    let who = caller(&state, org_id, &auth, "get").await?;
    service(&state)
        .get(&who, channel_id)
        .await
        .map(Json)
        .map_err(to_api)
}

/// Altera um canal. O corpo traz a `version` que o cliente viu; se entretanto
/// outra pessoa o alterou, é `409` e nada se escreve (RNF-10). O endereço
/// (`slug`) não se altera: é a identidade pública do canal.
#[utoipa::path(
    patch, path = "/api/orgs/{org_id}/tv/channels/{channel_id}", tag = "tv-channels",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("channel_id" = Uuid, Path)),
    request_body = UpdateTvChannelReq,
    responses(
        (status = 200, body = TvChannel),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`tv.channel.version_conflict`"),
    )
)]
pub async fn update(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, channel_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateTvChannelReq>,
) -> Result<Json<TvChannel>, ApiError> {
    let who = caller(&state, org_id, &auth, "update").await?;
    service(&state)
        .update(&who, channel_id, req)
        .await
        .map(Json)
        .map_err(to_api)
}

/// Apaga um canal.
#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/tv/channels/{channel_id}", tag = "tv-channels",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("channel_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Apagado."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`tv.channel.on_air`"),
    )
)]
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, channel_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let who = caller(&state, org_id, &auth, "delete").await?;
    service(&state)
        .delete(&who, channel_id)
        .await
        .map_err(to_api)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O guarda do bordo lê a permissão do descritor da facade. Se alguém
    /// acrescentar um método sem `#[requires(..)]`, nem compila; se mudar a
    /// cadeia, este teste muda com ela — e o handler não precisa de saber.
    #[test]
    fn a_permissao_vem_do_descritor_e_nao_de_uma_cadeia_repetida() {
        for metodo in ["list", "create", "get", "update", "delete"] {
            assert_eq!(
                declared_capability(metodo).unwrap(),
                Capability::BroadcastManageChannels,
                "método «{metodo}»"
            );
        }
        assert!(
            declared_capability("inexistente").is_err(),
            "um método que a facade não declara falha fechado"
        );
    }
}
