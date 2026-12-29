//! Entrada de CONVIDADO SEM CONTA numa reunião.
//!
//! `POST /api/rooms/{code}/guest-join` com `{"display_name": "…"}`. É a única
//! rota pública que dá acesso a uma reunião, e o desenho é o de uma porta com
//! campainha, não o de uma porta aberta:
//!
//! - **Sempre pela sala de espera.** O token sai com `wait: true`,
//!   `lobby: true`, `origin: "guest"` e o claim `guest`, e o
//!   `signaling::seat_policy` força a espera a partir desse claim — não confia
//!   só no `wait`. Não há caminho em que um convidado entre sem que alguém com
//!   poder de admitir o deixe. (`origin: "guest"` sozinho não chega para o
//!   distinguir: o `join_room` dá a mesma origem a quem TEM conta e entrou pelo
//!   link sem convite.)
//! - **Sem conta.** O `sub` do token é um UUID gerado para ESTA entrada, que não
//!   existe em `users`. O token é `typ: "room"`, que nenhum extractor da API
//!   aceita (`AuthUser` exige `access`): gravações, chat guardado, actas,
//!   quadros, convites e o resto de `/api/*` ficam fora de alcance por
//!   construção, não por uma lista de exclusões.
//! - **Nunca anfitrião nem co-anfitrião.** O hub recusa passar-lhe o papel
//!   (`TransferHost`), o poder de admitir (`PromoteAdmit`, `SetRole` para
//!   `cohost`), e o directo recusa tokens de convidado.
//! - **A sala decide.** `rooms.allow_guests = false` → `403` antes de emitir
//!   seja o que for.
//! - **Travão por IP e por sala** (`GUEST_JOIN_PER_IP_PER_MIN`,
//!   `GUEST_JOIN_PER_ROOM_PER_MIN`), com `429` + `Retry-After`.
//! - **Auditado** como `room.guest_join` na org do dono da sala, com o código
//!   da sala e o nome — e nada mais sobre a pessoa.
//!
//! Salas com E2EE: a frase-passe continua a ser precisa e continua a nunca
//! passar pelo servidor. Um convidado sem ela entra na sala e vê frames que não
//! consegue decifrar — exactamente o que acontece a um membro sem ela.

use axum::{
    extract::{ConnectInfo, Path, State},
    http::HeaderMap,
    Json,
};
use chrono::Utc;
use delonix_meet_application::rooms::from_dto;
use delonix_meet_domain::conferencing::guest::{ensure_accepts_guests, validate_display_name};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, sync::Arc};
use uuid::Uuid;

use crate::{
    auth::{sign_jwt, Claims, ORIGIN_GUEST},
    error::ApiError,
    rooms::Room,
    AppState,
};

/// Janela dos travões, em segundos. É também o `Retry-After`.
const LIMIT_WINDOW_SECS: u64 = 60;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GuestJoinReq {
    /// 1–60 caracteres, sem caracteres de controlo nem invisíveis.
    pub display_name: String,
}

/// O que um convidado vê da sala. Menos do que `Room`: o `owner_id` e o
/// `created_at` não são da conta de quem só tem o link.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct GuestRoomView {
    pub code: String,
    pub name: String,
    pub topology: String,
    pub e2ee: bool,
    pub format: String,
}

impl From<&Room> for GuestRoomView {
    fn from(r: &Room) -> Self {
        Self {
            code: r.code.clone(),
            name: r.name.clone(),
            topology: r.topology.clone(),
            e2ee: r.e2ee,
            format: r.format.clone(),
        }
    }
}

/// Os claims de um convidado. Tudo o que dá poder vai a `false`, e a espera a
/// `true` — o `signaling` volta a impô-lo a partir da origem.
pub fn guest_claims(room: &Room, guest_id: Uuid, name: &str, now: i64, ttl: i64) -> Claims {
    Claims {
        sub: guest_id,
        typ: "room".into(),
        iat: now,
        exp: now + ttl,
        room: Some(room.id),
        name: Some(name.to_string()),
        topo: Some(room.topology.clone()),
        owner: false,
        wait: true,
        adm: false,
        is_bot: false,
        origin: Some(ORIGIN_GUEST.into()),
        title: None,
        // Sem entrada directa: espera mesmo que o anfitrião desligue a sala de
        // espera a meio da reunião.
        lobby: Some(true),
        wr: Some(room.waiting_room),
        guest: true,
        embed: false,
        sid: None, // um convidado não tem conta, logo não tem sessão
    }
}

/// `429` com o que falta da janela (segundos inteiros, arredondados para
/// cima, nunca 0).
fn rate_limited(retry_in: std::time::Duration) -> ApiError {
    let secs = retry_in.as_secs() + u64::from(retry_in.subsec_nanos() > 0);
    ApiError::RateLimited {
        retry_after_secs: secs.clamp(1, LIMIT_WINDOW_SECS),
    }
}

/// Quem é o convidado nesta entrada.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct GuestIdentity {
    /// Identificador gerado para ESTA entrada; não existe em `users`.
    pub id: Uuid,
    /// O nome, já normalizado.
    pub display_name: String,
}

/// Resposta do `guest-join`.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct GuestJoinResp {
    pub room: GuestRoomView,
    /// JWT de sala (`typ = room`, `origin = guest`, `guest = true`); só serve
    /// para o `/ws`, e o `/ws` põe-no SEMPRE na sala de espera.
    pub room_token: String,
    /// `/ws?token=<room_token>`.
    pub ws_path: String,
    /// Validade do token, em segundos.
    pub expires_in: i64,
    pub guest: GuestIdentity,
    /// A mesma forma do `/api/ice-servers`, que o convidado não pode chamar.
    #[schema(value_type = Object)]
    pub ice_servers: serde_json::Value,
}

/// Documentação OpenAPI das rotas deste módulo (`openapi.rs` junta-as).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(guest_join),
    components(schemas(GuestJoinReq, GuestJoinResp, GuestRoomView, GuestIdentity))
)]
pub struct ApiDoc;

/// Entrada de convidado SEM conta — pública por desenho. Emite um token de
/// sala que o `/ws` força a passar pela sala de espera; a sala pode recusar
/// (`allow_guests = false`).
#[utoipa::path(
    post, path = "/api/rooms/{room_code}/guest-join", tag = "rooms",
    params(("room_code" = String, Path, description = "Código da sala (`abc-defg-hij`).")),
    request_body = GuestJoinReq,
    responses(
        (status = 200, body = GuestJoinResp),
        (status = 400, description = "Nome vazio, longo de mais ou com caracteres de controlo ou invisíveis.", body = crate::openapi::ErrorBody),
        (status = 403, description = "A sala não aceita convidados sem conta.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 429, description = "Travão por IP ou por sala (`Retry-After` com o que falta da janela).", body = crate::openapi::ErrorBody),
    )
)]
pub async fn guest_join(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(code): Path<String>,
    Json(req): Json<GuestJoinReq>,
) -> Result<Json<GuestJoinResp>, ApiError> {
    // Travão por IP ANTES de qualquer leitura: é também o que torna caro
    // adivinhar códigos de sala por esta rota.
    let ip = crate::rate_limit::client_ip(&headers, addr.ip(), state.config.trusted_proxy_hops);
    state.guest_ip_limiter.acquire(&ip).map_err(rate_limited)?;
    let name = validate_display_name(&req.display_name)?;
    let room = crate::rooms::find_room(&state.db, &code)
        .await?
        .ok_or(ApiError::NotFound)?;
    ensure_accepts_guests(&from_dto(&room))?;
    // Por sala DEPOIS de saber que a sala existe: a chave do travão é o id de
    // uma sala real, e um atacante não enche o mapa com códigos inventados.
    state
        .guest_room_limiter
        .acquire(&room.id.to_string())
        .map_err(rate_limited)?;

    let guest_id = Uuid::new_v4();
    let ttl = state.config.room_token_ttl_secs;
    let room_token = sign_jwt(
        &state.config.jwt_secret,
        &guest_claims(&room, guest_id, &name, Utc::now().timestamp(), ttl),
    )?;
    let ice_servers = crate::rooms::ice_config(&state, &headers)?;

    crate::audit::log_guest(
        &state.db,
        Some(&state.metrics),
        room.owner_id,
        guest_id,
        &name,
        "room.guest_join",
        &room.code,
    )
    .await;
    tracing::info!(room = %room.code, %guest_id, "guest join token issued");

    Ok(Json(GuestJoinResp {
        room: GuestRoomView::from(&room),
        ws_path: format!("/ws?token={room_token}"),
        room_token,
        expires_in: ttl,
        guest: GuestIdentity {
            id: guest_id,
            display_name: name,
        },
        ice_servers,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::verify_jwt;
    use crate::rate_limit::RateLimiter;

    fn room() -> Room {
        Room {
            id: Uuid::new_v4(),
            code: "abc-defg-hij".into(),
            name: "Reunião".into(),
            owner_id: Uuid::new_v4(),
            topology: "sfu".into(),
            waiting_room: false,
            e2ee: false,
            format: "normal".into(),
            allow_guests: true,
            created_at: Utc::now(),
        }
    }

    // ---- token ----

    #[test]
    fn o_token_de_convidado_espera_e_nao_da_poder() {
        let r = room();
        let g = Uuid::new_v4();
        let c = guest_claims(&r, g, "Ana", 1_000, 300);
        assert!(c.is_guest());
        assert!(c.wait, "um convidado passa SEMPRE pela sala de espera");
        assert_eq!(c.lobby, Some(true), "e não só enquanto ela estiver ligada");
        assert_eq!(c.origin.as_deref(), Some(ORIGIN_GUEST));
        assert!(!c.owner && !c.adm && !c.is_bot);
        assert_eq!(c.sub, g);
        assert_ne!(c.sub, r.owner_id);
        assert_eq!(c.room, Some(r.id));
        assert_eq!(c.exp - c.iat, 300, "efémero: o TTL do token de sala");
    }

    #[test]
    fn o_token_de_convidado_nao_abre_a_api() {
        // Gravações, chat guardado, actas, quadros e convites estão atrás do
        // `AuthUser`, que só aceita `typ: "access"`. Se isto passasse, o
        // convidado lia tudo isso com o token que recebeu à porta.
        let secret = "segredo-de-teste-com-mais-de-32-bytes!!";
        let now = Utc::now().timestamp();
        let tok = sign_jwt(
            secret,
            &guest_claims(&room(), Uuid::new_v4(), "Ana", now, 300),
        )
        .unwrap();
        assert!(verify_jwt(secret, &tok, "access").is_err());
        let back = verify_jwt(secret, &tok, "room").unwrap();
        assert!(back.is_guest(), "a origem sobrevive à ida e volta pelo JWT");
    }

    #[test]
    fn um_token_de_membro_nao_e_convidado() {
        // Tokens antigos (sem `origin`) continuam a ser de membros.
        let json = r#"{"sub":"00000000-0000-0000-0000-000000000001","typ":"room","exp":1,"iat":0}"#;
        let c: Claims = serde_json::from_str(json).unwrap();
        assert!(!c.is_guest());
        // E `origin: "guest"` sozinho é quem TEM conta e entrou pelo link sem
        // convite (`rooms::join_room`): não é um convidado sem conta.
        let json = r#"{"sub":"00000000-0000-0000-0000-000000000001","typ":"room","exp":1,"iat":0,"origin":"guest","lobby":true}"#;
        let c: Claims = serde_json::from_str(json).unwrap();
        assert!(!c.is_guest());
    }

    // ---- travão ----

    #[test]
    fn o_travao_por_ip_e_por_sala_sao_independentes() {
        // O mesmo `RateLimiter` que o handler usa, com as chaves que o handler
        // usa. Um IP esgotado não bloqueia outro; uma sala esgotada não
        // bloqueia outra.
        let por_ip = RateLimiter::new(3, std::time::Duration::from_secs(60));
        for _ in 0..3 {
            assert!(por_ip.check("203.0.113.7"));
        }
        assert!(
            !por_ip.check("203.0.113.7"),
            "o 4.º pedido do mesmo IP é travado"
        );
        assert!(por_ip.check("203.0.113.8"), "outro IP continua a passar");

        let por_sala = RateLimiter::new(2, std::time::Duration::from_secs(60));
        let (a, b) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        assert!(por_sala.check(&a) && por_sala.check(&a));
        assert!(!por_sala.check(&a));
        assert!(por_sala.check(&b));
    }

    #[test]
    fn o_travao_responde_429_com_retry_after() {
        use axum::response::IntoResponse;
        // O que falta da janela, arredondado para cima — não uma constante.
        let res = rate_limited(std::time::Duration::from_millis(41_200)).into_response();
        assert_eq!(res.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            res.headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
            Some("42")
        );
        // Nunca 0: um `Retry-After: 0` convida a repetir já.
        let res = rate_limited(std::time::Duration::ZERO).into_response();
        assert_eq!(
            res.headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
            Some("1")
        );
        // E é o `acquire` do limitador que dá o que falta.
        let l = RateLimiter::new(1, std::time::Duration::from_secs(60));
        assert!(l.acquire("x").is_ok());
        let falta = l.acquire("x").expect_err("o 2.º pedido é travado");
        assert!(matches!(
            rate_limited(falta),
            ApiError::RateLimited { retry_after_secs } if (1..=60).contains(&retry_after_secs)
        ));
    }

    #[test]
    fn a_vista_do_convidado_nao_traz_o_dono() {
        let v = serde_json::to_value(GuestRoomView::from(&room())).unwrap();
        assert!(v.get("owner_id").is_none());
        assert!(v.get("allow_guests").is_none());
        assert_eq!(v["code"], "abc-defg-hij");
    }
}
