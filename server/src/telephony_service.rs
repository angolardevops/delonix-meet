//! Telefonia — serviço partilhado (ADR-0009). É a ÚNICA implementação das
//! regras que mais de uma superfície usa: o ecrã de telefonia (frente C) e os
//! canais na sala (frente D) chamam estas funções; nenhuma volta a ler o plano
//! de marcação ou a falar com o FreeSWITCH por conta própria.
//!
//! Contrato para a frente D: `notas-ui-template/contrato-telefonia.md`.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use delonix_meet_application::{
    dial_plan::{self, ResolvedNumber},
    outbound_calls::{never_left, CallAllowance, OutboundCallService},
};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    money::Money,
    number::mask,
    outbound_calls::{CallPurpose, CallStep, OutboundCallRepository},
    ports::{
        AfterAnswer, CallEvent, CallEventSink, CallOriginator, PortError, SipControl, SmsGateways,
        SmsQueued, SmsSendRequest,
    },
    routing::{Numbering, RoutingRepository, Trunk},
};
use delonix_meet_facade::outbound_calls::OutboundCall;
use delonix_meet_store::telephony::{outbound_calls::PgOutboundCalls, routing::PgRouting};
use uuid::Uuid;

use crate::{error::ApiError, seiva_ports::AuditTrail, AppState};

/// Os adaptadores montados a partir da configuração. `None` = infraestrutura
/// não configurada nesta instalação.
#[derive(Clone, Default)]
pub struct Adapters {
    pub sip: Option<Arc<dyn SipControl>>,
    pub originator: Option<Arc<dyn CallOriginator>>,
    /// Os gateways que o FreeSWITCH tem de reler, e se já há quem os leve.
    pub gateway_refresh: Arc<GatewayRefresh>,
}

/// A fila dos avisos «este tronco mudou» (R300). Um só trabalhador de cada
/// vez: sem ela cada pedido de um administrador abria a sua ligação ao ESL e
/// mandava o seu `rescan` — que relê o XML inteiro, aloca um gateway novo e
/// escreve uma linha por gateway de TODAS as organizações. Com ela, mil
/// alterações seguidas dão um `rescan` por intervalo, com os gateways juntos.
#[derive(Default)]
pub struct GatewayRefresh {
    /// (gateways à espera, há um trabalhador vivo)
    inner: std::sync::Mutex<(std::collections::HashSet<String>, bool)>,
}

impl GatewayRefresh {
    /// O intervalo mínimo entre dois `rescan` pedidos por alterações de troncos.
    pub const MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

    fn lock(&self) -> std::sync::MutexGuard<'_, (std::collections::HashSet<String>, bool)> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Põe um gateway na fila. `true` = não havia trabalhador: quem chama
    /// tem de lançar um.
    pub fn enqueue(&self, gateway: String) -> bool {
        let mut g = self.lock();
        g.0.insert(gateway);
        !std::mem::replace(&mut g.1, true)
    }

    /// O lote seguinte; `None` = fila vazia, e o trabalhador dá-se por
    /// terminado no mesmo instante (quem enfileirar a seguir lança outro).
    pub fn next_batch(&self) -> Option<Vec<String>> {
        let mut g = self.lock();
        if g.0.is_empty() {
            g.1 = false;
            return None;
        }
        Some(g.0.drain().collect())
    }
}

impl Adapters {
    pub fn from_config(
        config: &crate::config::Config,
        outbound: &crate::net_guard::Outbound,
    ) -> Self {
        use crate::telephony_esl::{
            EslConfig, FreeswitchOriginator, FreeswitchSipControl, KamailioRpc,
        };
        let esl = config.telephony_esl_addr.as_ref().map(|addr| EslConfig {
            addr: addr.clone(),
            password: config.telephony_esl_password.clone(),
            sofia_profile: config.telephony_sofia_profile.clone(),
        });
        let kamailio = config
            .telephony_kamailio_rpc_url
            .as_ref()
            .map(|url| KamailioRpc {
                url: url.clone(),
                outbound: outbound.clone(),
            });
        let sip: Option<Arc<dyn SipControl>> = if esl.is_some() || kamailio.is_some() {
            Some(Arc::new(FreeswitchSipControl {
                esl: esl.clone(),
                kamailio,
            }))
        } else {
            None
        };
        let originator: Option<Arc<dyn CallOriginator>> =
            esl.map(|esl| Arc::new(FreeswitchOriginator { esl }) as Arc<dyn CallOriginator>);
        Self {
            sip,
            originator,
            gateway_refresh: Arc::default(),
        }
    }
}

// ============================================================
//  Tipos de fronteira
// ============================================================

pub use delonix_meet_facade::call_log::MoneyDto;

pub(crate) fn port_error(e: PortError) -> ApiError {
    delonix_meet_application::telephony_sip::plane_error(e).into()
}

// ============================================================
//  Leitura do que a org configurou
// ============================================================

pub(crate) fn routing(state: &AppState) -> PgRouting {
    PgRouting {
        db: state.db.clone(),
    }
}

pub(crate) fn numbering(state: &AppState) -> Numbering {
    Numbering {
        country_code: state.config.telephony_country_code.clone(),
        national_len: state.config.telephony_national_len,
        emergency_numbers: state.config.telephony_emergency_numbers.clone(),
    }
}

/// Troncos da org pela ordem de encaminhamento.
pub(crate) async fn load_trunks(state: &AppState, org_id: Uuid) -> Result<Vec<Trunk>, ApiError> {
    Ok(routing(state).trunks(org_id).await?)
}

pub(crate) fn mask_number(state: &AppState, number: &str) -> String {
    mask(number, &state.config.telephony_country_code)
}

// ============================================================
//  Resolução de um número (sem ligar)
// ============================================================

/// A mesma resolução para o ecrã, os ramais e o servidor de media.
pub(crate) async fn resolve_number(
    state: &AppState,
    org_id: Uuid,
    number: &str,
) -> Result<ResolvedNumber, ApiError> {
    Ok(dial_plan::resolve_number(&routing(state), &numbering(state), org_id, number).await?)
}

/// Preço por minuto em vigor agora para ligar a `number`.
#[allow(dead_code)] // consumidor: frente D (custo antes de convidar)
pub(crate) async fn estimate_price_per_min(
    state: &AppState,
    org_id: Uuid,
    number: &str,
) -> Result<Option<Money>, ApiError> {
    Ok(resolve_number(state, org_id, number).await?.price_per_min)
}

// ============================================================
//  Ligar para fora
// ============================================================

fn outbound_rows(db: &sqlx::PgPool) -> PgOutboundCalls {
    PgOutboundCalls { db: db.clone() }
}

pub(crate) struct Allowance(Arc<AppState>);

impl CallAllowance for Allowance {
    fn count_call(&self, org: Uuid) -> Result<(), u64> {
        let slot = self.0.telephony_call_limiter.acquire(&org.to_string());
        slot.map_err(|wait| wait.as_secs().max(1))
    }
}

pub(crate) type OutboundCalls =
    OutboundCallService<PgOutboundCalls, PgRouting, Allowance, AuditTrail>;

pub(crate) fn outbound_calls(state: &Arc<AppState>) -> OutboundCalls {
    OutboundCallService {
        calls: outbound_rows(&state.db),
        routing: routing(state),
        allowance: Allowance(state.clone()),
        audit: AuditTrail::new(state.db.clone()),
        numbering: numbering(state),
        sip: state.telephony.sip.clone(),
    }
}

/// Liga para fora pelo plano de marcação. Devolve logo a linha `dialing`; a
/// chamada corre numa tarefa e o resultado fica na mesma linha (e, no fim, no
/// CDR que o FreeSWITCH envia).
pub(crate) async fn place_call(
    state: &Arc<AppState>,
    org_id: Uuid,
    actor_id: Uuid,
    number: &str,
    after_answer: AfterAnswer,
    purpose: CallPurpose,
    listener: Option<Arc<dyn CallEventSink>>,
) -> Result<OutboundCall, ApiError> {
    let originator = state.telephony.originator.clone().ok_or_else(|| {
        DomainError::precondition(
            "telephony.not_configured",
            "sem servidor de media (TELEPHONY_ESL_ADDR) — nenhuma chamada sai desta instalação",
        )
    })?;
    let (placed, req) = outbound_calls(state)
        .place(org_id, actor_id, number, purpose, after_answer)
        .await?;
    let call_id = req.call_id;
    let st = state.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<CallEvent>();
    let sink: Arc<dyn CallEventSink> = Arc::new(RowSink {
        tx,
        extra: listener,
    });
    // Os eventos gravam-se pela ordem, numa só tarefa.
    let calls = outbound_rows(&state.db);
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if let Some(step) = CallStep::of(&ev) {
                if let Err(e) = calls.apply(call_id, &step).await {
                    tracing::error!(call = %call_id, "não consegui gravar o evento da chamada: {e}");
                }
            }
            if matches!(ev, CallEvent::Ended { .. }) {
                break;
            }
        }
    });
    // Se o processo parar a meio, a linha fica `dialing`/`ringing`: o
    // `finish_stale` fecha-a.
    tokio::spawn(async move {
        if let Err(e) = originator.originate(&req, sink).await {
            never_left(&outbound_rows(&st.db), call_id, e.to_string()).await;
        }
    });
    Ok(placed)
}

/// Encaminha os eventos para a fila da linha e para quem mais os quiser.
struct RowSink {
    tx: tokio::sync::mpsc::UnboundedSender<CallEvent>,
    extra: Option<Arc<dyn CallEventSink>>,
}

impl CallEventSink for RowSink {
    fn on_event(&self, call_id: Uuid, event: CallEvent) {
        if let Some(x) = &self.extra {
            x.on_event(call_id, event.clone());
        }
        let _ = self.tx.send(event);
    }
}

/// Linhas `dialing` com mais de 5 minutos: o processo que as seguia morreu.
/// Fecha as chamadas penduradas de TODAS as organizações (trabalho nº5).
///
/// A versão por organização abaixo só corre de handlers de LEITURA: uma chamada
/// que ficou `dialing` sem ninguém abrir o ecrã daquela org ficava assim para
/// sempre, a contar para os limites. Isto corre de um ciclo.
pub(crate) async fn finish_stale_all(db: &sqlx::PgPool) -> Result<u64, DomainError> {
    outbound_rows(db).finish_stale(None).await
}

// ============================================================
//  Custo por sala (frente D)
// ============================================================

/// Custo acumulado das chamadas de uma sala desde `since`, por moeda.
#[allow(dead_code)] // consumidor: frente D (canais na sala)
pub(crate) async fn room_call_costs(
    state: &AppState,
    org_id: Uuid,
    room_code: &str,
    since: DateTime<Utc>,
) -> Result<Vec<Money>, ApiError> {
    let calls = outbound_rows(&state.db);
    Ok(calls.room_costs(org_id, room_code, since).await?)
}

// ============================================================
//  SMS (ADR-0005) pela porta
// ============================================================

#[allow(dead_code)] // adaptador da porta SmsGateways; consumidor: frente D
pub struct QueueSmsGateways {
    pub state: Arc<AppState>,
}

#[async_trait::async_trait]
impl SmsGateways for QueueSmsGateways {
    async fn send(&self, req: &SmsSendRequest) -> Result<SmsQueued, PortError> {
        let sent = crate::sms::sending(&self.state).send_number(req).await;
        sent.map_err(|e| PortError::Rejected(e.message))
    }
}

/// SMS pela fila do ADR-0005, com a mesma regra do `POST /sms/messages`.
#[allow(dead_code)] // consumidor: frente D (SMS com PIN)
pub(crate) async fn send_sms(state: &AppState, req: SmsSendRequest) -> Result<SmsQueued, ApiError> {
    Ok(crate::sms::sending(state).send_number(&req).await?)
}
