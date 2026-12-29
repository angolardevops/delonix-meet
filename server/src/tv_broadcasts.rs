//! Sessões de emissão de um canal de TV (RFC-0001, Fase 1) — adaptador HTTP +
//! Postgres. Estados e transições em `delonix_meet_domain::content::tv_broadcast`.
//!
//! Contrato:
//! - `POST /api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts`                      pedir «no ar» (`201`)
//! - `GET  /api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts`                      histórico, mais recente primeiro
//! - `GET  /api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts/{broadcast_id}`       uma sessão
//! - `POST /api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts/{broadcast_id}/stop`  pedir paragem (idempotente)
//!
//! **Pedir não é estar no ar.** Estas rotas só escrevem a INTENÇÃO
//! (`desired_state`). O estado observado (`state`) é do executor, que ainda não
//! existe: até lá, uma sessão fica em `requested` e a interface não pode
//! apresentá-la como emissão (RNF-14). Pôr no ar é `broadcast.go_live`, distinta
//! de preparar o canal (`broadcast.manage_channels`, RF-19).
//!
//! As primitivas do **lease com fencing** que o executor usará (`claim`,
//! `renew`, `report`) estão em `delonix_meet_store::content::tv_broadcast` e
//! são provadas aqui, contra Postgres.

use axum::{
    extract::{Path, Query, State},
    http::{header::LOCATION, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use delonix_meet_application::tv_broadcast::TvBroadcastService;
use delonix_meet_core::page::PageRequest;
use delonix_meet_domain::identity::authorization::{Capability, ResourceScope};
use delonix_meet_facade::{
    tv_broadcast::{TvBroadcast, TvBroadcastPage, TvBroadcasts},
    Caller,
};
use delonix_meet_store::content::tv_broadcast::PgBroadcasts;
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

use crate::seiva_ports::{AuditTrail, RandomIds};
use crate::{auth::AuthUser, error::ApiError, AppState};

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// 1-100, omissão 50.
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

fn service(state: &AppState) -> TvBroadcastService<PgBroadcasts, RandomIds, AuditTrail> {
    TvBroadcastService {
        broadcasts: PgBroadcasts {
            db: state.db.clone(),
        },
        ids: RandomIds,
        audit: AuditTrail::new(state.db.clone()),
    }
}

async fn require_go_live(state: &AppState, org_id: Uuid, user: Uuid) -> Result<Caller, ApiError> {
    crate::org::require_capability(
        state,
        org_id,
        user,
        Capability::BroadcastGoLive,
        ResourceScope::Organization,
    )
    .await?;
    Ok(Caller::verified(user, org_id))
}

/// Ver o histórico: quem prepara OU quem põe no ar.
async fn require_view(state: &AppState, org_id: Uuid, user: Uuid) -> Result<Caller, ApiError> {
    match crate::org::require_capability(
        state,
        org_id,
        user,
        Capability::BroadcastManageChannels,
        ResourceScope::Organization,
    )
    .await
    {
        Ok(_) => Ok(Caller::verified(user, org_id)),
        Err(_) => require_go_live(state, org_id, user).await,
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(request_live, list, get_one, request_stop),
    components(schemas(TvBroadcast, TvBroadcastPage))
)]
pub struct ApiDoc;

/// Pede a emissão do canal. Cria uma sessão em `requested`: o estado «no ar»
/// só o executor o escreve. Só uma sessão por terminar por canal.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts", tag = "tv-broadcasts",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("channel_id" = Uuid, Path)),
    responses(
        (status = 201, body = TvBroadcast, headers(("Location" = String))),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`tv.broadcast.already_active`"),
    )
)]
pub async fn request_live(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, channel_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    let caller = require_go_live(&state, org_id, auth.user_id).await?;
    let session = service(&state).request_live(&caller, channel_id).await?;
    let id = session.id;
    let location = format!("/api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts/{id}");
    Ok((StatusCode::CREATED, [(LOCATION, location)], Json(session)).into_response())
}

/// Histórico de emissões do canal, da mais recente para a mais antiga.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts", operation_id = "list_tv_broadcasts", tag = "tv-broadcasts",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("channel_id" = Uuid, Path), ListQuery),
    responses(
        (status = 200, body = TvBroadcastPage),
        (status = 400, body = crate::openapi::ErrorBody, description = "page_token inválido"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, channel_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ListQuery>,
) -> Result<Json<TvBroadcastPage>, ApiError> {
    let caller = require_view(&state, org_id, auth.user_id).await?;
    let page = PageRequest {
        page_size: q.page_size,
        page_token: q.page_token,
    };
    let found = service(&state).list(&caller, channel_id, page).await?;
    Ok(Json(found))
}

/// Uma sessão.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts/{broadcast_id}", operation_id = "get_tv_broadcast", tag = "tv-broadcasts",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("channel_id" = Uuid, Path), ("broadcast_id" = Uuid, Path)),
    responses(
        (status = 200, body = TvBroadcast),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, channel_id, id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<TvBroadcast>, ApiError> {
    let caller = require_view(&state, org_id, auth.user_id).await?;
    let found = service(&state).get(&caller, channel_id, id).await?;
    Ok(Json(found))
}

/// Pede a paragem. Idempotente: parar uma sessão que já acabou devolve-a como
/// está. Uma sessão que ninguém chegou a arrancar (`requested`) fecha-se logo
/// (`ended`); as outras ficam com `desired_state = stopped` para o executor as
/// encerrar — o plano de controlo não decide o que o sinal está a fazer.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts/{broadcast_id}/stop", tag = "tv-broadcasts",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("channel_id" = Uuid, Path), ("broadcast_id" = Uuid, Path)),
    responses(
        (status = 200, body = TvBroadcast),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn request_stop(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, channel_id, id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<TvBroadcast>, ApiError> {
    let caller = require_go_live(&state, org_id, auth.user_id).await?;
    let stopped = service(&state)
        .request_stop(&caller, channel_id, id)
        .await?;
    Ok(Json(stopped))
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use delonix_meet_domain::content::tv_broadcast::State as BState;
    use delonix_meet_store::content::tv_broadcast::{claim, renew, report};
    use uuid::Uuid;

    /// Uma org, um utilizador, um canal e uma sessão `requested`.
    async fn seed(db: &sqlx::PgPool) -> Uuid {
        sqlx::query_scalar(
            "WITH u AS (INSERT INTO users (email, username, password_hash)
                        VALUES ('a@x.test', 'a', 'x') RETURNING id),
                  o AS (INSERT INTO organizations (name, slug, created_by)
                        SELECT 'X', 'x', id FROM u RETURNING id, created_by),
                  c AS (INSERT INTO tv_channels (id, org_id, slug, name, created_by)
                        SELECT gen_random_uuid(), id, 'canal', 'Canal', created_by FROM o
                        RETURNING id, org_id, created_by)
             INSERT INTO tv_broadcast_sessions (id, org_id, channel_id, requested_by)
             SELECT gen_random_uuid(), org_id, id, created_by FROM c RETURNING id",
        )
        .fetch_one(db)
        .await
        .unwrap()
    }

    async fn expire_lease(db: &sqlx::PgPool, id: Uuid) {
        sqlx::query(
            "UPDATE tv_broadcast_sessions SET lease_expires_at = now() - interval '1 second'
              WHERE id = $1",
        )
        .bind(id)
        .execute(db)
        .await
        .unwrap();
    }

    async fn state_of(db: &sqlx::PgPool, id: Uuid) -> String {
        sqlx::query_scalar("SELECT state FROM tv_broadcast_sessions WHERE id = $1")
            .bind(id)
            .fetch_one(db)
            .await
            .unwrap()
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn so_um_executor_tem_o_lease_de_cada_vez(db: sqlx::PgPool) {
        let s = seed(&db).await;
        let a = claim(&db, s, "worker-a").await.unwrap();
        assert_eq!(a, Some(1));
        // O lease de A é válido: B não o toma.
        assert_eq!(claim(&db, s, "worker-b").await.unwrap(), None);
        // A pode voltar a pedi-lo (renovação por claim) sem mudar de token.
        assert_eq!(claim(&db, s, "worker-a").await.unwrap(), Some(1));
        assert!(renew(&db, s, "worker-a", 1).await.unwrap());
        // Um nome certo com o token errado também não renova.
        assert!(!renew(&db, s, "worker-a", 99).await.unwrap());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn o_executor_obsoleto_e_vedado_pelo_fencing(db: sqlx::PgPool) {
        let s = seed(&db).await;
        let ta = claim(&db, s, "worker-a").await.unwrap().unwrap();
        assert!(report(&db, s, "worker-a", ta, BState::Starting, None)
            .await
            .unwrap());

        // A fica parado (GC, rede) e o lease expira; B toma-o e o token sobe.
        expire_lease(&db, s).await;
        let tb = claim(&db, s, "worker-b").await.unwrap().unwrap();
        assert!(tb > ta, "quem toma o lease de outro sobe o token");

        // A acorda e tenta escrever: renovar e reportar são ambos recusados.
        assert!(!renew(&db, s, "worker-a", ta).await.unwrap());
        assert!(!report(&db, s, "worker-a", ta, BState::Live, None)
            .await
            .unwrap());
        assert_eq!(
            state_of(&db, s).await,
            "starting",
            "a escrita de A não passou"
        );
        // B, o dono actual, continua.
        assert!(report(&db, s, "worker-b", tb, BState::Live, None)
            .await
            .unwrap());
        assert_eq!(state_of(&db, s).await, "live");
    }

    /// O caso em que SÓ o token protege: A perde o lease para B e volta a
    /// tomá-lo. Uma escrita atrasada da primeira posse de A (token 1) leva o
    /// mesmo `executor_id` do dono actual — o nome não a trava, o token sim.
    #[sqlx::test(migrations = "./migrations")]
    async fn o_token_trava_uma_posse_anterior_do_mesmo_executor(db: sqlx::PgPool) {
        let s = seed(&db).await;
        let t1 = claim(&db, s, "worker-a").await.unwrap().unwrap();
        assert!(report(&db, s, "worker-a", t1, BState::Starting, None)
            .await
            .unwrap());
        expire_lease(&db, s).await;
        let t2 = claim(&db, s, "worker-b").await.unwrap().unwrap();
        expire_lease(&db, s).await;
        let t3 = claim(&db, s, "worker-a").await.unwrap().unwrap();
        assert!(
            t1 < t2 && t2 < t3,
            "cada troca de dono sobe o token: {t1} {t2} {t3}"
        );

        // A escrita atrasada da posse 1 chega agora, com o nome certo e o token velho.
        assert!(!report(&db, s, "worker-a", t1, BState::Live, None)
            .await
            .unwrap());
        assert!(!renew(&db, s, "worker-a", t1).await.unwrap());
        assert_eq!(state_of(&db, s).await, "starting");
        // A posse actual escreve.
        assert!(report(&db, s, "worker-a", t3, BState::Live, None)
            .await
            .unwrap());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn as_transicoes_invalidas_sao_recusadas(db: sqlx::PgPool) {
        let s = seed(&db).await;
        let t = claim(&db, s, "w").await.unwrap().unwrap();
        // Não se salta de `requested` para `live`.
        assert!(!report(&db, s, "w", t, BState::Live, None).await.unwrap());
        assert_eq!(state_of(&db, s).await, "requested");
        assert!(report(&db, s, "w", t, BState::Starting, None)
            .await
            .unwrap());
        assert!(report(&db, s, "w", t, BState::Live, None).await.unwrap());
        let started: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT started_at FROM tv_broadcast_sessions WHERE id = $1")
                .bind(s)
                .fetch_one(&db)
                .await
                .unwrap();
        assert!(started.is_some(), "`live` marca a hora de início");
        assert!(report(&db, s, "w", t, BState::Ending, None).await.unwrap());
        assert!(report(&db, s, "w", t, BState::Ended, None).await.unwrap());
        // Terminada: liberta o canal e já ninguém lhe escreve nem lhe toma o lease.
        assert!(!report(&db, s, "w", t, BState::Live, None).await.unwrap());
        assert_eq!(claim(&db, s, "outro").await.unwrap(), None);
        assert!(!renew(&db, s, "w", t).await.unwrap());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn falhar_guarda_a_razao_e_fecha_a_sessao(db: sqlx::PgPool) {
        let s = seed(&db).await;
        let t = claim(&db, s, "w").await.unwrap().unwrap();
        assert!(report(&db, s, "w", t, BState::Failed, Some("sem fonte"))
            .await
            .unwrap());
        let (state, reason, ended): (String, Option<String>, Option<DateTime<Utc>>) =
            sqlx::query_as(
                "SELECT state, failure_reason, ended_at FROM tv_broadcast_sessions WHERE id = $1",
            )
            .bind(s)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(state, "failed");
        assert_eq!(reason.as_deref(), Some("sem fonte"));
        assert!(ended.is_some());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_base_recusa_um_terminal_sem_hora_de_fim(db: sqlx::PgPool) {
        let s = seed(&db).await;
        let r = sqlx::query("UPDATE tv_broadcast_sessions SET state = 'ended' WHERE id = $1")
            .bind(s)
            .execute(&db)
            .await;
        assert!(r.is_err(), "terminal sem ended_at tem de ser impossível");
    }
}
