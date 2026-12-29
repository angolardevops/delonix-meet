//! «Ligar a…» a partir da sala — fatia F1: fazer tocar um RAMAL da própria
//! organização e pôr a perna na sala (`docs/ligar-a-partir-da-sala.md`).
//!
//! - `POST /api/rooms/{room_code}/dial-outs` `{ "extension_id" }` → `202` com o
//!   pedido em `queued`; a chamada corre numa tarefa.
//! - `GET  /api/rooms/{room_code}/dial-outs` → os pedidos da sala, do mais recente.
//! - `POST /api/rooms/{room_code}/dial-outs/{id}/hangup` → cancela enquanto toca,
//!   ou desliga em chamada. Idempotente.
//!
//! Quem pode: o anfitrião ou co-anfitrião da sala (a mesma regra da sala de espera)
//! E quem tem `sessions.dial_out` na organização do ramal — um ramal de outra
//! organização (aquela onde o anfitrião não é membro) responde como se não existisse. Salas E2EE recusam (a ponte não
//! decifra). O estado escreve-o este serviço a partir dos eventos do `originate`
//! (`DialOutStatus::can_go` ignora o que chega fora de ordem); nunca o navegador.
//!
//! Por fazer (e dito na PR): o aviso de gravação ao chamado (D3), o bilhete de
//! identidade para a perna aparecer com o nome do ramal, o varredor que reconcilia
//! `in_call` depois de um reinício, o evento `DialOutUpdated` aos anfitriões (hoje
//! lê-se por `GET`), e a F2 (número externo por tronco).

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use delonix_meet_application::dial_outs::{DialOutService, DialRoom, PlacedCall};
use delonix_meet_core::{page::PageRequest, DomainError};
use delonix_meet_domain::conferencing::dial_outs::{
    DialOutGate, DialOutRepository, ANSWER_TIMEOUT_SECS,
};
use delonix_meet_domain::identity::authorization::{Capability, ResourceScope};
use delonix_meet_domain::telephony::ports::{
    AfterAnswer, CallEvent, CallEventSink, CallOriginator, InternalLeg, OriginateRequest, PortError,
};
use delonix_meet_facade::dial_outs::{CreateDialOutReq, DialOutPage, DialOutView};
use delonix_meet_store::conferencing::dial_outs::PgDialOuts;
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    auth::AuthUser, error::ApiError, rooms::Room, seiva_ports::AuditTrail, sessions::to_domain,
    AppState,
};

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(create, list, hangup),
    components(schemas(CreateDialOutReq, DialOutView, DialOutPage))
)]
pub struct ApiDoc;

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// 1-100, omissão 50.
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

/// A sala pelo código, só para quem a gere (anfitrião ou co-anfitrião). Quem
/// não tem sequer acesso à sala recebe o mesmo `404` que um código inexistente.
async fn room_for_host(state: &AppState, user_id: Uuid, code: &str) -> Result<Room, ApiError> {
    let room = crate::rooms::find_room(&state.db, code)
        .await?
        .ok_or(ApiError::NotFound)?;
    let access = crate::rooms::room_access(state, user_id, &room).await?;
    if !access.admitter && !state.hub.user_admits(room.id, user_id) {
        return Err(if access.authorized {
            ApiError::Forbidden
        } else {
            ApiError::NotFound
        });
    }
    Ok(room)
}

/// Fecha o que ficou a tocar sem fim, em TODAS as salas (trabalho nº5).
///
/// PORQUE EXISTE: a versão por sala abaixo só corre de handlers de LEITURA, e
/// uma chamada pendurada bloqueia o ramal e conta para o limite de concorrência
/// — se ninguém abrir o ecrã daquela sala, fica assim. Isto corre de um ciclo,
/// sem precisar de alguém a olhar.
///
/// Não é uma reivindicação (não há trabalho a levar, só estado a fechar), por
/// isso não passa pela peça das filas: é um `UPDATE` idempotente, e dois nós a
/// corrê-lo ao mesmo tempo fecham as mesmas linhas com o mesmo resultado.
pub(crate) async fn finish_stale_all(db: &sqlx::PgPool) -> Result<u64, DomainError> {
    PgDialOuts { db: db.clone() }.finish_stale(None).await
}

struct Gate(Arc<AppState>);

impl Gate {
    /// O servidor de media e a ponte por onde a perna entra na sala.
    fn media(&self) -> Result<(Arc<dyn CallOriginator>, std::net::SocketAddr), DomainError> {
        let originator = self.0.telephony.originator.clone().ok_or_else(|| {
            DomainError::precondition(
                "dial_out.not_configured",
                "sem servidor de media (TELEPHONY_ESL_ADDR) — nenhuma chamada sai desta instalação",
            )
        })?;
        let bridge = bridge_target(&self.0).ok_or_else(|| {
            DomainError::precondition(
                "dial_out.bridge_not_configured",
                "a ponte telefone↔sala está desligada ou anunciada por um nome (PHONE_BRIDGE_*)",
            )
        })?;
        Ok((originator, bridge))
    }
}

#[async_trait::async_trait]
impl DialOutGate for Gate {
    async fn is_recording(&self, room: Uuid) -> bool {
        self.0.sfu.recording_by(room).await.is_some()
    }

    fn ready(&self) -> Result<(), DomainError> {
        self.media().map(|_| ())
    }

    async fn may_dial(&self, org: Uuid, user: Uuid) -> Result<(), DomainError> {
        let dial_out = Capability::SessionsDialOut;
        let scope = ResourceScope::Organization;
        let granted = crate::org::require_capability(&self.0, org, user, dial_out, scope).await;
        granted.map(|_| ()).map_err(to_domain)
    }

    fn count_call(&self, org: Uuid) -> Result<(), u64> {
        let slot = self.0.telephony_call_limiter.acquire(&org.to_string());
        slot.map_err(|wait| wait.as_secs().max(1))
    }

    async fn sip_domain(&self, org: Uuid) -> Result<String, DomainError> {
        let domain = crate::ramais::sip_domain_for_org(&self.0, org).await;
        domain.map_err(to_domain)
    }

    async fn drop_leg(&self, call_id: Uuid) -> Option<Result<(), PortError>> {
        let originator = self.0.telephony.originator.clone()?;
        Some(originator.hangup(call_id).await)
    }
}

type Service = DialOutService<PgDialOuts, Gate, AuditTrail>;

fn service(state: &Arc<AppState>) -> Service {
    DialOutService {
        calls: PgDialOuts {
            db: state.db.clone(),
        },
        gate: Gate(state.clone()),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Os eventos do `originate` chegam por aqui, pela ordem, numa só tarefa.
struct Sink(tokio::sync::mpsc::UnboundedSender<CallEvent>);

impl CallEventSink for Sink {
    fn on_event(&self, _: Uuid, event: CallEvent) {
        let _ = self.0.send(event);
    }
}

/// `host:porta` da ponte como endereço de socket (o `AfterAnswer::RoomBridge`
/// leva um IP). `None` se a ponte está desligada ou anunciada por um nome.
fn bridge_target(state: &AppState) -> Option<std::net::SocketAddr> {
    let bind = state.config.phone_bridge_sip_bind?;
    if state.config.phone_bridge_freeswitch_ips.is_empty()
        && state.config.phone_bridge_freeswitch_names.is_empty()
    {
        return None; // a ponte recusaria o INVITE (fail-closed)
    }
    crate::voice::bridge_advertise(state, bind).parse().ok()
}

/// Faz tocar um ramal e põe a perna na sala.
#[utoipa::path(
    post, path = "/api/rooms/{room_code}/dial-outs", operation_id = "create_dial_out", tag = "dial-outs",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala."), ("room" = Option<String>, Query, description = "O mesmo código: chave de afinidade do balanceador.")),
    request_body = CreateDialOutReq,
    responses(
        (status = 202, body = DialOutView, description = "A tocar; acompanhar por `GET`."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "Não gere a sala, ou falta `sessions.dial_out`."),
        (status = 404, body = crate::openapi::ErrorBody, description = "Sala ou ramal inexistente (ou de outra organização)."),
        (status = 409, body = crate::openapi::ErrorBody, description = "`dial_out.already_active`: este ramal já está a ser chamado nesta sala."),
        (status = 422, body = crate::openapi::ErrorBody, description = "`dial_out.room_e2ee`, `dial_out.room_recording`, `dial_out.extension_inactive`, `dial_out.not_configured`, `dial_out.bridge_not_configured`."),
        (status = 429, body = crate::openapi::ErrorBody, description = "`dial_out.too_many`, `dial_out.rate_limited`."),
    )
)]
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(code): Path<String>,
    Json(req): Json<CreateDialOutReq>,
) -> Result<(StatusCode, Json<DialOutView>), ApiError> {
    let room = room_for_host(&state, auth.user_id, &code).await?;
    let room = DialRoom {
        id: room.id,
        code: room.code,
        e2ee: room.e2ee,
    };
    let calls = service(&state);
    let call = calls.place(&room, auth.user_id, req.extension_id).await?;
    let (originator, bridge) = calls.gate.media()?;
    let origin = OriginateRequest {
        call_id: call.call_id,
        org_id: call.org_id,
        legs: vec![],
        internal: Some(InternalLeg {
            sip_username: call.sip_username.clone(),
            domain: call.sip_domain.clone(),
        }),
        caller_id: None,
        record: false,
        emergency: false,
        rule_position: None,
        answer_timeout_secs: ANSWER_TIMEOUT_SECS,
        after_answer: AfterAnswer::RoomBridge {
            room_code: room.code,
            bridge_host: bridge.ip(),
            bridge_port: bridge.port(),
            codec: Some("PCMA".into()),
        },
    };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<CallEvent>();
    tokio::spawn(follow(service(&state), call.clone(), rx));
    let (st, ringing) = (state.clone(), call.clone());
    tokio::spawn(async move {
        let calls = service(&st);
        if !calls.start(&ringing).await {
            return;
        }
        // Um ramal móvel com a app morta não tem registo e o `originate` falharia já. Com `PUSH_WAIT_SECS` > 0
        // acorda-se o aparelho e espera-se pelo registo; cancelado entretanto, nem se origina.
        if st.config.push_wait_secs > 0 && !aguardar_aparelho(&st, &calls, &ringing).await {
            return;
        }
        if let Err(e) = originator.originate(&origin, Arc::new(Sink(tx))).await {
            // O ESL em baixo, a ponte inacessível: a pessoa nunca fica «a tocar».
            tracing::warn!(dial_out = %ringing.id, "originate falhou: {e}");
            calls.give_up(&ringing, "media_server_unavailable").await;
        }
    });
    let view = calls.one(room.id, call.id).await?;
    Ok((StatusCode::ACCEPTED, Json(view)))
}

/// Grava os eventos da chamada até ao fim dela.
async fn follow(
    calls: Service,
    call: PlacedCall,
    mut events: tokio::sync::mpsc::UnboundedReceiver<CallEvent>,
) {
    while let Some(ev) = events.recv().await {
        if let Err(e) = calls.on_event(&call, &ev).await {
            tracing::error!(dial_out = %call.id, "não consegui gravar o evento da chamada: {e}");
        }
        if matches!(ev, CallEvent::Ended { .. }) {
            return;
        }
    }
    // O ESL fechou sem um fim (a ligação caiu, passaram 6 h).
    calls.give_up(&call, "esl_lost").await;
}

/// Chamada a um ramal sem registo (ADR-0023): acorda os aparelhos (push) e espera pelo REGISTO, até
/// `PUSH_WAIT_SECS`. Devolve `false` se o pedido foi cancelado entretanto (então não se origina). Em qualquer
/// dúvida — sem Event Socket, o ramal já está registado, ninguém a acordar, o limite por minuto — devolve
/// `true` e a chamada segue como sempre; se o aparelho não acordar a tempo, o `originate` falha como antes.
async fn aguardar_aparelho(state: &Arc<AppState>, calls: &Service, call: &PlacedCall) -> bool {
    let (sip_username, domain) = (call.sip_username.as_str(), call.sip_domain.as_str());
    use crate::voice_devices as aparelhos;
    // Só o «não registado» CERTO acorda: «não sei» (sem ESL, erro) é o comportamento de antes.
    if aparelhos::ramal_registado(state, sip_username, domain).await != Some(false) {
        return true;
    }
    match aparelhos::acordar_ramal(
        state,
        call.org_id,
        call.extension_id,
        &call.extension,
        &call.call_id.to_string(),
        "",
    )
    .await
    {
        Ok(w) if w.awaiting => {}
        _ => return true,
    }
    let fim = std::time::Instant::now()
        + std::time::Duration::from_secs(u64::from(state.config.push_wait_secs));
    while std::time::Instant::now() < fim {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if !calls.still_dialing(call).await {
            return false;
        }
        if aparelhos::ramal_registado(state, sip_username, domain).await == Some(true) {
            return true;
        }
    }
    true
}

/// Os pedidos da sala, do mais recente para o mais antigo.
#[utoipa::path(
    get, path = "/api/rooms/{room_code}/dial-outs", operation_id = "list_dial_outs", tag = "dial-outs",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala."), ("room" = Option<String>, Query, description = "O mesmo código: chave de afinidade do balanceador."), ListQuery),
    responses(
        (status = 200, body = DialOutPage),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(code): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Json<DialOutPage>, ApiError> {
    let room = room_for_host(&state, auth.user_id, &code).await?;
    let page = PageRequest {
        page_size: q.page_size,
        page_token: q.page_token,
    };
    Ok(Json(service(&state).list(room.id, page).await?))
}

/// Cancela enquanto toca, ou desliga em chamada. Idempotente: um pedido já
/// terminado devolve-se como está.
#[utoipa::path(
    post, path = "/api/rooms/{room_code}/dial-outs/{dial_out_id}/hangup", tag = "dial-outs",
    security(("session" = [])),
    params(("room_code" = String, Path), ("dial_out_id" = Uuid, Path), ("room" = Option<String>, Query, description = "O mesmo código: chave de afinidade do balanceador.")),
    responses(
        (status = 200, body = DialOutView),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "`dial_out.not_configured`"),
        (status = 503, body = crate::openapi::ErrorBody, description = "O servidor de media não respondeu ao desligar."),
    )
)]
pub async fn hangup(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((code, id)): Path<(String, Uuid)>,
) -> Result<Json<DialOutView>, ApiError> {
    let room = room_for_host(&state, auth.user_id, &code).await?;
    let media_ready = state.telephony.originator.is_some();
    let calls = service(&state);
    let view = calls.hangup(room.id, auth.user_id, id, media_ready).await?;
    Ok(Json(view))
}

/// Quem é a chamada `call_id` que a sala fez tocar: o nome do ramal (a etiqueta, ou o
/// nome da pessoa) e a pessoa. `None` se não há dial-out desta sala com esse id.
pub async fn caller_of_call(
    db: &sqlx::PgPool,
    call_id: Uuid,
    room_code: &str,
) -> Option<crate::voice_caller::CallerIdentity> {
    let calls = PgDialOuts { db: db.clone() };
    let row = calls
        .callee(call_id, room_code)
        .await
        .map_err(|e| tracing::warn!(error = %e, "dial-out: não consegui saber quem é a chamada"))
        .ok()
        .flatten();
    row.map(
        |(display_name, member_id)| crate::voice_caller::CallerIdentity {
            display_name,
            member_id,
        },
    )
}
