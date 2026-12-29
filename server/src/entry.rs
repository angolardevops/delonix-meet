//! A entrada na sala EMBEBIDA noutro produto (ADR-0033).
//!
//! Um produto de confiança — o Delonix 360 — mostra a sala dentro da sua
//! página, em `/embed`. A pessoa já provou quem é LÁ, e o Meet não lhe pede
//! outra sessão nem lhe dá uma:
//!
//! 1. o servidor do outro produto pede um bilhete com a chave `dlx_` da
//!    organização (escopo próprio, `entry:issue`), para uma pessoa, uma sala e
//!    uma origem;
//! 2. o bilhete vive 60 segundos, serve UMA vez, e só o hash fica na base;
//! 3. a página `/embed` troca-o por um token DAQUELA sala. Não há access token,
//!    nem cookie, nem refresh: o que está na moldura abre a sala e as poucas
//!    rotas dela que levam [`RoomCaller`], e mais nada da conta;
//! 4. o token dura minutos. Para continuar, a página pede outro bilhete, e o
//!    outro servidor volta a decidir — quem perdeu o acesso lá sai da reunião.

use std::sync::Arc;

use axum::{
    extract::{FromRequestParts, Path, State},
    http::{request::Parts, HeaderMap},
    Json,
};
use delonix_meet_application::entry_tickets::EntryTicketService;
use delonix_meet_core::DomainError;
use delonix_meet_domain::{conferencing::entry_ticket::EntryPeople, identity::api_key::Scope};
use delonix_meet_facade::entry_tickets::{EntryReq, EntryTicketReq, EntryTicketResp};
use delonix_meet_store::conferencing::{entry_ticket::PgEntryTickets, rooms::PgRooms};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    apikeys::ApiKeyAuth,
    auth::{bearer_token, verify_jwt, AuthUser},
    error::ApiError,
    rooms::Room,
    sessions::to_domain,
    AppState,
};

/// Quem faz um pedido sobre uma sala: uma sessão normal, ou o token da sala
/// embebida — este só para a SUA sala.
///
/// Um token de sala vulgar (o de quem entrou pelo Meet, ou o de um convidado)
/// continua a não abrir nenhuma rota `/api`: só passa o que leva `embed`.
pub struct RoomCaller {
    pub user_id: Uuid,
    /// `Some` quando é o token da sala embebida.
    room_id: Option<Uuid>,
}

impl RoomCaller {
    /// O token embebido é desta sala? `404` como em qualquer sala alheia.
    pub fn ensure_room(&self, room_id: Uuid) -> Result<(), ApiError> {
        match self.room_id {
            Some(id) if id != room_id => Err(ApiError::NotFound),
            _ => Ok(()),
        }
    }

    /// O mesmo, a partir do código no caminho.
    pub async fn ensure_code(&self, state: &AppState, code: &str) -> Result<(), ApiError> {
        if self.room_id.is_none() {
            return Ok(());
        }
        let room = crate::rooms::find_room(&state.db, code)
            .await?
            .ok_or(ApiError::NotFound)?;
        self.ensure_room(room.id)
    }
}

impl FromRequestParts<Arc<AppState>> for RoomCaller {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, ApiError> {
        let token = bearer_token(&parts.headers).ok_or(ApiError::Unauthorized)?;
        if let Ok(claims) = verify_jwt(&state.config.jwt_secret, token, "room") {
            return match claims.room {
                Some(room_id) if claims.embed && !claims.guest && !claims.is_bot => Ok(Self {
                    user_id: claims.sub,
                    room_id: Some(room_id),
                }),
                _ => Err(ApiError::Unauthorized),
            };
        }
        let auth = AuthUser::from_request_parts(parts, state).await?;
        Ok(Self {
            user_id: auth.user_id,
            room_id: None,
        })
    }
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct EntryUser {
    pub id: Uuid,
    pub username: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct EntryResp {
    pub room: Room,
    /// JWT de sala (`typ = room`, `embed = true`).
    pub room_token: String,
    /// Validade do token, em segundos.
    pub expires_in: i64,
    pub user: EntryUser,
    /// Há uma reunião marcada nesta sala.
    pub scheduled: bool,
    /// A mesma forma do `/api/ice-servers`.
    #[schema(value_type = Object)]
    pub ice_servers: serde_json::Value,
}

/// A troca do bilhete (BFF).
#[derive(utoipa::OpenApi)]
#[openapi(paths(redeem), components(schemas(EntryReq, EntryResp, EntryUser)))]
pub struct ApiDoc;

/// O pedido do bilhete (v1, chave `dlx_`).
#[derive(utoipa::OpenApi)]
#[openapi(paths(issue), components(schemas(EntryTicketReq, EntryTicketResp)))]
pub struct V1Doc;

/// As pessoas da organização, como a pertença e a v1 as decidem.
struct People<'a>(&'a AppState);

#[async_trait::async_trait]
impl EntryPeople for People<'_> {
    async fn is_member(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError> {
        let role = crate::org::role_in_org(self.0, org, user).await;
        Ok(role.map_err(to_domain)?.is_some())
    }

    async fn person(
        &self,
        org: Uuid,
        email: &str,
        name: Option<&str>,
    ) -> Result<Uuid, DomainError> {
        let person = crate::meetings_v1::org_person(self.0, org, email, name).await;
        person.map_err(to_domain)
    }

    async fn free_username(&self, name: &str) -> String {
        crate::meetings_v1::unique_username_pub(&self.0.db, name).await
    }
}

fn tickets(state: &AppState) -> EntryTicketService<PgEntryTickets, PgRooms, People<'_>> {
    EntryTicketService {
        tickets: PgEntryTickets {
            db: state.db.clone(),
        },
        rooms: crate::rooms::rooms(&state.db),
        people: People(state),
    }
}

/// `POST /api/v1/rooms/{code}/entry-tickets` — um bilhete para uma pessoa da
/// organização entrar nesta sala, dentro da página de outro produto.
#[utoipa::path(
    post, path = "/api/v1/rooms/{room_code}/entry-tickets", tag = "v1",
    security(("api_key" = ["entry:issue"])),
    params(("room_code" = String, Path, description = "Código da sala.")),
    request_body = EntryTicketReq,
    responses(
        (status = 200, body = EntryTicketResp),
        (status = 400, body = crate::openapi::ErrorBody, description = "email inválido"),
        (status = 401, body = crate::openapi::ErrorBody, description = "chave ausente, inválida, revogada ou expirada"),
        (status = 403, body = crate::openapi::ErrorBody, description = "a chave não tem o escopo `entry:issue` (`api_key.scope_missing`), ou a origem não está em `EMBED_ORIGINS`"),
        (status = 404, body = crate::openapi::ErrorBody, description = "a sala não existe ou não é da organização da chave"),
        (status = 409, body = crate::openapi::ErrorBody, description = "a pessoa não é da organização, ou foi arquivada"),
        (status = 429, body = crate::openapi::ErrorBody, description = "limite por chave"),
    )
)]
pub async fn issue(
    State(state): State<Arc<AppState>>,
    key: ApiKeyAuth,
    Path(code): Path<String>,
    Json(req): Json<EntryTicketReq>,
) -> Result<Json<EntryTicketResp>, ApiError> {
    key.require(Scope::EntryIssue)?;
    if !state.config.embed_origins.contains(&req.origin) {
        return Err(ApiError::Forbidden);
    }
    Ok(Json(tickets(&state).issue(key.org_id, &code, req).await?))
}

/// Troca o bilhete por um token da sala. A credencial É o bilhete: 256 bits,
/// uso único, 60 segundos. Inexistente, usado, vencido ou de outra origem dão
/// a mesma resposta.
#[utoipa::path(
    post, path = "/api/entry", operation_id = "redeem_entry", tag = "rooms",
    request_body = EntryReq,
    responses(
        (status = 200, body = EntryResp),
        (status = 401, body = crate::openapi::ErrorBody, description = "bilhete inexistente, já usado, vencido ou de outra origem"),
    )
)]
pub async fn redeem(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<EntryReq>,
) -> Result<Json<EntryResp>, ApiError> {
    let (user_id, room) = tickets(&state).redeem(&req).await?;
    let ice_servers = crate::rooms::ice_config(&state, &headers)?;
    let username = crate::users::fetch_public(&state.db, user_id)
        .await?
        .username;
    let entry = crate::rooms::enter(&state, user_id, None, true, room).await?;
    Ok(Json(EntryResp {
        room: entry.room,
        room_token: entry.room_token,
        expires_in: state.config.room_token_ttl_secs,
        user: EntryUser {
            id: user_id,
            username,
        },
        scheduled: entry.scheduled,
        ice_servers,
    }))
}
