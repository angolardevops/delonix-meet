//! Camada `interface` das páginas de emissão — o link próprio de uma emissão
//! ao vivo (ADR-0003 para a emissão, `HARNESS.md` §2 para o resumo).
//!
//! Duas portas: a de quem emite (`/api/orgs/{org_id}/live-pages`, com a
//! capacidade `broadcast.go_live`) e a de quem vê (`/api/live/{slug}`, sem
//! conta quando a página é `link`). Os segmentos vêm do volume que todas as
//! réplicas montam: a sala vive num pod, o espectador cai em qualquer um.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    body::Body,
    extract::{FromRequestParts, Path, Query, State},
    http::{
        header::{CACHE_CONTROL, CONTENT_TYPE, LOCATION},
        request::Parts,
        StatusCode,
    },
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use dashmap::DashMap;
use delonix_meet_application::live_page::LivePageService;
use delonix_meet_core::{crypto, DomainError, ErrorKind};
use delonix_meet_domain::content::live_page as rules;
use delonix_meet_domain::content::live_page::LivePageRepository;
use delonix_meet_domain::identity::authorization::{Capability, ResourceScope};
use delonix_meet_facade::live_page::{
    CreateLivePageReq, ListQuery, LivePage, LivePagePage, LivePages, LivePagesFacade, LiveRun,
    UpdateLivePageReq, WatchLivePage, NOT_FOUND,
};
use delonix_meet_facade::Caller;
use delonix_meet_store::content::live_page::PgLivePages;
use seiva_core::contract::Facade;
use uuid::Uuid;

use crate::seiva_ports::{AuditTrail, RandomIds};
use crate::{auth::AuthUser, error::ApiError, AppState};

/// Quanto tempo se lembra uma página antes de a reler. É o atraso máximo de
/// uma mudança de visibilidade; sem isto, cada segmento de cada espectador era
/// uma consulta à base.
const CACHE_TTL: Duration = Duration::from_secs(3);
/// Quem está atrasado ainda acaba de ver depois do fim.
const KEEP_AFTER_END: Duration = Duration::from_secs(60);

/// As páginas em uso neste nó. Só entram páginas que EXISTEM, por isso adivinhar
/// endereços não a faz crescer.
#[derive(Default)]
pub struct PageCache(DashMap<String, (Instant, rules::LivePage)>);

struct OrgMembership {
    state: Arc<AppState>,
}

#[async_trait::async_trait]
impl rules::Membership for OrgMembership {
    async fn is_member(&self, org_id: Uuid, user_id: Uuid) -> Result<bool, rules::RepositoryError> {
        crate::org::role_in_org(&self.state, org_id, user_id)
            .await
            .map(|r| r.is_some())
            .map_err(|e| rules::RepositoryError::new(format!("{e:?}")))
    }
}

type Service = LivePageService<PgLivePages, OrgMembership, AuditTrail, RandomIds>;

fn service(state: &Arc<AppState>) -> Service {
    LivePageService {
        repository: PgLivePages::new(state.db.clone()),
        membership: OrgMembership {
            state: state.clone(),
        },
        audit: AuditTrail::new(state.db.clone()),
        ids: RandomIds,
    }
}

/// Autoriza pela permissão que o método declara no descritor da facade.
async fn caller(
    state: &AppState,
    org_id: Uuid,
    user_id: Uuid,
    method: &str,
) -> Result<Caller, ApiError> {
    let requires = <LivePagesFacade as Facade>::DESCRIPTOR
        .method(method)
        .map(|m| m.requires)
        .ok_or_else(|| ApiError::internal(format!("a facade LivePages não declara «{method}»")))?;
    let capability = Capability::parse(requires).map_err(ApiError::from)?;
    crate::org::require_capability(
        state,
        org_id,
        user_id,
        capability,
        ResourceScope::Organization,
    )
    .await?;
    Ok(Caller::verified(user_id, org_id))
}

fn to_api(e: DomainError) -> ApiError {
    if e.kind == ErrorKind::NotFound && e.code == NOT_FOUND {
        ApiError::NotFound
    } else {
        ApiError::Domain(e)
    }
}

// ---------------------------------------------------------------------------
//  Para quem emite (`broadcast.rs`)
// ---------------------------------------------------------------------------

/// A pasta dos segmentos de uma emissão, no volume partilhado.
fn run_dir(state: &AppState, run_id: Uuid) -> PathBuf {
    state
        .config
        .recordings_dir
        .join("live")
        .join(run_id.to_string())
}

/// Uma emissão a decorrer numa página: o que o `broadcast.rs` precisa.
pub(crate) struct ActiveRun {
    run: LiveRun,
    pub dir: PathBuf,
}

/// Pode esta pessoa emitir nesta página? Devolve a organização e o título. A
/// organização vem da PÁGINA e a permissão decide-se nela.
pub(crate) async fn authorize(
    state: &AppState,
    user_id: Uuid,
    page_id: Uuid,
) -> Result<(Caller, String), ApiError> {
    let page = PgLivePages::new(state.db.clone())
        .by_id(page_id)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .ok_or(ApiError::NotFound)?;
    Ok((
        caller(state, page.org_id, user_id, "begin").await?,
        page.title,
    ))
}

/// Começa a emissão: reserva a página e cria a pasta.
pub(crate) async fn begin(
    state: &Arc<AppState>,
    who: &Caller,
    page_id: Uuid,
) -> Result<ActiveRun, ApiError> {
    let run = service(state).begin(who, page_id).await.map_err(to_api)?;
    let dir = run_dir(state, run.run_id);
    let active = ActiveRun { run, dir };
    if let Err(e) = tokio::fs::create_dir_all(&active.dir).await {
        end(state, &active).await;
        return Err(ApiError::internal(format!(
            "não foi possível criar a pasta da emissão: {e}"
        )));
    }
    Ok(active)
}

pub(crate) async fn heartbeat(state: &Arc<AppState>, active: &ActiveRun) {
    if let Err(e) = service(state).heartbeat(&active.run).await {
        tracing::warn!(error = %e, page = %active.run.page_id, "página de emissão: sinal de vida falhou");
    }
}

/// Marca o fim e apaga os segmentos daqui a pouco.
pub(crate) async fn end(state: &Arc<AppState>, active: &ActiveRun) {
    if let Err(e) = service(state).end(&active.run).await {
        // Não é fatal: sem sinal de vida, a página acaba sozinha.
        tracing::warn!(error = %e, page = %active.run.page_id, "página de emissão: o fim não ficou escrito");
    }
    let dir = active.dir.clone();
    tokio::spawn(async move {
        tokio::time::sleep(KEEP_AFTER_END).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    });
}

/// Apaga as pastas que um pod morto a meio deixou. Só mexe em pastas com nome
/// de emissão, sem escritas há uma hora, e que nenhuma página diz estar viva.
pub async fn sweep_orphans(state: &Arc<AppState>) -> u64 {
    let root = state.config.recordings_dir.join("live");
    let Ok(mut entries) = tokio::fs::read_dir(&root).await else {
        return 0; // nunca se emitiu aqui
    };
    let mut idle: Vec<(Uuid, PathBuf)> = Vec::new();
    while let Ok(Some(e)) = entries.next_entry().await {
        let Some(run) = e.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let quiet = match e.metadata().await.and_then(|m| m.modified()) {
            Ok(at) => at.elapsed().is_ok_and(|d| d > Duration::from_secs(3600)),
            Err(_) => false,
        };
        if quiet {
            idle.push((run, e.path()));
        }
    }
    if idle.is_empty() {
        return 0;
    }
    let runs: Vec<Uuid> = idle.iter().map(|(r, _)| *r).collect();
    let Ok(live) = PgLivePages::new(state.db.clone()).live_runs(&runs).await else {
        return 0; // sem base não se decide, e não se apaga
    };
    let mut gone = 0;
    for (run, path) in idle {
        if !live.contains(&run) && tokio::fs::remove_dir_all(&path).await.is_ok() {
            gone += 1;
        }
    }
    gone
}

// ---------------------------------------------------------------------------
//  Gestão
// ---------------------------------------------------------------------------

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(list, create, update, delete, watch, media),
    components(schemas(
        LivePage,
        LivePagePage,
        CreateLivePageReq,
        UpdateLivePageReq,
        WatchLivePage
    ))
)]
pub struct ApiDoc;

/// Páginas de emissão da organização, por data de criação.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/live-pages", operation_id = "list_live_pages", tag = "live-pages",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ListQuery),
    responses(
        (status = 200, body = LivePagePage),
        (status = 400, body = crate::openapi::ErrorBody, description = "page_token inválido"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "sem `broadcast.go_live`"),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> Result<Json<LivePagePage>, ApiError> {
    let who = caller(&state, org_id, auth.user_id, "list").await?;
    let mine = q.mine;
    service(&state)
        .list(&who, mine, q.page())
        .await
        .map(Json)
        .map_err(to_api)
}

/// Cria uma página. O endereço é sorteado pelo servidor.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/live-pages", operation_id = "create_live_page", tag = "live-pages",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = CreateLivePageReq,
    responses(
        (status = 201, body = LivePage, headers(("Location" = String))),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<CreateLivePageReq>,
) -> Result<Response, ApiError> {
    let who = caller(&state, org_id, auth.user_id, "create").await?;
    let page = service(&state).create(&who, req).await.map_err(to_api)?;
    let location = format!("/api/orgs/{org_id}/live-pages/{}", page.id);
    Ok((StatusCode::CREATED, [(LOCATION, location)], Json(page)).into_response())
}

/// Muda o título ou quem pode ver. Fechar uma página corta os espectadores sem
/// sessão em segundos.
#[utoipa::path(
    patch, path = "/api/orgs/{org_id}/live-pages/{page_id}", operation_id = "update_live_page", tag = "live-pages",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("page_id" = Uuid, Path)),
    request_body = UpdateLivePageReq,
    responses(
        (status = 200, body = LivePage),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn update(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, page_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateLivePageReq>,
) -> Result<Json<LivePage>, ApiError> {
    let who = caller(&state, org_id, auth.user_id, "update").await?;
    let page = service(&state)
        .update(&who, page_id, req)
        .await
        .map_err(to_api)?;
    state.live_pages.0.remove(&page.slug);
    Ok(Json(page))
}

/// Apaga uma página que não esteja no ar.
#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/live-pages/{page_id}", operation_id = "delete_live_page", tag = "live-pages",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("page_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Apagada."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`live.page.on_air`"),
    )
)]
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, page_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let who = caller(&state, org_id, auth.user_id, "delete").await?;
    service(&state)
        .delete(&who, page_id)
        .await
        .map_err(to_api)?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
//  Para quem vê
// ---------------------------------------------------------------------------

fn access_key(state: &AppState) -> [u8; 32] {
    crypto::derive_key(&state.config.jwt_secret, rules::KEY_PURPOSE)
}

/// Sessão se a houver. Um token presente mas inválido é `401`, não «anónimo»:
/// o cliente renova a sessão e repete.
pub struct MaybeUser(Option<Uuid>);

impl FromRequestParts<Arc<AppState>> for MaybeUser {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, ApiError> {
        if crate::auth::bearer_token(&parts.headers).is_none() {
            return Ok(Self(None));
        }
        AuthUser::from_request_parts(parts, state)
            .await
            .map(|u| Self(Some(u.user_id)))
    }
}

/// O estado de uma emissão, para quem abriu o link. Uma página `organization`
/// pede sessão de um membro; a um estranho responde como se não existisse.
#[utoipa::path(
    get, path = "/api/live/{slug}", tag = "live-pages",
    params(("slug" = String, Path)),
    responses(
        (status = 200, body = WatchLivePage),
        (status = 401, body = crate::openapi::ErrorBody, description = "`live.page.sign_in_required`"),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn watch(
    State(state): State<Arc<AppState>>,
    viewer: MaybeUser,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    let w = service(&state)
        .watch(&slug, viewer.0, &access_key(&state), Utc::now())
        .await
        .map_err(to_api)?;
    Ok(([(CACHE_CONTROL, "no-store")], Json(w)).into_response())
}

async fn cached_page(state: &AppState, slug: &str) -> Result<rules::LivePage, ApiError> {
    if let Some(hit) = state.live_pages.0.get(slug) {
        if hit.0.elapsed() < CACHE_TTL {
            return Ok(hit.1.clone());
        }
    }
    let found = PgLivePages::new(state.db.clone())
        .by_slug(slug)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let Some(page) = found else {
        state.live_pages.0.remove(slug);
        return Err(ApiError::NotFound);
    };
    state
        .live_pages
        .0
        .insert(slug.to_string(), (Instant::now(), page.clone()));
    Ok(page)
}

/// A playlist e os segmentos HLS de uma emissão. O `access` é `open` numa
/// página `link` e uma assinatura com prazo numa página da organização.
#[utoipa::path(
    get, path = "/api/live/{slug}/hls/{access}/{run_id}/{file}", tag = "live-pages",
    params(
        ("slug" = String, Path), ("access" = String, Path),
        ("run_id" = Uuid, Path), ("file" = String, Path),
    ),
    responses(
        (status = 200, description = "`index.m3u8` ou `seg_N.ts`."),
        (status = 404, body = crate::openapi::ErrorBody, description = "Não existe, já saiu da janela, ou o acesso não vale."),
    )
)]
pub async fn media(
    State(state): State<Arc<AppState>>,
    Path((slug, access, run_id, file)): Path<(String, String, Uuid, String)>,
) -> Result<Response, ApiError> {
    let file = rules::MediaFile::parse(&file).ok_or(ApiError::NotFound)?;
    let page = cached_page(&state, &slug).await?;
    if page.run_id != Some(run_id)
        || !rules::access_is_valid(&access_key(&state), &page, &access, Utc::now().timestamp())
    {
        // Uma emissão acabada de recomeçar pode ainda não estar na memória.
        state.live_pages.0.remove(&slug);
        return Err(ApiError::NotFound);
    }
    let path = run_dir(&state, run_id).join(file.file_name());
    let handle = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::NotFound)?;
    let shared = page.visibility == rules::Visibility::Link;
    // O segmento nunca muda; a playlist muda a cada 2 s. Uma cache à frente
    // serve todos os espectadores com um pedido por ficheiro.
    let (kind, cache) = match (file, shared) {
        (rules::MediaFile::Playlist, true) => {
            ("application/vnd.apple.mpegurl", "public, max-age=1")
        }
        (rules::MediaFile::Playlist, false) => ("application/vnd.apple.mpegurl", "no-store"),
        (rules::MediaFile::Segment(_), true) => ("video/mp2t", "public, max-age=60"),
        (rules::MediaFile::Segment(_), false) => ("video/mp2t", "private, max-age=60"),
    };
    Ok((
        [(CONTENT_TYPE, kind), (CACHE_CONTROL, cache)],
        Body::from_stream(tokio_util::io::ReaderStream::new(handle)),
    )
        .into_response())
}
