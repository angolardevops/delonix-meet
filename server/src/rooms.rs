use axum::{
    extract::{Path, Query, State},
    http::{header::HOST, HeaderMap, StatusCode},
    Json,
};
use base64::Engine;
use chrono::Utc;
use delonix_meet_application::{
    room_activity::RoomActivityService,
    room_entry::{self, RoomEntryService},
    rooms::{from_dto, to_dto, RoomsService},
};
use delonix_meet_core::{page::PageRequest, DomainError};
pub use delonix_meet_domain::conferencing::room_access::RoomAccess;
use delonix_meet_domain::conferencing::{
    call_quality::CallMeter,
    room::{self, NewRoom, RoomRepository, RoomRights},
    room_access::{EntryDesk, EntryPass, RoomAccessRepository, RoomOptions},
    room_chat::RoomDoor,
};
pub use delonix_meet_facade::ringing::{InviteReq, InviteResp};
use delonix_meet_facade::room_activity::{ChatMessage, QosSample, TimingsReq};
pub use delonix_meet_facade::rooms::{CreateRoomReq, PatchRoomReq, Room, RoomEntrance, RoomPage};
use delonix_meet_facade::{room_activity::RoomActivity, rooms::Rooms};
use delonix_meet_store::conferencing::{
    call_quality::PgCallMeasurements, room_access::PgRoomAccess, room_chat::PgChatHistory,
    rooms::PgRooms,
};
use hmac::{Hmac, Mac};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha1::Sha1;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    auth::{sign_jwt, AuthUser, Claims},
    entry::RoomCaller,
    error::ApiError,
    seiva_ports::AuditTrail,
    AppState,
};

/// Documentação OpenAPI das rotas deste módulo (`openapi.rs` junta-as).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        room_waiting,
        list_my_rooms,
        create_room,
        get_room,
        room_entrance,
        delete_room,
        patch_room,
        join_room,
        ice_servers,
        room_chat,
        invite_to_room,
        post_timings,
        post_qos
    ),
    components(schemas(
        Room,
        RoomEntrance,
        RoomPage,
        CreateRoomReq,
        PatchRoomReq,
        JoinRoomResp,
        ChatMessage,
        InviteReq,
        InviteResp,
        TimingsReq,
        QosSample
    ))
)]
pub struct ApiDoc;

/// Meet-style room code: `abc-defg-hij`, unambiguous lowercase letters.
pub fn generate_room_code() -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz";
    let mut rng = rand::thread_rng();
    let mut part = |len: usize| -> String {
        (0..len)
            .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
            .collect()
    };
    format!("{}-{}-{}", part(3), part(4), part(3))
}

pub(crate) use delonix_meet_domain::scheduling::session_options::room_format as room_format_for_meeting;

/// O que o gravador do servidor tem de cumprir nesta sala (migração 0059).
pub(crate) async fn set_recording_options(
    db: &sqlx::PgPool,
    room_id: Uuid,
    auto_record: bool,
    record_quality: Option<&str>,
) -> Result<(), ApiError> {
    let rooms = access(db);
    Ok(rooms
        .set_recording(room_id, auto_record, record_quality)
        .await?)
}

/// Cria uma sala (com retry em colisão de código). Reutilizado pelo endpoint
/// e pelo arranque de reuniões agendadas.
pub async fn insert_room(
    db: &sqlx::PgPool,
    owner_id: Uuid,
    name: &str,
    topology: &str,
    waiting_room: bool,
    e2ee: bool,
    format: &str,
) -> Result<Room, ApiError> {
    let new = NewRoom {
        owner_id,
        name: name.into(),
        topology: topology.into(),
        waiting_room,
        e2ee,
        format: format.into(),
    };
    Ok(to_dto(rooms(db).insert(&new).await?))
}

/// As opções de sessão de uma reunião passam à sala dela (R184): sala de
/// espera, formato, gravação automática e a qualidade pedida ao gravador.
/// Chamado na criação pela v1 e nos `PATCH` da BFF e da v1 (o `start` da BFF
/// cria a sala já com elas).
pub(crate) async fn apply_session_options(
    db: &sqlx::PgPool,
    room_code: &str,
    options: &crate::meetings::SessionOptions,
) -> Result<(), ApiError> {
    let options = RoomOptions {
        waiting_room: options.waiting_room,
        format: room_format_for_meeting(&options.format).into(),
        auto_record: options.auto_record,
        record_quality: options.record_quality.clone(),
    };
    Ok(access(db).apply_options(room_code, &options).await?)
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListRoomsQuery {
    /// 1–100, omissão 50.
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

pub(crate) fn rooms(db: &sqlx::PgPool) -> PgRooms {
    PgRooms {
        db: db.clone(),
        new_code: generate_room_code,
    }
}

struct Rights<'a>(&'a AppState);

#[async_trait::async_trait]
impl RoomRights for Rights<'_> {
    async fn ensure_may_create(&self, user_id: Uuid) -> Result<(), DomainError> {
        let checked = crate::org::require_session_create(self.0, user_id, None).await;
        checked.map_err(crate::sessions::to_domain)
    }
}

fn service(state: &AppState) -> RoomsService<PgRooms, Rights<'_>, AuditTrail> {
    RoomsService {
        rooms: rooms(&state.db),
        rights: Rights(state),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// As salas de que a pessoa autenticada é DONA, da mais recente para a mais
/// antiga.
///
/// Não é «as salas da organização»: a tabela `rooms` não tem `org_id` — a dona
/// de uma sala é uma pessoa (`owner_id`). Uma vista de organização precisa
/// primeiro dessa decisão de modelo (a quem pertence a sala de quem está em
/// duas organizações), e não se inventa aqui.
#[utoipa::path(
    get, path = "/api/rooms", tag = "rooms",
    security(("session" = [])),
    params(ListRoomsQuery),
    responses(
        (status = 200, body = RoomPage),
        (status = 400, description = "`page_token` corrompido.", body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_my_rooms(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<ListRoomsQuery>,
) -> Result<Json<RoomPage>, ApiError> {
    let page = PageRequest {
        page_size: q.page_size,
        page_token: q.page_token,
    };
    Ok(Json(service(&state).mine(auth.user_id, page).await?))
}

/// Apaga uma sala. Só o DONO, e só quando não leva nada por à frente.
///
/// A tabela `rooms` é a raiz de oito `ON DELETE CASCADE` — gravações, chat,
/// participações, amostras de qualidade, tempos de chamada, sessões de
/// directo, estúdios e canais. Por isso o apagar RECUSA em vez de arrastar:
///
/// - **gravações** — é o artefacto que a pessoa quis guardar, e o ficheiro em
///   disco nem sequer desaparecia com a linha: ficava órfão. É também o que o
///   `DELETE /api/v1/meetings/{id}` já faz (`meetings_v1.rs`), com a diferença
///   de que lá a recusa é silenciosa (`room_deleted: false`) e aqui tem código;
/// - **reunião futura na agenda** — `meetings.room_code` é texto SEM chave
///   estrangeira: apagar a sala deixava a entrada do calendário a apontar para
///   um código morto, e quem a abrisse dava de caras com «sala indisponível»;
/// - **sala pessoal** — é criada pelo sistema e o endereço dela está em
///   assinaturas e convites antigos.
#[utoipa::path(
    delete, path = "/api/rooms/{room_code}", tag = "rooms",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala (`abc-defg-hij`).")),
    responses(
        (status = 204, description = "Apagada."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Quem pede não é o dono da sala.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, description = "Tem gravações, tem reunião futura na agenda, é a sala de um estúdio, ou é a sala pessoal.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn delete_room(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(code): Path<String>,
) -> Result<StatusCode, ApiError> {
    service(&state).delete(auth.user_id, &code).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Cria uma sala; o autenticado fica dono.
#[utoipa::path(
    post, path = "/api/rooms", tag = "rooms",
    security(("session" = [])),
    request_body = CreateRoomReq,
    responses(
        (status = 200, body = Room),
        (status = 400, description = "Nome fora de 1–100, `topology` ou `format` inválidos.", body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn create_room(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<CreateRoomReq>,
) -> Result<Json<Room>, ApiError> {
    Ok(Json(service(&state).create(auth.user_id, req).await?))
}

/// Liga ou desliga a entrada de convidados sem conta. Só o DONO da sala: um
/// colega ou um co-anfitrião não muda a política de convidados — é a decisão
/// de quem a criou.
#[utoipa::path(
    patch, path = "/api/rooms/{room_code}", tag = "rooms",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala (`abc-defg-hij`).")),
    request_body = PatchRoomReq,
    responses(
        (status = 200, body = Room),
        (status = 400, description = "Corpo inválido ou com campos desconhecidos.", body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, description = "Quem pede não é o dono da sala.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn patch_room(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(code): Path<String>,
    Json(req): Json<PatchRoomReq>,
) -> Result<Json<Room>, ApiError> {
    let changed = service(&state).change(auth.user_id, &code, req).await?;
    Ok(Json(changed))
}

/// A sala com este código, se existir. O código é normalizado para minúsculas.
pub(crate) async fn find_room(db: &sqlx::PgPool, code: &str) -> Result<Option<Room>, ApiError> {
    Ok(rooms(db).by_code(code).await?.map(to_dto))
}

async fn room_with(db: &sqlx::PgPool, code: &str) -> Result<Room, ApiError> {
    find_room(db, code).await?.ok_or(ApiError::NotFound)
}

/// A sala com este id (o de um token ou de um bilhete, nunca do cliente).
pub(crate) async fn room_by_id(db: &sqlx::PgPool, id: Uuid) -> Result<Option<Room>, ApiError> {
    Ok(rooms(db).by_id(id).await?.map(to_dto))
}

/// Metadados de uma sala. O código é a credencial: qualquer sessão válida que
/// o conheça lê os metadados (o controlo de entrada faz-se no `join`). O código
/// é normalizado para minúsculas.
#[utoipa::path(
    get, path = "/api/rooms/{room_code}", tag = "rooms",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala (`abc-defg-hij`).")),
    responses(
        (status = 200, body = Room),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_room(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(code): Path<String>,
) -> Result<Json<Room>, ApiError> {
    // O código da sala é a credencial (capability, estilo Meet): quem o conhece
    // pode ver os metadados e pedir para entrar. O controlo de acesso à REUNIÃO
    // ao vivo faz-se no join_room (não-membros vão para a sala de espera).
    let _ = auth;
    Ok(Json(service(&state).show(&code).await?))
}

/// A porta de uma sala, ANTES de qualquer sessão: é o que um ecrã de espera
/// precisa de saber para dizer «esta reunião começa às 15:00» a quem abriu o
/// link na véspera, e para decidir entre pedir o nome (convidado) ou mandar
/// autenticar.
///
/// Pública por construção — quem abre um link partilhado não tem conta, que é
/// precisamente o ponto do link. O que sai daqui é o mínimo da porta: nome,
/// hora e se está aberta. Nunca o dono, os convidados, a organização, nem nada
/// de dentro da sala. O código É a credencial (capability, estilo Meet) e vale
/// o mesmo que já valia em `guest-join`; o travão por IP é o que torna caro
/// adivinhar códigos por aqui.
#[utoipa::path(
    get, path = "/api/rooms/{room_code}/entrance", tag = "rooms",
    params(("room_code" = String, Path, description = "Código da sala (`abc-defg-hij`).")),
    responses(
        (status = 200, body = RoomEntrance),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe"),
        (status = 429, body = crate::openapi::ErrorBody, description = "travão por IP; `Retry-After` em segundos"),
    )
)]
pub async fn room_entrance(
    State(state): State<Arc<AppState>>,
    axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(code): Path<String>,
) -> Result<Json<RoomEntrance>, ApiError> {
    // Travão ANTES de qualquer leitura, como em `guest_join`: é o que torna
    // caro varrer o espaço de códigos por esta rota.
    let ip = crate::rate_limit::client_ip(&headers, addr.ip(), state.config.trusted_proxy_hops);
    state
        .room_entrance_limiter
        .acquire(&ip)
        .map_err(|_| ApiError::RateLimited {
            retry_after_secs: 60,
        })?;
    Ok(Json(service(&state).entrance(&code).await?))
}

/// Autorização de acesso a uma sala com distinção entre entrada direta (agenda/
/// co-anfitrião) e entrada por link (aguarda aprovação). Fecha o buraco de
/// qualquer utilizador entrar em qualquer sala.
pub async fn room_access(
    state: &AppState,
    user_id: Uuid,
    room: &Room,
) -> Result<RoomAccess, ApiError> {
    Ok(room_entry::room_access(&access(&state.db), user_id, &from_dto(room)).await?)
}

/// Concede/revoga a um utilizador o estatuto de co-anfitrião de admissões,
/// persistido para reconexões. Chamado pelo anfitrião via sinalização.
pub async fn set_room_admitter(
    state: &AppState,
    room_id: Uuid,
    user_id: Uuid,
    granted_by: Uuid,
    allowed: bool,
) -> Result<(), ApiError> {
    access(&state.db)
        .set_admitter(room_id, user_id, granted_by, allowed)
        .await?;
    Ok(())
}

/// Compat: só o sinal de acesso (usado onde a distinção direto/espera não importa).
pub async fn can_access_room(
    state: &AppState,
    user_id: Uuid,
    room: &Room,
) -> Result<bool, ApiError> {
    Ok(room_access(state, user_id, room).await?.authorized)
}

/// Resposta do `join`: a sala e o token de sala para o WebSocket.
#[derive(Serialize, utoipa::ToSchema)]
pub struct JoinRoomResp {
    pub room: Room,
    /// JWT de sala (`typ = room`), de curta duração; a única credencial que o
    /// `/ws` aceita. Leva `wait` (vai para a sala de espera) e `adm` (pode admitir).
    pub room_token: String,
    /// `/ws?token=<room_token>`.
    pub ws_path: String,
    /// Existe uma reunião agendada para esta sala (senão é chamada instantânea).
    pub scheduled: bool,
    /// «Como entro nas sessões» de quem entra: o cliente aplica-as (som,
    /// câmara, desfoque, ruído, legendas); `warn_before_recording` é imposto
    /// pelo servidor no início da gravação.
    pub join_preferences: crate::account::JoinPreferencesBody,
}

/// Exchange an access token for a short-lived, signed **room token** — the
/// only credential the signaling WebSocket accepts. Scoped to one room and
/// expiring in minutes, it prevents room hijacking with stolen/old URLs.
///
/// Troca a sessão por um token de sala. Nunca recusa quem tem o código: quem
/// não é dono, convidado na agenda nem co-anfitrião recebe um token com
/// `wait = true` (sala de espera). O código é normalizado para minúsculas.
#[utoipa::path(
    post, path = "/api/rooms/{room_code}/join", tag = "rooms",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala.")),
    responses(
        (status = 200, body = JoinRoomResp),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn join_room(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(code): Path<String>,
) -> Result<Json<JoinRoomResp>, ApiError> {
    let room = room_with(&state.db, &code).await?;
    enter(&state, auth.user_id, auth.session_id, false, room)
        .await
        .map(Json)
}

fn access(db: &sqlx::PgPool) -> PgRoomAccess {
    PgRoomAccess {
        db: db.clone(),
        colleagues: crate::org::sql_active_colleagues,
    }
}

/// Quem é a pessoa que entra, e a assinatura do token dela.
struct Desk<'a>(&'a AppState);

#[async_trait::async_trait]
impl EntryDesk for Desk<'_> {
    fn was_called(&self, room_code: &str, user: Uuid) -> bool {
        self.0.presence.is_invited(room_code, user)
    }

    async fn username(&self, user: Uuid) -> Result<String, DomainError> {
        let user = crate::users::fetch_public(&self.0.db, user).await;
        Ok(user.map_err(crate::sessions::to_domain)?.username)
    }

    async fn is_sso(&self, user: Uuid) -> bool {
        crate::users::is_sso_account(&self.0.db, user).await
    }

    async fn title(&self, owner: Uuid, user: Uuid) -> Option<String> {
        crate::org::title_alongside(self.0, owner, user).await
    }

    fn sign(&self, room: &room::Room, pass: &EntryPass) -> Result<String, DomainError> {
        let now = Utc::now().timestamp();
        let claims = Claims {
            sub: pass.user_id,
            typ: "room".into(),
            iat: now,
            exp: now + self.0.config.room_token_ttl_secs,
            room: Some(room.id),
            name: Some(pass.username.clone()),
            topo: Some(room.topology.clone()),
            owner: room.owner_id == pass.user_id,
            // Sem entrada directa → sala de espera.
            wait: room.waiting_room || !pass.access.direct,
            adm: pass.access.admitter,
            is_bot: false,
            origin: Some(pass.origin.into()),
            title: pass.title.clone(),
            lobby: Some(!pass.access.direct),
            wr: Some(room.waiting_room),
            guest: false,
            embed: pass.embed,
            sid: pass.session,
        };
        sign_jwt(&self.0.config.jwt_secret, &claims).map_err(crate::sessions::to_domain)
    }
}

/// A entrada de uma pessoa COM conta numa sala: regista a participação e
/// assina o token de sala. Um só sítio decide quem entra directo, quem espera
/// e quem admite — pela sessão do Meet (`join_room`) ou por um bilhete de
/// outro produto (`entry::redeem`, sem sessão: `sid` vazio e `embed`).
pub(crate) async fn enter(
    state: &AppState,
    user_id: Uuid,
    sid: Option<Uuid>,
    embed: bool,
    room: Room,
) -> Result<JoinRoomResp, ApiError> {
    let service = RoomEntryService {
        repository: access(&state.db),
        desk: Desk(state),
    };
    let entered = service.enter(user_id, sid, embed, &from_dto(&room)).await?;
    let join_preferences = crate::account::load_join_preferences(&state.db, user_id)
        .await?
        .into();
    Ok(JoinRoomResp {
        room,
        ws_path: format!("/ws?token={}", entered.token),
        room_token: entered.token,
        scheduled: entered.scheduled,
        join_preferences,
    })
}

/// Time-limited TURN credentials (coturn `use-auth-secret` / REST API spec):
/// username = expiry unix ts, password = base64(HMAC-SHA1(secret, username)).
///
/// Configuração ICE para o `RTCPeerConnection`: STUN + TURN com credenciais
/// válidas por 1 hora. Rate-limit por IP (partilha o limitador da v1).
#[utoipa::path(
    get, path = "/api/ice-servers", tag = "rooms",
    security(("session" = [])),
    responses(
        (status = 200, body = serde_json::Value,
         description = "`RTCConfiguration`: `{\"iceServers\": [{\"urls\": [\"stun:…\"]}, {\"urls\": [\"turn:…\"], \"username\": \"<expiry>\", \"credential\": \"<base64>\"}]}`, com `\"iceTransportPolicy\": \"relay\"` só quando o servidor força relay."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 429, description = "Rate-limit por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn ice_servers(
    State(state): State<Arc<AppState>>,
    _auth: AuthUser,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(ice_config(&state, &headers)?))
}

/// A configuração ICE (STUN + TURN com credenciais de 1 h). Partilhada pelo
/// `/api/ice` e pela entrada de convidado, que não tem sessão para o chamar.
//
// O nome do TURN é o do SITE por onde o pedido entrou (`TURN_HOST_BY_HOST`):
// quem abre a sala no `.ao` recebe o TURN do `.ao`. Um nome por pessoa — dois
// URLs para o mesmo relay são duas alocações por browser.
pub(crate) fn ice_config(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<serde_json::Value, ApiError> {
    let turn_host = state
        .config
        .turn_host_for(headers.get(HOST).and_then(|h| h.to_str().ok()));
    let expiry = Utc::now().timestamp() + 3600;
    let username = expiry.to_string();
    let mut mac = Hmac::<Sha1>::new_from_slice(state.config.turn_secret.as_bytes())
        .map_err(ApiError::internal)?;
    mac.update(username.as_bytes());
    let credential = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());

    // Em K8s o SFU é relay-only (pod 10.244.x inalcançável) e o cliente
    // também: ambos só têm candidato relay `coturn_ip:porta`. O "peer" de cada
    // alocação é então o PRÓPRIO IP do coturn (hairpin relay-a-relay), que o
    // coturn nega por omissão (403 Forbidden IP) → `peer rp=0` → vídeo preto.
    // Resolvido no COTURN, não no cliente: `--allowed-peer-ip=<relay-ip>`
    // autoriza o hairpin (ver deploy/run-host-coturn.sh; provado com
    // turnutils: 0% perda p/ o próprio IP com o flag). Mantemos o cliente
    // relay-only — forçá-lo a `all` num host multi-homed gera dezenas de host
    // candidates (explosão de ICE) que inundam o WS e derrubam a ligação.
    let mut cfg = json!({
        "iceServers": [
            { "urls": [format!("stun:{turn_host}")] },
            {
                "urls": [format!("turn:{turn_host}")],
                "username": username,
                "credential": credential,
            }
        ]
    });
    if state.config.force_turn_relay {
        cfg["iceTransportPolicy"] = json!("relay");
    }
    Ok(cfg)
}

// ---------- Chat persistente ----------

struct Door<'a> {
    state: &'a AppState,
    caller: &'a RoomCaller,
}

#[async_trait::async_trait]
impl RoomDoor for Door<'_> {
    async fn ensure_open(&self, room: &room::Room) -> Result<(), DomainError> {
        let to_domain = crate::sessions::to_domain;
        self.caller.ensure_room(room.id).map_err(to_domain)?;
        let room = to_dto(room.clone());
        let may = can_access_room(self.state, self.caller.user_id, &room).await;
        match may.map_err(to_domain)? {
            true => Ok(()),
            false => Err(to_domain(ApiError::Forbidden)),
        }
    }
}

/// Uma entrada mais lenta do que isto conta-se à parte.
const SLOW_JOIN_MS: i32 = 5_000;
/// Abaixo disto, a chamada esteve má.
const POOR_SCORE: i32 = 60;

/// Somas e contagens em vez de médias: o Prometheus tira a média por janela.
impl CallMeter for &crate::metrics::Metrics {
    fn joined(&self, join_ms: i32) {
        crate::metrics::Metrics::bump(&self.join_total);
        self.join_ms_sum
            .fetch_add(u64::try_from(join_ms).unwrap_or(0), Ordering::Relaxed);
        if join_ms > SLOW_JOIN_MS {
            crate::metrics::Metrics::bump(&self.join_slow_total);
        }
    }

    fn sampled(&self, score: Option<i32>) {
        crate::metrics::Metrics::bump(&self.qos_samples_total);
        let Some(score) = score else { return };
        crate::metrics::Metrics::bump(&self.qos_scored_total);
        self.qos_score_sum
            .fetch_add(u64::try_from(score).unwrap_or(0), Ordering::Relaxed);
        if score < POOR_SCORE {
            crate::metrics::Metrics::bump(&self.qos_poor_total);
        }
    }
}

type Activity<'a> = RoomActivityService<
    PgRooms,
    Door<'a>,
    PgChatHistory,
    PgCallMeasurements,
    &'a crate::metrics::Metrics,
>;

fn activity<'a>(state: &'a AppState, caller: &'a RoomCaller) -> Activity<'a> {
    RoomActivityService {
        rooms: rooms(&state.db),
        door: Door { state, caller },
        chat: PgChatHistory {
            db: state.db.clone(),
        },
        measurements: PgCallMeasurements {
            db: state.db.clone(),
        },
        meter: &state.metrics,
    }
}

/// Últimas 200 mensagens de chat de uma sala, da mais antiga para a mais
/// recente (requer autenticação + acesso). As conversas directas só voltam a
/// quem as enviou e a quem as recebeu — o filtro é na consulta, não no cliente.
#[utoipa::path(
    get, path = "/api/rooms/{room_code}/messages", tag = "rooms",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala.")),
    responses(
        (status = 200, body = Vec<ChatMessage>, description = "Ordem cronológica ascendente. As conversas directas só aparecem a quem as enviou e a quem as recebeu."),
        (status = 401, description = "Sessão inválida.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Sem acesso à sala.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn room_chat(
    State(state): State<Arc<AppState>>,
    caller: RoomCaller,
    Path(code): Path<String>,
) -> Result<Json<Vec<ChatMessage>>, ApiError> {
    let activity = activity(&state, &caller);
    Ok(Json(activity.chat(caller.user_id, &code).await?))
}

/// Quem está na sala de espera — para o anfitrião ou co-anfitrião decidir
/// ANTES de entrar na reunião.
///
/// Quem pode: o dono da sala, um co-anfitrião persistido (`room_admitters`), ou
/// quem está AGORA na sala com papel de admitir. Quem tem acesso à sala mas não
/// admite leva `403`; quem nem acesso tem leva `404` (não se confirma nada).
///
/// A fila vive na memória do pod da sala: chama-se com `?room={code}` para o
/// balanceador (hash por `$arg_room`) mandar o pedido a esse pod.
#[utoipa::path(
    get, path = "/api/rooms/{room_code}/waiting", tag = "rooms",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala."), ("room" = Option<String>, Query, description = "O mesmo código: chave de afinidade do balanceador (a fila vive na memória do pod da sala).")),
    responses(
        (status = 200, body = Vec<crate::signaling::WaitingView>, description = "Quem espera, para o anfitrião ou co-anfitrião decidir antes de entrar."),
        (status = 403, body = crate::openapi::ErrorBody, description = "Tem acesso à sala mas não admite."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn room_waiting(
    State(state): State<Arc<AppState>>,
    caller: RoomCaller,
    Path(code): Path<String>,
) -> Result<Json<Vec<crate::signaling::WaitingView>>, ApiError> {
    let room = room_with(&state.db, &code).await?;
    caller.ensure_room(room.id)?;
    let access = room_access(&state, caller.user_id, &room).await?;
    let em_sala = state.hub.user_admits(room.id, caller.user_id);
    if !access.admitter && !em_sala {
        return Err(if access.authorized {
            ApiError::Forbidden
        } else {
            ApiError::NotFound
        });
    }
    Ok(Json(state.hub.waiting_list(room.id)))
}

// ---------- Convidar membros para sala em curso ----------

/// Faz tocar os dispositivos de colegas de organização para a sala em curso.
/// Sem acesso à sala devolve **403**.
#[utoipa::path(
    post, path = "/api/rooms/{room_code}/invitations", tag = "rooms",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala.")),
    request_body = InviteReq,
    responses(
        (status = 200, body = InviteResp),
        (status = 400, description = "`kind` inválido, `targets` fora de 1–50, ou nenhum destinatário válido depois do filtro.", body = crate::openapi::ErrorBody),
        (status = 401, description = "Sessão inválida.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Sem acesso à sala.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn invite_to_room(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(code): Path<String>,
    Json(req): Json<InviteReq>,
) -> Result<Json<InviteResp>, ApiError> {
    let room = room_with(&state.db, &code).await?;

    if !can_access_room(&state, auth.user_id, &room).await? {
        return Err(ApiError::Forbidden);
    }

    let ringing = crate::presence::ringing(&state);
    Ok(Json(ringing.invite(auth.user_id, &room.code, req).await?))
}

/// `POST /api/rooms/{code}/join-timings` — uma vez por sessão.
///
/// Valores limitados a 10 minutos (`ice_restarts`/`reconnects` a 1000) antes
/// de gravar. Sem acesso à sala devolve **403**.
#[utoipa::path(
    post, path = "/api/rooms/{room_code}/join-timings", tag = "rooms",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala.")),
    request_body = TimingsReq,
    responses(
        (status = 204, description = "Amostra aceite."),
        (status = 401, description = "Sessão inválida.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Sem acesso à sala.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn post_timings(
    State(state): State<Arc<AppState>>,
    caller: RoomCaller,
    Path(code): Path<String>,
    Json(t): Json<TimingsReq>,
) -> Result<axum::http::StatusCode, ApiError> {
    let reported = activity(&state, &caller)
        .report_timings(caller.user_id, &code, t)
        .await;
    reported?;
    Ok(StatusCode::NO_CONTENT)
}

/// Recebe uma amostra de qualidade (QoS) do cliente durante a chamada (~1/30s).
/// Alimenta o cartão "Qualidade das chamadas" do admin (org_stats). Valores
/// clampados; autorização igual à do resto da sala (can_access_room).
/// Sem acesso à sala devolve **403**.
#[utoipa::path(
    post, path = "/api/rooms/{room_code}/quality-samples", tag = "rooms",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala.")),
    request_body = QosSample,
    responses(
        (status = 204, description = "Amostra aceite."),
        (status = 401, description = "Sessão inválida.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Sem acesso à sala.", body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn post_qos(
    State(state): State<Arc<AppState>>,
    caller: RoomCaller,
    Path(code): Path<String>,
    Json(s): Json<QosSample>,
) -> Result<axum::http::StatusCode, ApiError> {
    let reported = activity(&state, &caller)
        .report_quality(caller.user_id, &code, s)
        .await;
    reported?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_code_shape() {
        for _ in 0..100 {
            let code = generate_room_code();
            let parts: Vec<&str> = code.split('-').collect();
            assert_eq!(parts.len(), 3);
            assert_eq!(parts[0].len(), 3);
            assert_eq!(parts[1].len(), 4);
            assert_eq!(parts[2].len(), 3);
            assert!(code.chars().all(|c| c.is_ascii_lowercase() || c == '-'));
            // No ambiguous letters.
            assert!(!code.contains('l') && !code.contains('o'));
        }
    }

    #[test]
    fn room_codes_are_random() {
        let a = generate_room_code();
        let b = generate_room_code();
        assert_ne!(a, b);
    }
}
