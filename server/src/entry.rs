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
use chrono::Utc;
use delonix_meet_domain::identity::api_key::Scope;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    apikeys::ApiKeyAuth,
    auth::{bearer_token, verify_jwt, AuthUser},
    error::ApiError,
    rooms::Room,
    AppState,
};

/// Quanto vive um bilhete: o tempo de a página que o pediu o entregar.
pub const TICKET_TTL_SECS: i64 = 60;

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

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryTicketReq {
    /// A pessoa, pelo email. Tem de ser da organização da chave.
    pub email: String,
    /// O nome, para a conta que ainda não exista.
    #[serde(default)]
    pub name: Option<String>,
    /// A origem da página que vai mostrar a sala (`https://360.exemplo.ao`).
    /// Tem de estar em `EMBED_ORIGINS`.
    pub origin: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct EntryTicketResp {
    /// 256 bits; serve uma vez.
    pub ticket: String,
    /// Validade, em segundos.
    pub expires_in: i64,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryReq {
    pub ticket: String,
    /// A origem de quem entregou o bilhete, como o browser a disse à página.
    pub origin: String,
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

/// A sala é da organização da chave: a reunião dela é (`meetings.org_id`), ou,
/// numa sala sem reunião (as salas simultâneas), o dono é membro activo.
async fn room_of_org(state: &AppState, org_id: Uuid, code: &str) -> Result<Room, ApiError> {
    let room = crate::rooms::find_room(&state.db, code)
        .await?
        .ok_or(ApiError::NotFound)?;
    let (has_meeting, ours): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM meetings WHERE room_code = $1),
                EXISTS(SELECT 1 FROM meetings WHERE room_code = $1 AND org_id = $2)",
    )
    .bind(&room.code)
    .bind(org_id)
    .fetch_one(&state.db)
    .await?;
    let owned = !has_meeting
        && crate::org::role_in_org(state, org_id, room.owner_id)
            .await?
            .is_some();
    if ours || owned {
        Ok(room)
    } else {
        Err(ApiError::NotFound)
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
    let room = room_of_org(&state, key.org_id, &code).await?;
    let user_id =
        crate::meetings_v1::org_person(&state, key.org_id, &req.email, req.name.as_deref()).await?;

    if let Some(name) = &req.name {
        give_name(&state.db, user_id, name).await?;
    }

    let ticket = delonix_meet_core::crypto::random_hex(32);
    // Os vencidos saem aqui: a tabela fica do tamanho do último minuto.
    sqlx::query("DELETE FROM entry_tickets WHERE expires_at < now() - interval '1 hour'")
        .execute(&state.db)
        .await?;
    sqlx::query(
        "INSERT INTO entry_tickets (token_hash, org_id, user_id, room_id, origin, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(delonix_meet_core::crypto::sha256_hex(&ticket))
    .bind(key.org_id)
    .bind(user_id)
    .bind(room.id)
    .bind(&req.origin)
    .bind(Utc::now() + chrono::Duration::seconds(TICKET_TTL_SECS))
    .execute(&state.db)
    .await?;
    Ok(Json(EntryTicketResp {
        ticket,
        expires_in: TICKET_TTL_SECS,
    }))
}

/// Quem foi convidado só pelo endereço ficou com a parte antes do `@` por nome.
/// O produto que pede o bilhete sabe como a pessoa se chama: o nome entra no
/// lugar desse, e nunca de um que a pessoa ou a organização tenham escolhido.
async fn give_name(db: &sqlx::PgPool, user_id: Uuid, name: &str) -> Result<(), ApiError> {
    let placeholder: bool = sqlx::query_scalar(
        "SELECT username = split_part(email, '@', 1) AND odoo_managed AND password_hash = ''
           FROM users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_one(db)
    .await?;
    if !placeholder || name.trim().is_empty() {
        return Ok(());
    }
    let username = crate::meetings_v1::unique_username_pub(db, name).await;
    // Só sobre o nome provisório: de dois pedidos ao mesmo tempo, o segundo já
    // encontra o nome tomado (pela própria pessoa) e escreveria «Bruno 1». Se
    // falhar, a pessoa entra na mesma, com o nome de antes.
    if let Err(e) = sqlx::query(
        "UPDATE users SET username = $2 WHERE id = $1 AND username = split_part(email, '@', 1)",
    )
    .bind(user_id)
    .bind(username)
    .execute(db)
    .await
    {
        tracing::warn!(%user_id, "nome por dar a quem entra por bilhete: {e}");
    }
    Ok(())
}

/// Troca o bilhete por um token da sala. A credencial É o bilhete: 256 bits,
/// uso único, 60 segundos. Inexistente, usado, vencido ou de outra origem dão
/// a mesma resposta.
#[utoipa::path(
    post, path = "/api/entry", tag = "rooms",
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
    // Uma só instrução: dois pedidos com o mesmo bilhete dão uma entrada.
    let found: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "UPDATE entry_tickets t SET used_at = now()
          WHERE t.token_hash = $1 AND t.origin = $2
            AND t.used_at IS NULL AND t.expires_at > now()
      RETURNING t.org_id, t.user_id, t.room_id",
    )
    .bind(delonix_meet_core::crypto::sha256_hex(&req.ticket))
    .bind(&req.origin)
    .fetch_optional(&state.db)
    .await?;
    let (org_id, user_id, room_id) = found.ok_or(ApiError::Unauthorized)?;
    // A pertença volta a ler-se aqui: quem foi arquivado entretanto não entra.
    crate::org::role_in_org(&state, org_id, user_id)
        .await?
        .ok_or(ApiError::Unauthorized)?;
    let room = crate::rooms::room_by_id(&state.db, room_id)
        .await?
        .ok_or(ApiError::Unauthorized)?;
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
