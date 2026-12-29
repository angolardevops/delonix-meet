//! Operadoras ligadas — troncos SIP por organização (ADR-0009 §2).
//!
//! - `GET    /api/orgs/{org_id}/telephony/trunks`                       lista pela ordem, com estado MEDIDO
//! - `POST   /api/orgs/{org_id}/telephony/trunks`                       `201` + `Location`
//! - `GET    /api/orgs/{org_id}/telephony/trunks/{trunk_id}`            um tronco, com estado
//! - `PATCH  /api/orgs/{org_id}/telephony/trunks/{trunk_id}`            alteração parcial (password write-only)
//! - `DELETE /api/orgs/{org_id}/telephony/trunks/{trunk_id}`            `204`; `409` se o plano o usa
//! - `PUT    /api/orgs/{org_id}/telephony/trunk-order`                  a ordem inteira («arraste para mudar»)
//! - `GET    /api/orgs/{org_id}/telephony/trunks/{trunk_id}/prices`     histórico de preços
//! - `POST   /api/orgs/{org_id}/telephony/trunks/{trunk_id}/prices`     preço novo (nunca retroactivo)
//! - `GET    /api/orgs/{org_id}/telephony/exchange-rates`               histórico das taxas
//! - `POST   /api/orgs/{org_id}/telephony/exchange-rates`               taxa nova (nunca retroactiva)
//!
//! Só administradores da org (capacidade futura: `telephony.manage`). Um id de
//! outra org e um inexistente dão a mesma resposta (`404`).

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::{header::LOCATION, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use delonix_meet_application::{
    telephony_pricing::TelephonyPricingService, telephony_trunk::TelephonyTrunkService,
};
use delonix_meet_core::{page::PageRequest, DomainError};
use delonix_meet_domain::telephony::{
    ports::{gateway_name, SipSnapshot},
    trunk as rules,
    trunk_config::{Measured, TrunkSurroundings},
};
use delonix_meet_facade::{
    telephony_pricing::{
        CreatePriceReq, CreateRateReq, ExchangeRate, ExchangeRatePage, Price, PriceInput,
        PricePage, TelephonyPricing,
    },
    telephony_trunk::{
        CreateTrunkReq, TelephonyTrunks, Trunk, TrunkOrderReq, TrunkPage, TrunkStatus,
        UpdateTrunkReq,
    },
    Caller,
};
use delonix_meet_store::telephony::{
    pricing::PgPricing, routing::PgRouting, trunk_config::PgTrunks,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    seiva_ports::{AuditTrail, RandomIds},
    telephony_service::MoneyDto,
    AppState,
};

// ============================================================
//  Tipos
// ============================================================

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TrunkListQuery {
    /// 1-100, omissão 50.
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
    /// Janela do ASR em horas (1-720, omissão 24).
    pub asr_window_hours: Option<i64>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct StatusQuery {
    /// Janela do ASR em horas (1-720, omissão 24).
    pub asr_window_hours: Option<i64>,
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        list,
        create,
        get_one,
        update,
        delete,
        put_order,
        list_prices,
        create_price,
        list_rates,
        create_rate
    ),
    components(schemas(
        Trunk,
        TrunkStatus,
        TrunkPage,
        CreateTrunkReq,
        UpdateTrunkReq,
        TrunkOrderReq,
        PriceInput,
        MoneyDto,
        Price,
        PricePage,
        CreatePriceReq,
        ExchangeRate,
        ExchangeRatePage,
        CreateRateReq
    ))
)]
pub struct ApiDoc;

// ============================================================
//  Estado medido
// ============================================================

pub(crate) async fn snapshot_for(
    state: &AppState,
    trunk_ids: &[Uuid],
) -> (Option<SipSnapshot>, Option<&'static str>) {
    let Some(sip) = &state.telephony.sip else {
        return (None, Some("sip_not_configured"));
    };
    let names: Vec<String> = trunk_ids.iter().map(|t| gateway_name(*t)).collect();
    match sip.snapshot(&names).await {
        Ok(s) if s.media.is_some() => (Some(s), None),
        Ok(s) => {
            tracing::warn!(error = ?s.media_error, "estado SIP sem media server");
            (Some(s), Some("sip_status_unavailable"))
        }
        Err(e) => {
            tracing::warn!("estado SIP indisponível: {e}");
            (None, Some("sip_status_unavailable"))
        }
    }
}

struct Surroundings<'a>(&'a AppState);

#[async_trait::async_trait]
impl TrunkSurroundings for Surroundings<'_> {
    async fn check_host(&self, host: &str, port: i32) -> Result<(), DomainError> {
        // A mesma guarda de um URL escrito pelo cliente (sem destinos internos,
        // salvo OUTBOUND_ALLOW_HOSTS). Um nome que ainda não resolve é aceite.
        self.0
            .outbound
            .check_tenant_host_port(host, port.clamp(1, u16::MAX as i32) as u16)
            .await
            .map_err(|e| {
                DomainError::invalid("telephony.trunk_host_refused", e.to_string())
                    .with_field("host", "destino interno ou inválido")
            })
    }

    fn seal_password(&self, trunk: Uuid, plain: &str) -> Result<String, DomainError> {
        let aad = rules::password_aad(&trunk);
        crate::secrets_at_rest::seal(&self.0.config, plain, &aad)
            .map_err(crate::sessions::to_domain)
    }

    async fn measure(&self, trunks: &[Uuid]) -> Measured {
        let (snapshot, unknown_because) = snapshot_for(self.0, trunks).await;
        Measured {
            snapshot,
            unknown_because,
        }
    }

    fn refresh(&self, trunk: Uuid) {
        refresh_gateway(self.0, trunk);
    }
}

fn service(
    state: &AppState,
) -> TelephonyTrunkService<PgTrunks, Surroundings<'_>, RandomIds, AuditTrail> {
    TelephonyTrunkService {
        trunks: PgTrunks {
            db: state.db.clone(),
        },
        world: Surroundings(state),
        ids: RandomIds,
        audit: AuditTrail::new(state.db.clone()),
    }
}

// ============================================================
//  Handlers
// ============================================================

/// Operadoras da org pela ordem de encaminhamento, com estado medido.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/trunks", operation_id = "list_trunks", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), TrunkListQuery),
    responses(
        (status = 200, body = TrunkPage),
        (status = 400, body = crate::openapi::ErrorBody, description = "page_token ou janela inválidos"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "Membro sem papel de admin."),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<TrunkListQuery>,
) -> Result<Json<TrunkPage>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let page = PageRequest {
        page_size: q.page_size,
        page_token: q.page_token,
    };
    let found = service(&state)
        .list(&caller, page, q.asr_window_hours)
        .await?;
    Ok(Json(found))
}

/// Cria uma operadora no FIM da ordem.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/telephony/trunks", operation_id = "create_trunk", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = CreateTrunkReq,
    responses(
        (status = 201, body = Trunk, headers(("Location" = String))),
        (status = 400, body = crate::openapi::ErrorBody, description = "Forma inválida (`telephony.invalid_*`, `telephony.srtp_requires_tls`, `telephony.trunk_host_refused`)."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`telephony.trunk_name_taken`"),
        (status = 422, body = crate::openapi::ErrorBody, description = "`secrets.encryption_unconfigured`: sem chaves não se guarda a password. `telephony.trunk_limit_reached`: a organização já tem o máximo de troncos."),
    )
)]
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<CreateTrunkReq>,
) -> Result<Response, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let trunk = service(&state).create(&caller, req).await?;
    let location = format!("/api/orgs/{org_id}/telephony/trunks/{}", trunk.id);
    Ok((StatusCode::CREATED, [(LOCATION, location)], Json(trunk)).into_response())
}

/// Uma operadora, com estado medido.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/trunks/{trunk_id}", operation_id = "get_trunk", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("trunk_id" = Uuid, Path), StatusQuery),
    responses(
        (status = 200, body = Trunk),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, trunk_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<StatusQuery>,
) -> Result<Json<Trunk>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let found = service(&state)
        .get(&caller, trunk_id, q.asr_window_hours)
        .await?;
    Ok(Json(found))
}

/// Alteração parcial. A password é write-only (`""` apaga-a).
#[utoipa::path(
    patch, path = "/api/orgs/{org_id}/telephony/trunks/{trunk_id}", operation_id = "update_trunk", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("trunk_id" = Uuid, Path)),
    request_body = UpdateTrunkReq,
    responses(
        (status = 200, body = Trunk),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody),
    )
)]
pub async fn update(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, trunk_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateTrunkReq>,
) -> Result<Json<Trunk>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).update(&caller, trunk_id, req).await?))
}

/// Diz ao FreeSWITCH que este tronco mudou: tira o gateway que ele tem e
/// manda-o reler os troncos (`killgw` + `rescan`, pelo ESL). Sem isto um
/// tronco alterado continuava a registar-se com os dados antigos, e um
/// apagado continuava registado na operadora, até alguém reiniciar o
/// FreeSWITCH (R300).
///
/// Não espera pela resposta nem falha o pedido: a base é a verdade, e o
/// FreeSWITCH volta a ler os troncos sozinho de minuto a minuto. Sem ESL
/// configurado não faz nada — fica só esse ciclo, que não tira gateways.
///
/// Os avisos vão para uma fila com UM trabalhador (`GatewayRefresh`): uma
/// ligação ao ESL de cada vez e um `rescan` por intervalo, por muitos pedidos
/// que cheguem.
fn refresh_gateway(state: &AppState, trunk_id: Uuid) {
    use crate::telephony_service::GatewayRefresh;
    use delonix_meet_domain::telephony::ports::PortError;
    let Some(sip) = state.telephony.sip.clone() else {
        return;
    };
    let queue = state.telephony.gateway_refresh.clone();
    if !queue.enqueue(gateway_name(trunk_id)) {
        return; // já há um trabalhador: leva este no lote seguinte
    }
    tokio::spawn(async move {
        while let Some(batch) = queue.next_batch() {
            match sip.restart_registration(&batch).await {
                Ok(()) | Err(PortError::NotConfigured(_)) => {}
                Err(e) => tracing::warn!(
                    gateways = batch.len(), error = %e,
                    "o FreeSWITCH não foi avisado da alteração de troncos — ficam com os dados antigos até reler ou reiniciar"
                ),
            }
            tokio::time::sleep(GatewayRefresh::MIN_INTERVAL).await;
        }
    });
}

/// Apaga uma operadora. `409 telephony.trunk_in_use` se o plano de marcação a usa.
#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/telephony/trunks/{trunk_id}", operation_id = "delete_trunk", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("trunk_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Apagada."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`telephony.trunk_in_use`"),
    )
)]
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, trunk_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    service(&state).delete(&caller, trunk_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A ordem de encaminhamento INTEIRA («arraste para mudar»). Devolve os
/// troncos pela ordem nova.
#[utoipa::path(
    put, path = "/api/orgs/{org_id}/telephony/trunk-order", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = TrunkOrderReq,
    responses(
        (status = 200, body = TrunkPage),
        (status = 400, body = crate::openapi::ErrorBody, description = "`telephony.invalid_trunk_order`: falta, sobra ou repete um tronco."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn put_order(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<TrunkOrderReq>,
) -> Result<Json<TrunkPage>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).reorder(&caller, req.trunk_ids).await?))
}

// ============================================================
//  Preços (histórico)
// ============================================================

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HistoryQuery {
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

fn pricing(
    state: &AppState,
) -> TelephonyPricingService<PgPricing, PgRouting, RandomIds, AuditTrail> {
    TelephonyPricingService {
        pricing: PgPricing {
            db: state.db.clone(),
        },
        routing: crate::telephony_service::routing(state),
        ids: RandomIds,
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Só um administrador da organização passa daqui (`org.administer`).
async fn admin(state: &AppState, org_id: Uuid, user_id: Uuid) -> Result<Caller, ApiError> {
    crate::org::require_admin_pub(state, org_id, user_id).await?;
    Ok(Caller::verified(user_id, org_id))
}

impl From<HistoryQuery> for PageRequest {
    fn from(q: HistoryQuery) -> Self {
        Self {
            page_size: q.page_size,
            page_token: q.page_token,
        }
    }
}

/// Histórico de preços de uma operadora, do mais recente para o mais antigo.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/trunks/{trunk_id}/prices", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("trunk_id" = Uuid, Path), HistoryQuery),
    responses(
        (status = 200, body = PricePage),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_prices(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, trunk_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<PricePage>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let found = pricing(&state).prices(&caller, trunk_id, q.into()).await?;
    Ok(Json(found))
}

/// Preço novo (histórico: não substitui o anterior, sucede-lhe).
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/telephony/trunks/{trunk_id}/prices", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("trunk_id" = Uuid, Path)),
    request_body = CreatePriceReq,
    responses(
        (status = 201, body = Price, headers(("Location" = String))),
        (status = 400, body = crate::openapi::ErrorBody, description = "`telephony.invalid_amount`, `telephony.invalid_currency`, `telephony.price_backdated`"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "`telephony.price_exists`"),
    )
)]
pub async fn create_price(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, trunk_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<CreatePriceReq>,
) -> Result<Response, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let made = pricing(&state).add_price(&caller, trunk_id, req).await?;
    let location = format!("/api/orgs/{org_id}/telephony/trunks/{trunk_id}/prices");
    Ok((StatusCode::CREATED, [(LOCATION, location)], Json(made)).into_response())
}

// ============================================================
//  Taxas de câmbio (histórico)
// ============================================================

/// Taxas de câmbio para o consumo em Kz.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/telephony/exchange-rates", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), HistoryQuery),
    responses(
        (status = 200, body = ExchangeRatePage),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_rates(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<ExchangeRatePage>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(pricing(&state).rates(&caller, q.into()).await?))
}

/// Taxa nova (nunca retroactiva).
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/telephony/exchange-rates", tag = "telephony",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = CreateRateReq,
    responses(
        (status = 201, body = ExchangeRate, headers(("Location" = String))),
        (status = 400, body = crate::openapi::ErrorBody, description = "`telephony.invalid_rate`, `telephony.invalid_currency`, `telephony.price_backdated`"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody),
    )
)]
pub async fn create_rate(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<CreateRateReq>,
) -> Result<Response, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let made = pricing(&state).add_rate(&caller, req).await?;
    let location = format!("/api/orgs/{org_id}/telephony/exchange-rates");
    Ok((StatusCode::CREATED, [(LOCATION, location)], Json(made)).into_response())
}

/// Todos os troncos da org (até 100) com estado medido — para o resumo do
/// registo SIP.
pub(crate) async fn all_with_status(
    state: &AppState,
    org_id: Uuid,
) -> Result<Vec<Trunk>, ApiError> {
    Ok(service(state).all(org_id).await?)
}
