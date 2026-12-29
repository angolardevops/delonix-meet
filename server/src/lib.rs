//! Delonix Meet — biblioteca do servidor.
//!
//! O binário (`main.rs`) só chama [`run`]. Tudo o resto vive aqui para que os
//! testes de integração em `tests/` possam montar o router e o estado sem
//! arrancar um processo (ADR-0004 §6, passo 1).

mod account;
mod actions;
mod ai;
mod ai_studio;
mod apikeys;
mod approvals;
mod audit;
mod auth;
mod broadcast;
pub mod config;
mod crypto;
pub mod data_exports;
mod diagrams;
mod dial_outs;
mod directory;
mod dlp;
mod domain_verify;
mod dubbing;
mod email_verification;
mod entry;
mod error;
mod extension_pin;
mod extension_provisioning;
mod fair_slots;
pub mod grpc;
mod guests;
mod live_pages;
mod mail;
mod mcp;
mod media_probe;
mod meeting_invite_mail;
mod meetings;
mod meetings_v1;
mod metrics;
mod mfa;
mod mls;
pub mod net_guard;
mod net_probe;
pub mod nodes;
mod notifications;
mod password_recovery;
// `pub` de propósito: o cliente está completo mas o gravador ainda não o chama
// (ADR-0020). Deixá-lo privado dava `dead_code` em metade dos métodos, e a
// resposta a isso seria um `#[allow]` — que é esconder, não resolver.
mod invitation_mail;
mod jobs;
mod legal_holds;
mod oauth;
pub mod objectos;
mod odoo;
mod odoo_sso;
pub mod openapi;
mod org;
mod org_mail;
mod passkeys;
mod phone_bridge;
mod presence;
mod pubsub;
mod ramais;
mod rate_limit;
mod recorder;
mod recording_artifacts;
mod recording_captions;
mod recording_chapters;
mod recording_clips;
mod recording_meta;
mod recordings;
mod redis_state;
mod roles;
mod room_chat;
mod room_tools;
mod rooms;
mod scim;
mod search;
pub mod secrets_at_rest;
mod seiva_ports;
mod sessions;
mod sfu;
#[cfg(test)]
mod sfu_e2e;
mod signaling;
mod sms;
mod sms_notify;
mod sms_smpp;
mod storage;
mod stream_destinations;
mod studio;
mod studio_docs;
mod studio_realtime;
mod telephony_calls;
mod telephony_cdr;
mod telephony_dial_plan;
pub mod telephony_esl;
mod telephony_fs_xml;
mod telephony_service;
mod telephony_sip;
mod telephony_trunks;
mod transcription;
mod tv_broadcasts;
mod tv_capture;
mod tv_channels;
mod ui;
mod usage;
mod users;
mod voice;
mod voice_caller;
mod voice_devices;
mod web_push;
mod webhooks;
mod whiteboards;

/// A volta da fila do resumo da acta, exposta aos testes de integração sem
/// abrir o módulo — pelo mesmo motivo do `webhook_retry_due`.
pub use ai::mom_summary_due;
/// A fila das exportações e a sua reivindicação, expostas aos testes de
/// integração sem abrir o módulo — pelo mesmo motivo do `webhook_retry_due`.
pub use data_exports::run_queue as data_export_run_queue;
pub use delonix_meet_domain::scheduling::minutes::SUMMARY_STALE_AFTER_SECS as MOM_STALE_AFTER_SECS;
pub use dial_outs::caller_of_call as dial_outs_caller_of_call;
/// A varredura de lugares expirados (R91) e o aviso de sala vazia que ela
/// dispara — exposta pelo mesmo motivo: `TestApp` não arranca o cron de
/// `run()`, e esperar por um temporizador real tornaria os testes lentos e
/// pouco deterministas.
pub use live_pages::sweep_orphans as live_pages_sweep_orphans;
/// A espinha do correio, exposta aos testes de integração (D7, ADR-0025): a
/// caixa de saída e as duas filas provam-se contra Postgres real, com um relay
/// que não existe de propósito — o comportamento da fila não depende de haver
/// correio a sair no CI.
pub use mail::{
    enabled as mail_enabled, enqueue as mail_enqueue, send_due as mail_send_due,
    sweep as mail_sweep, Outgoing as MailOutgoing, Purpose as MailPurpose,
};
/// A extensão diária das séries, exposta aos testes de integração.
pub use meetings::extend_recurrence_horizon;
pub use meetings::sweep_expired_seats;
/// A varredura da quarentena, exposta aos testes de integração sem abrir o
/// módulo inteiro (os handlers já não a chamam — ver `meetings::quarantine_sweep`).
pub use meetings::{quarantine_sweep, run_quarantine_sweeper};
/// Onde vivem as pistas ISO de uma gravação, para os testes de integração
/// semearem no MESMO sítio onde a produção escreve. Exposta porque as fixtures
/// construíam `iso-{id}` à mão: uma mudança de layout movia a produção e
/// deixava os testes a semear no caminho antigo, a falhar a apontar para a
/// retenção em vez de para a fixture.
pub use recorder::iso_dir as recording_iso_dir;
/// A retoma das composições abandonadas e as duas varreduras que apagam
/// ficheiros de gravação (migração 0099), expostas aos testes de integração sem
/// abrir o módulo — pelo mesmo motivo do `webhook_retry_due` abaixo.
///
/// As varreduras são o ÚNICO caminho que apaga: não existe rota de `DELETE` de
/// gravação, logo o que elas esquecerem fica no disco para sempre — foi o que
/// aconteceu à pasta `iso-<gravação>`, que a retenção não apagava e para onde o
/// varredor de órfãos não olhava.
pub use recorder::{
    resume_due as recording_resume_due, retention_sweep as recordings_retention_sweep,
    sweep_orphan_segments as recording_sweep_orphan_segments,
};
/// A varredura dos artefactos cuja gravação já não existe (migração 0126).
///
/// Exposta aos testes de integração porque o critério desta frente é um
/// ficheiro AUSENTE do disco e um `SELECT count(*)` a zero — nunca o número que
/// uma varredura devolve. O `purge` NÃO vem: quem o exercita é a retenção, e
/// expor um nome que ninguém chama alarga a superfície pública da crate sem
/// pagar nada (um `pub use` nunca dá `dead_code` a avisar).
pub use recording_artifacts::sweep_orphans as recording_artifacts_sweep_orphans;
/// A varredura dos capítulos automáticos, exposta aos testes de integração sem
/// abrir o módulo — pelo mesmo motivo do `webhook_retry_due`.
pub use recording_chapters::auto_chapters_sweep;
/// Uma volta da fila dos recortes. Exportada para a prova de integração a
/// poder correr sem levantar o `run()` inteiro — como a do resumo da acta.
pub use recording_clips::render_due as recording_clip_render_due;
/// A varredura da retenção do chat, para os testes a poderem correr à mão (o
/// que acontece em produção é o ciclo de fundo do `run()`).
pub use room_chat::retention_sweep as room_chat_retention_sweep;
/// Senta uma perna da ponte telefone↔sala no censo. Exposto para o portão
/// `tests/ivr_identifica_quem_liga.rs`, que não tem um UA SIP.
pub use voice::{discard_caller_ticket, seat_phone_caller};
/// O varredor que revoga no delonix-push os aparelhos de sessões terminadas, exposto aos testes (ADR-0023).
pub use voice_devices::reconcile_delonix;
/// O passo do worker de repetição de webhooks, exposto pelo mesmo motivo.
pub use webhooks::retry_due as webhook_retry_due;
/// O registo transaccional das entregas e o tipo do evento, expostos aos testes
/// de integração: é o que permite provar o nº3 — gravar numa transacção, NÃO
/// enviar (a «morte» do processo), e o evento sair depois pelo varredor.
pub use webhooks::{enqueue as webhook_enqueue, sweep_deliveries, Event as WebhookEvent};

use axum::{
    extract::DefaultBodyLimit,
    http::HeaderValue,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Router,
};
use sqlx::postgres::PgPoolOptions;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tower_http::{cors::CorsLayer, trace::TraceLayer};

/// Limite de corpo por omissão (endpoints JSON). Rotas de upload/quadros
/// sobrepõem este valor com o seu próprio limite.
const DEFAULT_BODY_LIMIT: usize = 1024 * 1024; // 1 MB
const WHITEBOARD_BODY_LIMIT: usize = 12 * 1024 * 1024; // PNG 8MB → base64 ~11MB
/// Corpo máximo do `PUT /api/diagrams/{id}`. O módulo valida o DOCUMENTO em
/// 2 MiB; o pedido leva também o título e a notação, e o JSON escapado é maior
/// do que o que a coluna guarda. Com o limite por omissão do axum (2 MiB) um
/// documento no tecto morria no router com `413` em vez de levar o `400` que
/// diz qual é o tecto.
const DIAGRAM_BODY_LIMIT: usize = 4 * 1024 * 1024;

/// Cabeçalhos de segurança nas respostas da API (defesa-em-profundidade;
/// a CSP completa da SPA é definida no Nginx — ver deploy/nginx-delonix.conf).
async fn security_headers(req: axum::extract::Request, next: middleware::Next) -> Response {
    // Só `/embed` se deixa embeber, e a CSP dele diz por quem (`ui.rs`).
    let embebida = req.uri().path() == ui::EMBED_PATH;
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(
        "X-Content-Type-Options",
        HeaderValue::from_static("nosniff"),
    );
    if !embebida {
        h.insert("X-Frame-Options", HeaderValue::from_static("DENY"));
    }
    h.insert("Referrer-Policy", HeaderValue::from_static("no-referrer"));
    h.insert(
        "Strict-Transport-Security",
        HeaderValue::from_static("max-age=31536000; includeSubDomains"),
    );
    res
}

use config::Config;
use rate_limit::RateLimiter;
use signaling::SignalingHub;

pub struct AppState {
    pub config: Config,
    /// O pod está a DRENAR (recebeu SIGTERM e vai fechar).
    ///
    /// Enquanto está a true: o `/ready` devolve 503 (o K8s tira o pod dos
    /// endpoints do Service, e as entradas NOVAS deixam de chegar aqui), as
    /// salas em curso continuam, e os participantes são avisados para
    /// migrarem. É a diferença entre uma actualização que ninguém nota e uma
    /// que derruba todas as reuniões do pod — que era o comportamento antes.
    pub draining: std::sync::atomic::AtomicBool,
    /// Instante de arranque (para o uptime da status page).
    pub started: std::time::Instant,
    pub db: sqlx::PgPool,
    pub hub: SignalingHub,
    pub sfu: Arc<sfu::SfuState>,
    /// As línguas de dobragem activas por sala (ADR-0030). Vazio é o estado
    /// normal: sem `TTS_URL` nunca se liga nenhuma.
    pub dub: Arc<dubbing::Registo>,
    /// Emissões em directo a decorrer neste pod (ADR-0003).
    pub directos: Arc<broadcast::Registo>,
    /// Páginas de emissão lidas há pouco, para servir segmentos sem ir à base.
    pub live_pages: live_pages::PageCache,
    /// Estúdio de TV: fontes, tally e comandos das salas deste pod (ADR-0014).
    pub studio: studio_realtime::StudioHub,
    /// Resgate de códigos de emparelhamento por IP (rota pública, ADR-0014 §2.1).
    pub studio_pairing_limiter: RateLimiter,
    pub presence: presence::PresenceHub,
    pub auth_limiter: RateLimiter,
    /// Anti-brute-force por conta (email) no login.
    pub login_limiter: RateLimiter,
    /// Rate-limit da API pública v1: balde por chave `dlx_` válida, por IP
    /// sem ela (`rate_limit::v1_bucket`). Partilhado com `/api/ice-servers` (por IP).
    pub v1_limiter: RateLimiter,
    /// Anti-brute-force de PIN no dial-in PSTN (por DID). Só conta falhas.
    pub voice_pin_limiter: RateLimiter,
    /// Envios de SMS por organização (ADR-0005). Um SMS custa dinheiro: é o
    /// travão contra um admin comprometido ou um script descontrolado.
    pub sms_send_limiter: RateLimiter,
    /// Entradas de convidado sem conta, por IP e por sala (ver `guests.rs`).
    /// Travão da porta pública de uma sala (`GET /api/rooms/{code}/entrance`),
    /// por IP. Separado do `guest_ip_limiter` de propósito: ver a porta não
    /// pode gastar o orçamento de ENTRAR por ela.
    pub room_entrance_limiter: RateLimiter,
    pub guest_ip_limiter: RateLimiter,
    pub guest_room_limiter: RateLimiter,
    /// Envios de SMS por utilizador dentro de uma org (chave `org:user`). Com a
    /// política `members`, um membro não esgota sozinho a quota da org.
    pub sms_user_limiter: RateLimiter,
    /// Anti-força-bruta do código MFA na activação e na desactivação (por
    /// conta). Só conta falhas; trava também o código certo (R131).
    pub mfa_limiter: RateLimiter,
    /// Chamadas de saída pela plataforma, por organização (ADR-0009): uma
    /// chamada custa dinheiro e ocupa canais da operadora.
    pub telephony_call_limiter: RateLimiter,
    /// «Ver credenciais» SIP: só conta FALHAS de reautenticação, por conta.
    pub telephony_reveal_limiter: RateLimiter,
    /// Resgate de bilhetes de provisionamento do Linphone, por IP (rota
    /// pública, R278).
    pub provisioning_limiter: RateLimiter,
    /// Portas da telefonia (FreeSWITCH ESL, Kamailio) montadas da configuração.
    pub telephony: telephony_service::Adapters,
    /// Salas de grupo ativas: sala principal -> conjunto de salas filhas.
    pub breakouts: dashmap::DashMap<uuid::Uuid, signaling::BreakoutSet>,
    /// Clientes HTTP de saída, com a guarda anti-SSRF (ver `net_guard`). Os
    /// únicos do servidor: criados uma vez para reutilizar o pool TLS.
    pub outbound: net_guard::Outbound,
    pub redis_bus: Option<Arc<pubsub::PubSubBus>>,
    /// Contadores de observabilidade expostos em `/metrics` (ver metrics.rs).
    pub metrics: Arc<metrics::Metrics>,
    /// WebSockets de cada sessão de conta neste nó — terminar uma sessão
    /// fecha-os (ver `sessions`).
    pub session_kills: sessions::KillRegistry,
    /// Chaves de acesso (ADR-0011). `None` sem `WEBAUTHN_RP_ID`/`_ORIGIN`.
    pub webauthn: Option<Arc<webauthn_rs::prelude::Webauthn>>,
    /// Vagas de composição de gravação (`FFMPEG_MAX_CONCURRENT`): o `ffmpeg`
    /// de uma gravação só arranca com uma vaga. Ver `recorder::wait_for_slot`.
    pub compose_slots: fair_slots::FairSlots,
    /// Vagas de inferência da dobragem ao vivo (`DUBBING_MAX_CONCURRENT`):
    /// frases a traduzir e a sintetizar ao mesmo tempo neste nó.
    pub dub_slots: fair_slots::FairSlots,
}

/// Rotas de máquina e de observação. Com `INTERNAL_BIND_ADDR` vivem SÓ no
/// listener interno (porta que nenhum ingress publica, ADR-0006 §3); sem ele
/// ficam no público, como sempre estiveram — uma instalação existente não perde
/// o IVR por actualizar o binário.
fn internal_routes() -> Router<Arc<AppState>> {
    Router::new()
        // `/metrics` — exposição Prometheus. Só contadores agregados, nenhum
        // dado de inquilino.
        .route("/metrics", get(metrics_handler))
        // API interna de IVR (autenticada por segredo partilhado, usada pela media)
        .route(
            "/internal/v1/voice/ivr/validate",
            post(voice::ivr_validate_pin),
        )
        // O mesmo IVR, quando quem liga é um RAMAL (sem DID): a sala procura-se
        // na organização do ramal autenticado (R273).
        .route(
            "/internal/v1/voice/ivr/validate-extension",
            post(voice::ivr_validate_extension_pin),
        )
        // O mesmo IVR, quando quem liga é a CENTRAL de uma organização: o bordo
        // autenticou-a com a conta SIP dela, e a sala procura-se nessa
        // organização (ADR-0016).
        .route(
            "/internal/v1/voice/ivr/validate-central",
            post(voice::ivr_validate_central_pin),
        )
        // O PIN de um RAMAL (R276): identifica a pessoa, não a sala. Ainda sem
        // consumidor — o Lua do IVR passa a chamá-la no lote seguinte.
        .route(
            "/internal/v1/voice/ivr/verify-extension-pin",
            post(extension_pin::ivr_verify_extension_pin),
        )
        .route("/internal/v1/voice/ivr/cdr", post(voice::ivr_record_cdr))
        // Os ramais, vistos pelo FreeSWITCH: o directório (que devolve o HA1
        // do digest SIP), a resolução de um número marcado e o dialplan por
        // DID. Estiveram no router PÚBLICO como `/api/voice/ivr/*` — a
        // superfície que devolve credenciais SIP a quem tiver o segredo de
        // voz ficava atrás do ingress. Passam para aqui com o resto da
        // máquina (R286); o `xml_curl.conf.xml` e o `ramais_dial.lua` mudam
        // no mesmo commit.
        .route(
            "/internal/v1/voice/ivr/directory",
            post(ramais::ivr_directory),
        )
        .route(
            "/internal/v1/voice/ivr/resolve-extension",
            post(ramais::ivr_resolve_extension),
        )
        .route(
            "/internal/v1/voice/ivr/dialplan-did",
            post(ramais::ivr_dialplan_did),
        )
        // O FreeSWITCH pergunta se há aparelhos a acordar para um ramal sem registo, e o ramal só toca
        // depois de se registar (`ramais_dial.lua`, S-02; ADR-0023).
        .route(
            "/internal/v1/voice/push/wake",
            post(voice_devices::ivr_push_wake),
        )
        // Telefonia (ADR-0009): CDRs do `mod_json_cdr` e configuração do
        // `mod_xml_curl`. Mesmo segredo interno do IVR.
        .route(
            "/internal/v1/telephony/call-records",
            post(telephony_cdr::ingest_handler),
        )
        .route(
            "/internal/v1/telephony/freeswitch-config",
            post(telephony_fs_xml::handler),
        )
        // O bordo (Kamailio) pede o HA1 da conta SIP de uma organização para
        // verificar o digest da central dela (ADR-0016).
        .route(
            "/internal/v1/telephony/edge/sip-account",
            post(telephony_sip::edge_sip_account),
        )
}

/// Router do listener INTERNO (`INTERNAL_BIND_ADDR`).
pub fn build_internal_router(state: Arc<AppState>) -> Router {
    internal_routes()
        .route("/health", get(|| async { "ok" }))
        .layer(DefaultBodyLimit::max(DEFAULT_BODY_LIMIT))
        .layer(middleware::from_fn(error::normalize_error_body))
        .layer(middleware::from_fn(request_id))
        .with_state(state)
}

pub fn build_router(state: Arc<AppState>) -> Router {
    // O mapa destas rotas (e de onde vieram) está em docs/reference/api-routes.md.
    // Uma superfície por público (ADR-0004 §4): BFF (sessão), v1 do inquilino
    // (chave `dlx_`), operador, integrações (Odoo `dlxo_`, agente SMS `dlxg_`) e
    // interna (listener interno).

    // ---- BFF: autenticação (com rate-limit por IP) ----
    let auth_routes = Router::new()
        .route("/register", post(auth::register))
        .route("/login", post(auth::login))
        // Segunda metade do login quando o MFA está activo: troca o desafio
        // de curta duração + o código pelos tokens de sessão.
        .route("/login/mfa", post(auth::mfa_login))
        // A chave de acesso como segundo factor (ADR-0011).
        .route("/login/mfa/passkey-options", post(passkeys::login_options))
        .route("/login/mfa/passkey", post(passkeys::login))
        .route("/refresh", post(auth::refresh))
        .route("/logout", post(auth::logout))
        // SSO / OIDC
        .route("/sso/discovery", get(auth::sso_check))
        .route("/sso/authorize", get(auth::sso_login))
        .route("/sso/callback", get(auth::sso_callback))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit::auth_rate_limit,
        ));

    // ---- Pública do inquilino: /api/v1 (chave `dlx_` com escopos) ----
    let v1_routes = Router::new()
        .route("/organization", get(apikeys::v1_org))
        .route("/rooms", post(apikeys::v1_create_room))
        .route("/rooms/{room_code}", get(apikeys::v1_get_room))
        .route("/rooms/{room_code}/bots", post(apikeys::v1_join_bot_room))
        .route("/rooms/{room_code}/entry-tickets", post(entry::issue))
        .route("/recordings", get(apikeys::v1_recordings))
        // O POST/PATCH/DELETE vive em `meetings_v1.rs`: cria a REUNIÃO (com
        // anfitrião humano e convidados), não só uma sala solta.
        .route(
            "/meetings",
            get(apikeys::v1_meetings).post(meetings_v1::create),
        )
        .route(
            "/meetings/{meeting_id}",
            get(meetings_v1::get_one)
                .patch(meetings_v1::patch)
                .delete(meetings_v1::delete),
        )
        // "Começar agora": faz tocar nos dispositivos dos convidados.
        .route("/meetings/{meeting_id}/ring", post(meetings_v1::ring))
        .route(
            "/meetings/{meeting_id}/minutes",
            get(apikeys::v1_meeting_notes),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit::v1_rate_limit,
        ));

    // ---- Operador: quem opera a plataforma (fora do SDK do inquilino) ----
    // SCIM 2.0 (RFC 7644). Superfície PRÓPRIA, com token próprio (`dlxs_`): a
    // R142 ensinou que um token emitido para uma superfície não pode abrir
    // outra. O caminho base é o que a norma manda, e é o que se dá ao Entra ID
    // ou ao Okta.
    let scim_routes = Router::new()
        .route("/ServiceProviderConfig", get(scim::service_provider_config))
        .route("/ResourceTypes", get(scim::resource_types))
        .route("/Schemas", get(scim::schemas))
        .route("/Users", get(scim::list_users).post(scim::create_user))
        .route(
            "/Users/{user_id}",
            get(scim::get_user)
                .patch(scim::patch_user)
                .put(scim::replace_user)
                .delete(scim::delete_user),
        );

    let operator_routes = Router::new()
        // Provisão de org — segredo de plataforma (a org ainda não existe).
        .route("/organizations", post(apikeys::v1_provision_org))
        // Tenants (organizações já existentes) vistos pelo operador —
        // `/tenants`, não `/organizations`, de propósito: o provisionamento
        // acima autentica por segredo e está declarado público em
        // `scripts/rotas-publicas.txt`; partilhar o caminho com uma rota de
        // sessão fazia `check-route-auth.sh` falhar (o portão compara só por
        // caminho, não por método — refazê-lo está fora do âmbito desta PR).
        .route("/tenants", get(directory::list_operator_organizations))
        // Detalhe de UM tenant, com uso real (lugares e armazenamento
        // ocupados) — as rotas do inquilino exigem membro, o operador não é.
        .route(
            "/tenants/{org_id}",
            get(directory::get_operator_organization),
        )
        // Quotas de plano (grupos/salas/reuniões + dial-in PSTN) — saem da
        // autoridade do inquilino (`PATCH /api/orgs/{org_id}`) para aqui.
        .route(
            "/tenants/{org_id}/quotas",
            axum::routing::put(directory::operator_set_quotas),
        )
        // Armazenamento remoto da plataforma: TrueNAS NFS / Nextcloud WebDAV.
        .route(
            "/storage",
            get(storage::get_storage).put(storage::save_storage),
        )
        .route("/storage/test", post(storage::test_storage))
        .route("/storage/pvc-manifest", get(storage::pvc_manifest))
        // Config de LOGIN da plataforma: esconder «criar organização» e/ou o
        // botão SSO no ecrã de entrada. Era escrita por um admin de tenant
        // (hide_org_creation/hide_sso_button em organizations) e agregada com
        // BOOL_OR sobre todas as orgs — um único tenant escondia-o para toda a
        // plataforma. Migração 0103.
        .route(
            "/login-settings",
            get(odoo::get_login_settings).put(odoo::save_login_settings),
        )
        // Inventário de nós de media (G10).
        .route("/nodes", get(nodes::list))
        // Tecto de lugares por organização (ADR-0008 §7).
        .route(
            "/organizations/{org_id}/seats",
            axum::routing::put(directory::operator_set_seats),
        )
        // Tecto de participantes concorrentes por organização, por nó.
        .route(
            "/organizations/{org_id}/concurrency",
            axum::routing::put(directory::operator_set_concurrency),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit::ip_rate_limit,
        ));

    // ---- OAuth 2.1 para clientes MCP (ADR-0028) ----
    // Pública por desenho: o cliente ainda não existe (`register`), ou a prova
    // é o código mais o PKCE (`token`, `revoke`). O ecrã de consentimento é da
    // web e exige sessão — as duas rotas que decidem (`authorization-info` e
    // `authorizations`) levam `AuthUser` e estão no BFF, não aqui.
    let oauth_routes = Router::new()
        .route("/register", post(oauth::register))
        .route("/authorize", get(oauth::authorize))
        .route("/token", post(oauth::token))
        .route("/revoke", post(oauth::revoke))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit::auth_rate_limit,
        ));

    // ---- Integração Odoo (módulo nk_delonix_meet, token `dlxo_`) ----
    let odoo_integration_routes = Router::new()
        .route("/provision", post(odoo::provision))
        .route("/users", get(odoo::list_users))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit::ip_rate_limit,
        ));

    // ---- Agente de SMS por USB (token `dlxg_`, ADR-0005) ----
    let sms_agent_routes = Router::new()
        .route("/devices", axum::routing::put(sms::agent_put_devices))
        .route("/claim", post(sms::agent_claim))
        .route("/messages/{message_id}/result", post(sms::agent_result));

    // O agente de captura de TV (RFC-0002, ADR-0031): token `dlxtv_`, reporta o
    // inventário da caixa onde os capturadores HDMI estão ligados.
    let tv_agent_routes = Router::new().route("/inputs", put(tv_capture::agent_put_inputs));

    Router::new()
        // LIVENESS: o processo está vivo? Responde `ok` mesmo a drenar — um
        // pod a drenar não deve ser REINICIADO, deve ser deixado terminar.
        .route("/health", get(|| async { "ok" }))
        // READINESS: pode receber tráfego NOVO? Enquanto drena, NÃO.
        .route("/ready", get(readiness))
        .route("/api/status", get(status))
        .route("/api/public/settings", get(odoo::public_settings))
        // Contratos OpenAPI gerados do código (ADR-0006 §3).
        .route("/api/openapi.json", get(openapi::bff_json))
        .route("/api/v1/openapi.json", get(openapi::v1_json))
        .route("/api/operator/v1/openapi.json", get(openapi::operator_json))
        .route("/api/integrations/openapi.json", get(openapi::integrations_json))
        // RFC 8414 e RFC 9728: os clientes MCP procuram-nos na RAIZ, não
        // debaixo de /api — o caminho é parte do contrato.
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth::as_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth::resource_metadata),
        )
        // ---- MCP: a superfície dos agentes (ADR-0027) ----
        // O caminho é literal e não aninhado de propósito: `nest` com uma rota
        // `/` monta `/api/mcp/`, e o contrato (e o portão do OpenAPI) falam de
        // `/api/mcp`. O limite por IP vai no `MethodRouter`, que é o que
        // permite um travão só nesta rota.
        .route(
            "/api/mcp",
            post(mcp::post)
                .get(mcp::get)
                .delete(mcp::delete)
                .layer(middleware::from_fn_with_state(
                    state.clone(),
                    rate_limit::ip_rate_limit,
                )),
        )
        .nest("/api/oauth", oauth_routes)
        .nest("/api/auth", auth_routes)
        .nest("/api/v1", v1_routes)
        .nest("/scim/v2", scim_routes)
        .nest("/api/operator/v1", operator_routes)
        .nest("/api/integrations/odoo/v1", odoo_integration_routes)
        .nest("/api/integrations/sms-agent/v1", sms_agent_routes)
        .nest("/api/integrations/tv-agent/v1", tv_agent_routes)
        // ══════════════════════════════════════════════════════════════════
        //  BFF — o web Delonix (sessão). Contrato instável, OpenAPI em
        //  /api/openapi.json. /api/mls NÃO está registado de propósito: os
        //  handlers eram stubs que respondiam «feito» a qualquer pessoa (R41).
        // ══════════════════════════════════════════════════════════════════
        // ---- Utilizador ----
        .route("/api/users", get(users::search))
        // Pesquisa global, descrição das listas e favoritos (ADR-0007).
        .route("/api/search", get(search::global::search))
        .route("/api/search/schemas", get(search::schemas))
        .route("/api/search/schemas/{resource}", get(search::schema))
        .route(
            "/api/users/me/saved-searches",
            get(search::saved::list).post(search::saved::create),
        )
        .route(
            "/api/users/me/saved-searches/{saved_search_id}",
            get(search::saved::get_one)
                .patch(search::saved::update)
                .delete(search::saved::delete),
        )
        .route("/api/users/me", get(users::me).patch(users::update_me))
        // O ecrã de consentimento e a lista de agentes a que a pessoa disse
        // sim (ADR-0028 §5 e §7). Levam sessão: é a pessoa que decide.
        .route(
            "/api/oauth/authorization-info",
            get(oauth::authorization_info),
        )
        .route("/api/oauth/authorizations", post(oauth::decide))
        .route("/api/users/me/oauth-grants", get(oauth::my_grants))
        .route(
            "/api/users/me/oauth-grants/{grant_id}",
            axum::routing::delete(oauth::revoke_my_grant),
        )
        // Prova do endereço (D7): a pessoa pede o email com sessão; abre o
        // link e a web entrega o token SEM sessão (pode ser outro aparelho).
        .route(
            "/api/users/me/email-verification",
            get(email_verification::status).post(email_verification::request),
        )
        // «A minha sala» (G2).
        .route(
            "/api/users/me/room",
            get(users::my_room).patch(users::update_my_room),
        )
        .route(
            "/api/users/me/room/rotate-code",
            post(users::rotate_my_room_code),
        )
        // «Novo PIN» do dial-in da sala pessoal.
        .route(
            "/api/users/me/room/rotate-pin",
            post(users::rotate_my_room_pin),
        )
        // «A minha conta» (Navegavel3): perfil, fotografia, preferências, guia.
        .route(
            "/api/users/me/profile",
            get(account::get_profile).patch(account::update_profile),
        )
        .route(
            "/api/users/me/avatar",
            get(account::get_my_avatar)
                .put(account::put_avatar)
                .delete(account::delete_avatar)
                .layer(DefaultBodyLimit::max(account::AVATAR_BODY_LIMIT)),
        )
        .route("/api/users/{user_id}/avatar", get(account::get_avatar))
        .route(
            "/api/users/me/join-preferences",
            get(account::get_join_preferences).put(account::put_join_preferences),
        )
        .route(
            "/api/users/me/notification-preferences",
            get(account::get_notification_preferences)
                .put(account::put_notification_preferences),
        )
        .route(
            "/api/users/me/tour",
            get(account::get_tour).patch(account::update_tour),
        )
        .route(
            "/api/users/me/tour/steps/{step_id}",
            axum::routing::put(account::put_tour_step),
        )
        .route("/api/users/me/tour/skip", post(account::skip_tour))
        .route("/api/users/me/tour/restart", post(account::restart_tour))
        // «Os meus dados» (exportação pessoal assíncrona).
        .route(
            "/api/users/me/data-exports",
            get(data_exports::list).post(data_exports::create),
        )
        .route(
            "/api/users/me/data-exports/{export_id}",
            get(data_exports::get_one),
        )
        .route(
            "/api/users/me/data-exports/{export_id}/download-link",
            post(data_exports::download_link),
        )
        .route(
            "/api/users/me/data-exports/{export_id}/content",
            get(data_exports::content),
        )
        .route("/api/users/me/storage-usage", get(usage::my_storage_usage))
        // Terminar as outras sessões e reautenticação (ADR-0011). A lista e o
        // «terminar uma» são as de `account` (mais abaixo).
        .route(
            "/api/users/me/sessions/revoke-others",
            post(sessions::revoke_others),
        )
        .route(
            "/api/users/me/reauthentication",
            post(sessions::reauthenticate),
        )
        // MFA (TOTP, RFC 6238).
        .route("/api/users/me/mfa", get(mfa::estado))
        .route("/api/users/me/mfa/enroll", post(mfa::inscrever))
        .route("/api/users/me/mfa/activate", post(mfa::activar))
        .route("/api/users/me/mfa/disable", post(mfa::desactivar))
        // "A minha conta": sessões activas e exportação dos próprios dados.
        .route("/api/users/me/sessions", get(account::list_sessions))
        .route(
            "/api/users/me/sessions/{session_id}",
            axum::routing::delete(account::revoke_session),
        )
        .route("/api/users/me/export", get(account::export_my_data))
        // Consentimento de SMS da pessoa (contactos / reuniões) e os seus telefones.
        .route(
            "/api/users/me/sms-preferences",
            get(sms::get_preferences).put(sms::put_preferences),
        )
        .route(
            "/api/users/me/mfa/backup-codes/regenerate",
            post(mfa::regenerar_codigos),
        )
        // «Segurança» e chaves de acesso (ADR-0011).
        .route("/api/users/me/security", get(passkeys::security))
        .route(
            "/api/users/me/passkeys",
            get(passkeys::list).post(passkeys::finish_registration),
        )
        .route(
            "/api/users/me/passkeys/begin-registration",
            post(passkeys::begin_registration),
        )
        .route(
            "/api/users/me/passkeys/{passkey_id}",
            get(passkeys::get_one).delete(passkeys::delete),
        )
        // Centro de notificações pessoal (G8).
        .route("/api/users/me/notifications", get(notifications::list))
        .route(
            "/api/users/me/notifications/mark-all-read",
            post(notifications::mark_all_read),
        )
        .route(
            "/api/users/me/notifications/{notification_id}",
            get(notifications::get_one)
                .patch(notifications::update)
                .delete(notifications::delete),
        )
        .route(
            "/api/users/me/missed-calls/acknowledge",
            post(presence::ack_missed_calls),
        )
        // Web Push (A-03, ADR-0032): o toque chega com a aplicação fechada.
        .route("/api/users/me/push", get(web_push::status))
        .route(
            "/api/users/me/push/subscriptions",
            post(web_push::subscribe),
        )
        .route(
            "/api/users/me/push/subscriptions/unsubscribe",
            post(web_push::unsubscribe),
        )
        // ---- Salas ----
        .route(
            "/api/rooms",
            get(rooms::list_my_rooms).post(rooms::create_room),
        )
        .route(
            "/api/rooms/{room_code}",
            get(rooms::get_room)
                .patch(rooms::patch_room)
                .delete(rooms::delete_room),
        )
        // Convidado SEM conta (público por desenho — ver guests.rs e
        // scripts/rotas-publicas.txt): só produz um token de sala que passa
        // SEMPRE pela sala de espera.
        .route(
            "/api/rooms/{room_code}/entrance",
            get(rooms::room_entrance),
        )
        .route(
            "/api/rooms/{room_code}/guest-join",
            post(guests::guest_join),
        )
        // Estado vivo da emissão (G1) — rótulos, bytes, débito. Ver o /live
        // (WebSocket) mais abaixo, que é o que a alimenta.
        .route(
            "/api/rooms/{room_code}/live/status",
            get(broadcast::estado_directo),
        )
        .route("/api/rooms/{room_code}/join", post(rooms::join_room))
        // A sala embebida noutro produto troca aqui o bilhete (ADR-0033).
        .route("/api/entry", post(entry::redeem))
        // Anfitrião/co-anfitrião espreita a sala de espera antes de entrar
        // (`?room={code}` é a chave de afinidade do balanceador).
        .route("/api/rooms/{room_code}/waiting", get(rooms::room_waiting))
        .route("/api/rooms/{room_code}/messages", get(rooms::room_chat))
        // Legal hold (A-08): suspender a retenção por ordem legal.
        .route(
            "/api/orgs/{org_id}/legal-holds",
            get(legal_holds::list).post(legal_holds::create),
        )
        .route(
            "/api/orgs/{org_id}/legal-holds/{hold_id}/release",
            post(legal_holds::release),
        )
        // «Ligar a…» um ramal a partir da sala (`?room={code}` é a chave de
        // afinidade do balanceador: a sala e a ponte vivem no pod que a serve).
        .route(
            "/api/rooms/{room_code}/dial-outs",
            get(dial_outs::list).post(dial_outs::create),
        )
        .route(
            "/api/rooms/{room_code}/dial-outs/{dial_out_id}/hangup",
            post(dial_outs::hangup),
        )
        .route("/api/rooms/{room_code}/invitations", post(rooms::invite_to_room))
        .route("/api/rooms/{room_code}/quality-samples", post(rooms::post_qos))
        // Tempos de estabelecimento (um por sessão) — ver callTimings.ts.
        .route("/api/rooms/{room_code}/join-timings", post(rooms::post_timings))
        // Sondagem de rede da pré-entrada (descarga e subida).
        .route(
            "/api/net-probe",
            get(net_probe::download)
                .post(net_probe::upload)
                .layer(DefaultBodyLimit::max(net_probe::MAX_PROBE_BYTES + 1024)),
        )
        .route(
            "/api/rooms/{room_code}/minutes",
            get(meetings::notes_by_room).put(meetings::save_minutes_by_room),
        )
        .route(
            "/api/rooms/{room_code}/recordings",
            get(recordings::list)
                .post(recordings::upload)
                // Só o upload de gravações pode ser grande.
                .layer(DefaultBodyLimit::max(delonix_meet_domain::content::recording_upload::MAX_BYTES)),
        )
        // /api/ice-servers devolve credenciais TURN de curta duração —
        // rate-limit só por IP, para uma conta não esgotar o relay do coturn.
        .route(
            "/api/ice-servers",
            get(rooms::ice_servers).layer(middleware::from_fn_with_state(
                state.clone(),
                rate_limit::ip_rate_limit,
            )),
        )
        // Tradução de legendas em tempo real via LLM local (ai.rs / Ollama).
        .route("/api/ai/translations", post(ai::translate_caption))
        // ---- Reuniões, agenda e plano de acção 5W2H ----
        // SMTP da própria organização (ADR-0025): o host é escrito por um
        // cliente, logo passa pela guarda de saída ao gravar E ao ligar.
        .route(
            "/api/orgs/{org_id}/mail-settings",
            get(org_mail::get_settings)
                .put(org_mail::put_settings)
                .delete(org_mail::delete_settings),
        )
        .route(
            "/api/orgs/{org_id}/mail-settings/check",
            post(org_mail::check_settings),
        )
        // A caixa de saída, para diagnóstico: sem corpos (o do convite leva o
        // token).
        .route(
            "/api/orgs/{org_id}/mail-messages",
            get(org_mail::list_messages),
        )
        .route("/api/meetings", get(meetings::list).post(meetings::create))
        .route("/api/meetings/check-conflicts", post(meetings::check_conflicts))
        .route(
            "/api/meetings/{meeting_id}",
            get(meetings::get_one)
                .patch(meetings::patch)
                .delete(meetings::delete),
        )
        .route("/api/meetings/{meeting_id}/start", post(meetings::start))
        // Remarcar: método personalizado, e não um campo do PATCH das opções —
        // mudar a hora avisa gente, repõe o lembrete e sobe a revisão do .ics.
        .route(
            "/api/meetings/{meeting_id}/reschedule",
            post(meetings::reschedule),
        )
        .route("/api/meetings/{meeting_id}/calendar.ics", get(meetings::ics))
        .route(
            "/api/meetings/{meeting_id}/minutes",
            get(meetings::minutes).put(meetings::save_minutes),
        )
        // Pede (ou repete) o resumo da acta pelo LLM — `202` com o estado da
        // fila. Custom method sob o sub-recurso `minutes`, como a checklist da
        // `delonix-meet-api` manda para uma acção que não é CRUD.
        .route(
            "/api/meetings/{meeting_id}/minutes/summary",
            axum::routing::post(meetings::request_mom_summary),
        )
        .route("/api/meetings/{meeting_id}/invitees", get(meetings::invitees))
        .route(
            "/api/meetings/{meeting_id}/external-invitees",
            get(meetings::external_invitees).post(meetings::add_external_invitee),
        )
        .route(
            "/api/meetings/{meeting_id}/external-invitees/{email}",
            axum::routing::delete(meetings::remove_external_invitee),
        )
        .route("/api/meetings/{meeting_id}/invitees/me", axum::routing::put(meetings::respond))
        .route(
            "/api/meetings/{meeting_id}/agenda-items",
            get(actions::list_agenda).post(actions::add_agenda_item),
        )
        .route(
            "/api/meetings/{meeting_id}/agenda-items/{item_id}",
            axum::routing::patch(actions::patch_agenda_item)
                .delete(actions::delete_agenda_item),
        )
        .route(
            "/api/meetings/{meeting_id}/action-plan",
            get(actions::get_action_plan).put(actions::upsert_action_plan),
        )
        .route(
            "/api/meetings/{meeting_id}/action-plan/items",
            post(actions::add_action_item),
        )
        .route(
            "/api/meetings/{meeting_id}/action-plan/items/{item_id}",
            axum::routing::patch(actions::patch_action_item)
                .delete(actions::delete_action_item),
        )
        // ---- Gravações ----
        .route("/api/recordings", get(recordings::library))
        .route(
            "/api/recordings/{recording_id}",
            get(recordings::get_metadata).patch(recordings::update),
        )
        .route("/api/recordings/{recording_id}/content", get(recordings::download))
        .route("/api/recordings/{recording_id}/details", get(recordings::details))
        // Gravação ISO (ADR-0014 §2.3): as pistas por fonte. A autorização é a
        // da gravação composta — uma pista é a mesma gravação vista por uma
        // câmara, e levar um ficheiro exige a permissão de download.
        .route("/api/recordings/{recording_id}/tracks", get(recordings::tracks))
        .route(
            "/api/recordings/{recording_id}/tracks/{track_id}/content",
            get(recordings::track_content),
        )
        .route(
            "/api/recordings/{recording_id}/chapters",
            get(recordings::list_chapters).post(recordings::create_chapter),
        )
        .route(
            "/api/recordings/{recording_id}/chapters/{chapter_id}",
            get(recordings::get_chapter)
                .patch(recording_chapters::patch)
                .delete(recordings::delete_chapter),
        )
        // ---- Recortes e shorts (plano do MCP; regras em `content::clip`) ----
        .route(
            "/api/recordings/{recording_id}/clips",
            get(recording_clips::list).post(recording_clips::create),
        )
        .route(
            "/api/recordings/{recording_id}/clips/{clip_id}",
            get(recording_clips::get_one).delete(recording_clips::delete),
        )
        .route(
            "/api/recordings/{recording_id}/clips/{clip_id}/content",
            get(recording_clips::content),
        )
        .route(
            "/api/recordings/{recording_id}/clips/{clip_id}/captions.vtt",
            get(recording_clips::captions),
        )
        .route(
            "/api/recordings/{recording_id}/chapters/generate",
            post(recording_chapters::generate),
        )
        .route(
            "/api/recordings/{recording_id}/chapters/generation",
            get(recording_chapters::generation),
        )
        .route(
            "/api/recordings/{recording_id}/comments",
            get(recordings::list_comments).post(recordings::create_comment),
        )
        .route(
            "/api/recordings/{recording_id}/comments/{comment_id}",
            get(recordings::get_comment)
                .patch(recordings::update_comment)
                .delete(recordings::delete_comment),
        )
        .route(
            "/api/recordings/{recording_id}/shares",
            get(recordings::shares).post(recordings::share),
        )
        .route(
            "/api/recordings/{recording_id}/shares/{user_id}",
            axum::routing::delete(recordings::unshare),
        )
        .route(
            "/api/recordings/{recording_id}/public-link",
            get(recordings::get_link)
                .put(recordings::create_link)
                .delete(recordings::revoke_link),
        )
        .route("/api/public/recordings/{token}", get(recordings::public_share))
        .route(
            "/api/public/recordings/{token}/access",
            post(recordings::public_share_access),
        )
        .route(
            "/api/public/recordings/{token}/content",
            get(recordings::public_share_download),
        )
        // ---- Enriquecimento do leitor (frontend/ui-template-rebuild): publicação,
        // miniatura, visualizações, participantes, transcrição. Sem sobreposição
        // com as rotas de `recordings.rs` acima (essas cobrem metadados/chapters/
        // comments/shares) — ver `recording_meta.rs`.
        .route("/api/recordings/{recording_id}/publish", post(recording_meta::publish))
        .route(
            "/api/recordings/{recording_id}/unpublish",
            post(recording_meta::unpublish),
        )
        .route(
            "/api/recordings/{recording_id}/thumbnail",
            get(recording_meta::thumbnail),
        )
        .route(
            "/api/recordings/{recording_id}/views",
            post(recording_meta::record_view),
        )
        .route(
            "/api/recordings/{recording_id}/participants",
            get(recording_meta::recording_participants),
        )
        .route(
            "/api/rooms/{room_code}/participants",
            get(recording_meta::room_participants),
        )
        .route(
            "/api/recordings/{recording_id}/transcript",
            get(recording_meta::transcript),
        )
        // ---- Legendas por língua (WebVTT) — ver `recording_captions.rs`. ----
        .route(
            "/api/recordings/{recording_id}/captions",
            get(recording_captions::list),
        )
        .route(
            "/api/recordings/{recording_id}/captions/generate",
            post(recording_captions::generate),
        )
        .route(
            "/api/recordings/{recording_id}/captions/{lang}",
            get(recording_captions::get)
                .put(recording_captions::put)
                .patch(recording_captions::patch)
                .delete(recording_captions::delete)
                // Um VTT pode chegar aos 2 MB; em JSON, com escapes, um pouco mais.
                .layer(DefaultBodyLimit::max(recording_captions::MAX_VTT_BYTES * 2)),
        )
        .route(
            "/api/recordings/{recording_id}/captions/{lang}/vtt",
            get(recording_captions::vtt),
        )
        // ---- Diagramas (o modelo EDITÁVEL; o PNG é a biblioteca de quadros) ----
        .route("/api/diagrams", get(diagrams::list))
        .route(
            "/api/diagrams/{diagram_id}",
            get(diagrams::get_one)
                .put(diagrams::save)
                .delete(diagrams::delete)
                // Um diagrama grande é JSON, não imagem: o limite por omissão
                // do axum (2 MiB) é o MESMO tecto que o módulo valida, e sem
                // folga o pedido morria no router com 413 em vez de responder
                // o 400 que diz o que se passa.
                .layer(DefaultBodyLimit::max(DIAGRAM_BODY_LIMIT)),
        )
        // ---- Quadros ----
        .route(
            "/api/whiteboards",
            get(whiteboards::list)
                .post(whiteboards::save)
                .layer(DefaultBodyLimit::max(WHITEBOARD_BODY_LIMIT)),
        )
        .route(
            "/api/whiteboards/{whiteboard_id}",
            get(whiteboards::get_one).delete(whiteboards::delete),
        )
        .route("/api/whiteboards/{whiteboard_id}/image", get(whiteboards::png))
        // URL assinado da imagem (G11): o `<img>` carrega-o sem sessão.
        .route(
            "/api/whiteboards/{whiteboard_id}/signed-url",
            post(whiteboards::signed_url),
        )
        .route(
            "/api/whiteboards/{whiteboard_id}/public-link",
            axum::routing::put(whiteboards::set_share),
        )
        .route(
            "/api/public/whiteboards/{token}/image",
            get(whiteboards::shared_png),
        )
        // ---- Organizações ----
        .route("/api/orgs", get(org::my_orgs).post(org::create_org))
        .route(
            "/api/orgs/{org_id}",
            get(org::get_org).patch(org::update_settings),
        )
        .route("/api/orgs/{org_id}/upgrade", post(org::upgrade_org))
        .route("/api/orgs/{org_id}/stats", get(org::org_stats))
        .route(
            "/api/orgs/{org_id}/analytics/quarantine",
            get(meetings::quarantine_analytics),
        )
        .route("/api/orgs/{org_id}/branches", get(org::list_branches).post(org::create_branch))
        .route("/api/orgs/{org_id}/members", get(org::list_employees).post(org::add_employee))
        .route(
            "/api/orgs/{org_id}/members/{user_id}",
            axum::routing::patch(org::update_employee).delete(org::remove_employee),
        )
        // ---- Utilizadores e convites (ADR-0008) ----
        .route("/api/orgs/{org_id}/users", get(directory::list_users))
        .route("/api/search/schemas/users", get(directory::users_schema))
        .route(
            "/api/orgs/{org_id}/users/bulk-actions",
            post(directory::bulk_actions),
        )
        .route("/api/orgs/{org_id}/users/imports", post(directory::import_users))
        .route(
            "/api/orgs/{org_id}/invitations",
            get(directory::list_invitations).post(directory::create_invitation),
        )
        .route(
            "/api/orgs/{org_id}/invitations/{invitation_id}",
            get(directory::get_invitation).delete(directory::revoke_invitation),
        )
        .route(
            "/api/orgs/{org_id}/invitations/{invitation_id}/resend",
            post(directory::resend_invitation),
        )
        // O token é a credencial: rate-limit por IP como no login.
        // Reposição de password: o administrador emite (autenticado,
        // `admin.manage_accounts` e sem escalada), a pessoa usa SEM sessão —
        // está fora da conta. A pública leva o mesmo limite por IP do
        // `/api/invitations/accept`, pela mesma razão: é uma credencial.
        .route(
            "/api/orgs/{org_id}/users/{user_id}/password-reset",
            post(directory::issue_password_reset),
        )
        .route(
            "/api/password-resets/accept",
            post(directory::accept_password_reset).layer(middleware::from_fn_with_state(
                state.clone(),
                rate_limit::auth_rate_limit,
            )),
        )
        // E3: a própria pessoa pede o email de reposição. Pública (está fora da
        // conta), mesmo limite por IP do `accept`, e a mesma resposta para
        // toda a gente — ver `password_recovery`.
        .route(
            "/api/password-resets/request",
            post(password_recovery::request).layer(middleware::from_fn_with_state(
                state.clone(),
                rate_limit::auth_rate_limit,
            )),
        )
        .route(
            "/api/email-verifications/accept",
            post(email_verification::accept).layer(middleware::from_fn_with_state(
                state.clone(),
                rate_limit::auth_rate_limit,
            )),
        )
        .route(
            "/api/invitations/accept",
            post(directory::accept_invitation).layer(middleware::from_fn_with_state(
                state.clone(),
                rate_limit::auth_rate_limit,
            )),
        )
        .route(
            "/api/orgs/{org_id}/departments",
            get(directory::list_departments).post(directory::create_department),
        )
        .route(
            "/api/orgs/{org_id}/departments/{department_id}",
            get(directory::get_department)
                .patch(directory::update_department)
                .delete(directory::delete_department),
        )
        .route("/api/orgs/{org_id}/seats", get(directory::seats))
        .route("/api/orgs/{org_id}/seats/release", post(directory::release_seats))
        .route("/api/orgs/{org_id}/provisioning", get(directory::provisioning))
        .route(
            "/api/orgs/{org_id}/entry-rules",
            get(directory::get_entry_rules).put(directory::put_entry_rules),
        )
        // ---- Papéis e permissões (ADR-0008) ----
        .route("/api/capabilities", get(roles::catalog))
        .route("/api/orgs/{org_id}/roles", get(roles::list_roles).post(roles::create_role))
        .route(
            "/api/orgs/{org_id}/roles/{role_id}",
            get(roles::get_role)
                .patch(roles::update_role)
                .delete(roles::delete_role),
        )
        .route(
            "/api/orgs/{org_id}/roles/{role_id}/duplicate",
            post(roles::duplicate_role),
        )
        .route(
            "/api/orgs/{org_id}/roles/{role_id}/capabilities",
            get(roles::get_capabilities).put(roles::put_capabilities),
        )
        .route("/api/orgs/{org_id}/permission-matrix", get(roles::matrix))
        .route(
            "/api/orgs/{org_id}/authorization/evaluations",
            post(roles::evaluate),
        )
        .route(
            "/api/orgs/{org_id}/members/me/capabilities",
            get(roles::my_capabilities),
        )
        .route(
            "/api/orgs/{org_id}/members/{user_id}/role",
            axum::routing::put(roles::assign_role),
        )
        .route(
            "/api/orgs/{org_id}/sod-rules",
            get(roles::list_sod_rules).post(roles::create_sod_rule),
        )
        .route(
            "/api/orgs/{org_id}/sod-rules/{rule_id}",
            get(roles::get_sod_rule)
                .patch(roles::update_sod_rule)
                .delete(roles::delete_sod_rule),
        )
        .route(
            "/api/orgs/{org_id}/sod-rules/{rule_id}/risk-acceptances",
            post(roles::accept_risk),
        )
        .route("/api/orgs/{org_id}/sod-violations", get(roles::sod_violations))
        .route("/api/orgs/{org_id}/role-conflicts", get(roles::list_role_conflicts))
        .route(
            "/api/orgs/{org_id}/role-conflicts/{conflict_id}/resolve",
            post(roles::resolve_role_conflict),
        )
        .route(
            "/api/orgs/{org_id}/approval-requests",
            get(approvals::list),
        )
        .route(
            "/api/orgs/{org_id}/approval-requests/{request_id}",
            get(approvals::get_one),
        )
        .route(
            "/api/orgs/{org_id}/approval-requests/{request_id}/approve",
            post(approvals::approve),
        )
        .route(
            "/api/orgs/{org_id}/approval-requests/{request_id}/reject",
            post(approvals::reject),
        )
        // IA local do Estúdio (Ollama in-cluster): estado e tarefas sobre a
        // transcrição enviada. Nada se guarda; tecto de tarefas por org.
        .route("/api/orgs/{org_id}/ai/status", get(ai_studio::status))
        .route("/api/orgs/{org_id}/ai/suggestions", post(ai_studio::suggestions))
        .route("/api/orgs/{org_id}/groups", get(org::list_groups).post(org::create_group))
        .route(
            "/api/orgs/{org_id}/meeting-rooms",
            get(org::list_meeting_rooms).post(org::create_meeting_room),
        )
        .route("/api/orgs/{org_id}/audit-events", get(audit::list))
        // Verificação da cadeia de hash: diz se alguém mexeu na trilha.
        .route(
            "/api/orgs/{org_id}/audit-events/verification",
            get(audit::verify),
        )
        .route(
            "/api/orgs/{org_id}/sso",
            get(org::get_sso_config)
                .put(org::upsert_sso_config)
                .delete(org::delete_sso_config),
        )
        .route(
            "/api/orgs/{org_id}/domain-verification",
            get(org::get_domain_verification),
        )
        .route(
            "/api/orgs/{org_id}/domain-verification/check",
            post(org::check_domain_verification),
        )
        .route("/api/orgs/{org_id}/storage-usage", get(usage::org_storage_usage))
        .route("/api/orgs/{org_id}/api-keys", get(apikeys::list).post(apikeys::create))
        .route(
            "/api/orgs/{org_id}/api-keys/{key_id}",
            axum::routing::delete(apikeys::revoke),
        )
        .route("/api/orgs/{org_id}/webhooks", get(webhooks::list).post(webhooks::create))
        .route(
            "/api/orgs/{org_id}/webhooks/{hook_id}",
            get(webhooks::get_one).delete(webhooks::delete),
        )
        .route(
            "/api/orgs/{org_id}/webhooks/{hook_id}/deliveries",
            get(webhooks::list_deliveries),
        )
        .route(
            "/api/orgs/{org_id}/webhooks/{hook_id}/deliveries/{delivery_id}",
            get(webhooks::get_delivery),
        )
        .route(
            "/api/orgs/{org_id}/webhooks/{hook_id}/deliveries/{delivery_id}/redeliver",
            post(webhooks::redeliver),
        )
        .route(
            "/api/orgs/{org_id}/stream-destinations",
            get(stream_destinations::list).post(stream_destinations::create),
        )
        .route(
            "/api/orgs/{org_id}/stream-destinations/{dest_id}",
            get(stream_destinations::get_one)
                .patch(stream_destinations::update)
                .delete(stream_destinations::delete),
        )
        .route(
            "/api/orgs/{org_id}/stream-destinations/{dest_id}/rotate-key",
            post(stream_destinations::rotate_key),
        )
        .route(
            "/api/orgs/{org_id}/tv/channels",
            get(tv_channels::list).post(tv_channels::create),
        )
        .route(
            "/api/orgs/{org_id}/tv/channels/{channel_id}",
            get(tv_channels::get_one)
                .patch(tv_channels::update)
                .delete(tv_channels::delete),
        )
        .route(
            "/api/orgs/{org_id}/tv/capture-agents",
            get(tv_capture::list_agents).post(tv_capture::create_agent),
        )
        .route(
            "/api/orgs/{org_id}/tv/capture-agents/{agent_id}",
            get(tv_capture::get_agent)
                .patch(tv_capture::update_agent)
                .delete(tv_capture::delete_agent),
        )
        .route(
            "/api/orgs/{org_id}/tv/capture-agents/{agent_id}/revoke",
            post(tv_capture::revoke_agent),
        )
        .route(
            "/api/orgs/{org_id}/tv/capture-agents/{agent_id}/inputs",
            get(tv_capture::list_inputs),
        )
        .route(
            "/api/orgs/{org_id}/tv/capture-inputs/{input_id}",
            get(tv_capture::get_input).patch(tv_capture::update_input),
        )
        .route(
            "/api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts",
            get(tv_broadcasts::list).post(tv_broadcasts::request_live),
        )
        .route(
            "/api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts/{broadcast_id}",
            get(tv_broadcasts::get_one),
        )
        .route(
            "/api/orgs/{org_id}/tv/channels/{channel_id}/broadcasts/{broadcast_id}/stop",
            post(tv_broadcasts::request_stop),
        )
        .route(
            "/api/orgs/{org_id}/integrations/odoo",
            get(odoo::get_config).put(odoo::save_config),
        )
        .route(
            "/api/orgs/{org_id}/scim/rotate-token",
            post(scim::rotate_token),
        )
        .route(
            "/api/orgs/{org_id}/integrations/odoo/rotate-token",
            post(odoo::rotate_token),
        )
        // Dial-in PSTN (plano de controlo).
        .route("/api/orgs/{org_id}/voice/rooms", post(voice::create_room))
        .route(
            "/api/orgs/{org_id}/voice/rooms/{voice_room_id}",
            get(voice::get_room),
        )
        .route(
            "/api/orgs/{org_id}/voice/rooms/{voice_room_id}/participants",
            get(voice::list_participants),
        )
        .route(
            "/api/orgs/{org_id}/voice/rooms/{voice_room_id}/close",
            post(voice::close_room),
        )
        .route("/api/orgs/{org_id}/voice/dids", get(voice::list_dids).post(voice::create_did))
        .route("/api/orgs/{org_id}/voice/call-records", get(voice::list_cdr))
        .route("/api/orgs/{org_id}/voice/billing", get(voice::billing_summary))
        // ---- Ramais internos (chamada ramal-a-ramal, Fase 1 — ver ramais.rs) ----
        .route(
            "/api/orgs/{org_id}/extensions",
            get(ramais::list_extensions).post(ramais::create_extension),
        )
        .route(
            "/api/orgs/{org_id}/extensions/{id}",
            axum::routing::patch(ramais::update_extension).delete(ramais::delete_extension),
        )
        .route(
            "/api/orgs/{org_id}/extensions/{id}/regenerate-password",
            post(ramais::regenerate_extension_password),
        )
        // ---- Fase 2: ramal alcançável do PSTN via DID dedicado ----
        .route(
            "/api/orgs/{org_id}/extensions/{id}/did",
            axum::routing::put(ramais::assign_extension_did)
                .delete(ramais::unassign_extension_did),
        )
        // Numeração automática: o intervalo da org e a atribuição em massa (R276).
        .route(
            "/api/orgs/{org_id}/extension-range",
            get(ramais::get_extension_range).put(ramais::put_extension_range),
        )
        .route(
            "/api/orgs/{org_id}/extensions/assign-missing",
            post(ramais::assign_missing_extensions),
        )
        // PIN do ramal (R276). De um ramal da EMPRESA, o administrador gera,
        // escolhe ou limpa; de um ramal de pessoa só limpa — e ela gera o seu
        // em `/my-extension`.
        .route(
            "/api/orgs/{org_id}/extensions/{id}/pin",
            axum::routing::put(extension_pin::set_extension_pin)
                .delete(extension_pin::clear_extension_pin),
        )
        .route(
            "/api/orgs/{org_id}/extensions/{id}/regenerate-pin",
            post(extension_pin::regenerate_extension_pin),
        )
        .route(
            "/api/orgs/{org_id}/my-extension",
            get(extension_pin::my_extension),
        )
        .route(
            "/api/orgs/{org_id}/my-extension/pin",
            axum::routing::put(extension_pin::set_my_pin),
        )
        .route(
            "/api/orgs/{org_id}/my-extension/regenerate-pin",
            post(extension_pin::regenerate_my_pin),
        )
        // QR de provisionamento do Linphone (R278): emite-se com sessão…
        .route(
            "/api/orgs/{org_id}/my-extension/provisioning-ticket",
            post(extension_provisioning::issue_my_ticket),
        )
        // Os aparelhos do ramal e o *wake* por push (ADR-0023, S-01): a pessoa regista e desliga os SEUS;
        // o administrador lista e desliga os de qualquer ramal da organização.
        .route(
            "/api/orgs/{org_id}/my-extension/devices",
            get(voice_devices::list_my_devices),
        )
        .route(
            "/api/orgs/{org_id}/my-extension/devices/{device_id}",
            axum::routing::put(voice_devices::put_my_device).delete(voice_devices::delete_my_device),
        )
        .route(
            "/api/orgs/{org_id}/extensions/{id}/devices",
            get(voice_devices::list_extension_devices),
        )
        .route(
            "/api/orgs/{org_id}/extensions/{id}/devices/{device_id}",
            axum::routing::delete(voice_devices::delete_extension_device),
        )
        .route(
            "/api/orgs/{org_id}/extensions/{id}/provisioning-ticket",
            post(extension_provisioning::issue_extension_ticket),
        )
        // …e resgata-se sem ela: a credencial é o token de uso único.
        .route(
            "/api/public/extension-provisioning/{token}",
            get(extension_provisioning::redeem),
        )
        // Telefonia, SIP e SMS (ADR-0009): consola da org (sessão, admin).
        .route(
            "/api/orgs/{org_id}/telephony/trunks",
            get(telephony_trunks::list).post(telephony_trunks::create),
        )
        .route(
            "/api/orgs/{org_id}/telephony/trunks/{trunk_id}",
            get(telephony_trunks::get_one)
                .patch(telephony_trunks::update)
                .delete(telephony_trunks::delete),
        )
        .route(
            "/api/orgs/{org_id}/telephony/trunks/{trunk_id}/prices",
            get(telephony_trunks::list_prices).post(telephony_trunks::create_price),
        )
        .route(
            "/api/orgs/{org_id}/telephony/trunk-order",
            axum::routing::put(telephony_trunks::put_order),
        )
        .route(
            "/api/orgs/{org_id}/telephony/exchange-rates",
            get(telephony_trunks::list_rates).post(telephony_trunks::create_rate),
        )
        .route(
            "/api/orgs/{org_id}/telephony/dial-plan",
            get(telephony_dial_plan::get_plan).put(telephony_dial_plan::put_plan),
        )
        .route(
            "/api/orgs/{org_id}/telephony/dial-plan/test",
            post(telephony_dial_plan::test_number),
        )
        .route(
            "/api/orgs/{org_id}/telephony/sip-settings",
            get(telephony_sip::get_settings).put(telephony_sip::put_settings),
        )
        .route(
            "/api/orgs/{org_id}/telephony/sip-settings/reveal-credentials",
            post(telephony_sip::reveal_credentials),
        )
        .route(
            "/api/orgs/{org_id}/telephony/sip-registration",
            get(telephony_sip::registration),
        )
        .route(
            "/api/orgs/{org_id}/telephony/sip-registration/restart",
            post(telephony_sip::restart_registration),
        )
        .route(
            "/api/orgs/{org_id}/telephony/test-calls",
            get(telephony_calls::list_test_calls).post(telephony_calls::create_test_call),
        )
        .route(
            "/api/orgs/{org_id}/telephony/test-calls/{test_call_id}",
            get(telephony_calls::get_test_call),
        )
        .route(
            "/api/orgs/{org_id}/telephony/call-records",
            get(telephony_calls::list_call_records),
        )
        .route("/api/orgs/{org_id}/telephony/usage", get(telephony_calls::usage))
        .route("/api/orgs/{org_id}/sms/overview", get(sms::overview))
        // Gateway de SMS (ADR-0005): consola da org (sessão, admin).
        .route("/api/orgs/{org_id}/sms/gateways", get(sms::list_gateways).post(sms::create_gateway))
        .route(
            "/api/orgs/{org_id}/sms/gateways/{gateway_id}",
            axum::routing::delete(sms::revoke_gateway),
        )
        .route("/api/orgs/{org_id}/sms/devices", get(sms::list_devices))
        .route("/api/orgs/{org_id}/sms/route", get(sms::get_route).put(sms::put_route))
        // Contactos: telefone por membro e política de quem pode enviar (ADR-0005 §Contactos).
        .route(
            "/api/orgs/{org_id}/members/{user_id}/phone",
            axum::routing::put(sms::put_member_phone),
        )
        .route(
            "/api/orgs/{org_id}/sms/policy",
            get(sms::get_policy).put(sms::put_policy),
        )
        .route("/api/orgs/{org_id}/sms/messages", get(sms::list_messages).post(sms::send_message))
        .route(
            "/api/orgs/{org_id}/sms/messages/{message_id}",
            get(sms::get_message),
        )
        // ---- Tempo real (WebSocket) ----
        .route("/ws", get(signaling::ws_handler))
        // No MESMO prefixo que o socket, para cair no mesmo pod pela afinidade
        // por `$arg_room`: diz PORQUÊ o /ws recusaria, que o handshake não
        // consegue entregar ao browser. Ver `ws_admission_handler`.
        .route("/ws/admission", get(signaling::ws_admission_handler))
        // Directo: o browser empurra a emissão já composta e codificada, e o
        // servidor remultiplexa para RTMP (ADR-0003). Autenticada pelo token de
        // sala na query, como o /ws — um WebSocket não leva cabeçalhos nossos.
        .route("/api/rooms/{room_code}/live", get(broadcast::ws_directo))
        // ---- Páginas de emissão: o link próprio de um directo ----
        .route(
            "/api/orgs/{org_id}/live-pages",
            get(live_pages::list).post(live_pages::create),
        )
        .route(
            "/api/orgs/{org_id}/live-pages/{page_id}",
            axum::routing::patch(live_pages::update).delete(live_pages::delete),
        )
        .route("/api/live/{slug}", get(live_pages::watch))
        .route(
            "/api/live/{slug}/hls/{access}/{run_id}/{file}",
            get(live_pages::media),
        )
        // ---- Estúdio de TV (ADR-0014) ----
        .route(
            "/api/orgs/{org_id}/studios",
            get(studio::list_studios).post(studio::create_studio),
        )
        .route(
            "/api/orgs/{org_id}/studios/{studio_id}",
            get(studio::get_studio)
                .patch(studio::update_studio)
                .delete(studio::delete_studio),
        )
        .route(
            "/api/orgs/{org_id}/studios/{studio_id}/pairing-codes",
            get(studio::list_pairing_codes).post(studio::create_pairing_code),
        )
        .route(
            "/api/orgs/{org_id}/studios/{studio_id}/pairing-codes/{code_id}",
            axum::routing::delete(studio::delete_pairing_code),
        )
        .route("/api/studio-pairings", post(studio::redeem))
        .route(
            "/api/orgs/{org_id}/studios/{studio_id}/sources",
            get(studio::list_sources),
        )
        .route(
            "/api/orgs/{org_id}/studios/{studio_id}/sources/{source_id}",
            get(studio::get_source)
                .patch(studio::update_source)
                .delete(studio::delete_source),
        )
        .route(
            "/api/orgs/{org_id}/studios/{studio_id}/recording-target",
            get(studio::recording_target),
        )
        // Documentos do estúdio (ADR-0014 §5): os SEIS tipos no mesmo contrato,
        // com o tipo no caminho. O `{kind}` é irmão dos segmentos concretos
        // acima (`sources`, `pairing-codes`, `recording-target`) e o matcher do
        // axum dá precedência ao segmento ESTÁTICO — por isso `…/sources` chega
        // às fontes e não ao handler de documentos com `kind = "sources"`.
        // Essa precedência é o que a regressão R250 fixa.
        .route(
            "/api/orgs/{org_id}/studios/{studio_id}/{kind}",
            get(studio_docs::list_documents).post(studio_docs::create_document),
        )
        .route(
            "/api/orgs/{org_id}/studios/{studio_id}/{kind}/{document_id}",
            get(studio_docs::get_document)
                .patch(studio_docs::update_document)
                .delete(studio_docs::delete_document),
        )
        .route(
            "/api/orgs/{org_id}/studios/{studio_id}/{kind}/{document_id}/versions",
            get(studio_docs::list_versions),
        )
        .route("/rtc", get(presence::rtc_handler))
        .merge(if state.config.internal_bind_addr.is_none() {
            internal_routes()
        } else {
            Router::new()
        })
        .fallback({
            let ui_dir = state.config.ui_dir.clone();
            let embed_origins = Arc::new(state.config.embed_origins.clone());
            move |req: axum::extract::Request| async move {
                match ui_dir {
                    Some(dir) => ui::serve(dir, &embed_origins, req).await,
                    None => axum::http::StatusCode::NOT_FOUND.into_response(),
                }
            }
        })
        .layer(DefaultBodyLimit::max(DEFAULT_BODY_LIMIT))
        .layer(middleware::from_fn(security_headers))
        .layer(build_cors(&state))
        // Só regista método + caminho (NUNCA a query — evita gravar os JWT que
        // vão em ?token= nas ligações WebSocket).
        .layer(TraceLayer::new_for_http().make_span_with(
            |req: &axum::http::Request<axum::body::Body>| {
                let request_id = req
                    .headers()
                    .get(REQUEST_ID_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                // O caminho do resgate de um QR do Linphone leva o token (R278).
                tracing::info_span!("http", method = %req.method(), path = %extension_provisioning::redact_path(req.uri().path()), request_id)
            },
        ))
        // Por DENTRO do request_id (o envelope leva o id) e por fora de tudo o
        // resto: apanha também as recusas dos extractores do axum.
        .layer(middleware::from_fn(error::normalize_error_body))
        // Por FORA do trace: o id tem de existir quando o span nasce.
        .layer(middleware::from_fn(request_id))
        .with_state(state)
}

const REQUEST_ID_HEADER: &str = "x-request-id";

/// Dá a cada pedido um identificador: aceita o `X-Request-Id` do proxy (se for
/// curto e só com caracteres seguros — vai parar aos logs) ou gera um. O mesmo
/// id sai no cabeçalho da resposta, no span de log e no envelope de erro.
async fn request_id(mut req: axum::extract::Request, next: middleware::Next) -> Response {
    let id = req
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 64
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    if let Ok(v) = HeaderValue::from_str(&id) {
        req.headers_mut().insert(REQUEST_ID_HEADER, v.clone());
        let mut res = error::REQUEST_ID.scope(id, next.run(req)).await;
        res.headers_mut().insert(REQUEST_ID_HEADER, v);
        return res;
    }
    next.run(req).await
}

/// CORS por allowlist (`CORS_ORIGINS`). Sem origens configuradas: só same-origin
/// em produção; permissive apenas quando DELONIX_ALLOW_INSECURE=1 (dev).
fn build_cors(state: &Arc<AppState>) -> CorsLayer {
    use tower_http::cors::Any;
    if !state.config.cors_origins.is_empty() {
        let origins: Vec<HeaderValue> = state
            .config
            .cors_origins
            .iter()
            .filter_map(|o| o.parse().ok())
            .collect();
        CorsLayer::new()
            .allow_origin(origins)
            .allow_methods(Any)
            .allow_headers(Any)
    } else if state.config.allow_insecure {
        CorsLayer::permissive()
    } else {
        CorsLayer::new() // same-origin: o Nginx serve app e API no mesmo host
    }
}

/// Status público (roadmap "status page"): saúde dos componentes + uptime.
/// `/metrics` — exposição Prometheus (ver metrics.rs). Sem autenticação: só
/// contadores de saúde agregados, nenhum dado de tenant. Em produção, restringir
/// o acesso ao scraper via NetworkPolicy/ingress interno.
async fn metrics_handler(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
) -> impl axum::response::IntoResponse {
    let mut body = state.metrics.render(state.started.elapsed().as_secs());
    body.push_str(&state.sfu.census().await.render());
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
}

/// Estado público da instalação.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct StatusResp {
    /// `ok` | `degraded` (base inacessível).
    pub status: &'static str,
    pub api: bool,
    pub db: bool,
    pub uptime_secs: u64,
    pub version: &'static str,
}

/// Sem autenticação — não expõe dados, só disponibilidade.
#[utoipa::path(
    get, path = "/api/status", tag = "platform",
    responses((status = 200, body = StatusResp))
)]
pub(crate) async fn status(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
) -> axum::Json<StatusResp> {
    let db_ok = sqlx::query("SELECT 1").execute(&state.db).await.is_ok();
    axum::Json(StatusResp {
        status: if db_ok { "ok" } else { "degraded" },
        api: true,
        db: db_ok,
        uptime_secs: state.started.elapsed().as_secs(),
        version: env!("CARGO_PKG_VERSION"),
    })
}

/// Monta o estado partilhado a partir da configuração e de uma pool já
/// migrada: clientes de saída, barramento Redis (opcional), hubs de
/// sinalização e presença, e os subscritores entre nós. Não arranca
/// listeners nem tarefas de fundo — é o que os testes de integração usam
/// para montar o router sobre uma base real.
pub async fn build_state(config: Config, db: sqlx::PgPool) -> Arc<AppState> {
    // Uma chave VAPID mal colada não pode desligar o Web Push em silêncio: o
    // operador configurou-o e julgaria que está ligado.
    if let Err(e) = web_push::validar_config(&config) {
        panic!("{e}");
    }
    // O host do Odoo da plataforma foi declarado pelo operador ao configurá-lo:
    // as orgs criadas a partir dele guardam-no como `odoo_url`, e o login delas
    // passa pelo cliente de inquilino.
    let mut allow_hosts = config.outbound_allow_hosts.clone();
    if let Some(host) = config
        .platform_odoo_url
        .as_deref()
        .and_then(|u| reqwest::Url::parse(u).ok())
        .and_then(|u| u.host_str().map(str::to_string))
    {
        allow_hosts.push(host);
    }
    let outbound = net_guard::Outbound::new(allow_hosts);

    // Redis pub/sub: opcional — só ativo se REDIS_URL estiver definido.
    let redis_bus = if let Some(url) = &config.redis_url {
        match pubsub::PubSubBus::connect(url).await {
            Ok(bus) => {
                tracing::info!("Redis pub/sub ativo — modo multi-nó HA");
                Some(bus)
            }
            Err(e) => {
                tracing::warn!("Redis indisponível ({e}) — a arrancar em modo single-node");
                None
            }
        }
    } else {
        tracing::info!("REDIS_URL não definido — modo single-node");
        None
    };

    let mut presence_hub = presence::PresenceHub::default();
    presence_hub.bus = redis_bus.clone();

    let metrics = Arc::new(metrics::Metrics::default());
    let mut hub = SignalingHub::default();
    hub.bus = redis_bus.clone();
    // Chat persistido fora do caminho quente (fila limitada + tarefa própria).
    hub.chat_store = Some(room_chat::spawn_writer(db.clone(), metrics.clone()));
    // Os contadores que o hub reporta por si (hoje: legendas recusadas por
    // política de motor — ver `signaling::recusa_motor`).
    hub.metrics = Some(metrics.clone());
    let state = Arc::new(AppState {
        draining: std::sync::atomic::AtomicBool::new(false),
        started: std::time::Instant::now(),
        db,
        hub,
        breakouts: dashmap::DashMap::new(),
        directos: Arc::new(broadcast::Registo::default()),
        live_pages: live_pages::PageCache::default(),
        studio: studio_realtime::StudioHub::default(),
        studio_pairing_limiter: RateLimiter::new(30, Duration::from_secs(60)),
        dub: Arc::new(dubbing::Registo::default()),
        sfu: Arc::new(sfu::SfuState::new(
            sfu::IceConfig {
                external_ip: config.sfu_external_ip.clone(),
                udp_ports: Some((config.sfu_udp_min, config.sfu_udp_max)),
                turn_host: config.turn_host.clone(),
                turn_secret: config.turn_secret.clone(),
                force_relay: config.force_turn_relay,
                ice_timeouts: None,
            },
            metrics.clone(),
            config.nego_queue_cap,
            config.rec_queue_cap,
        )),
        presence: presence_hub,
        auth_limiter: RateLimiter::new(config.auth_rate_per_min as u32, Duration::from_secs(60)),
        login_limiter: RateLimiter::new(8, Duration::from_secs(300)),
        v1_limiter: RateLimiter::new(120, Duration::from_secs(60)),
        voice_pin_limiter: RateLimiter::new(10, Duration::from_secs(300)),
        sms_send_limiter: RateLimiter::new(30, Duration::from_secs(60)),
        room_entrance_limiter: RateLimiter::new(60, Duration::from_secs(60)),
        guest_ip_limiter: RateLimiter::new(
            config.guest_join_per_ip_per_min as u32,
            Duration::from_secs(60),
        ),
        guest_room_limiter: RateLimiter::new(
            config.guest_join_per_room_per_min as u32,
            Duration::from_secs(60),
        ),
        sms_user_limiter: RateLimiter::new(
            sms::USER_SENDS_PER_WINDOW,
            Duration::from_secs(sms::USER_SEND_WINDOW_SECS),
        ),
        mfa_limiter: RateLimiter::new(5, Duration::from_secs(300)),
        telephony_call_limiter: RateLimiter::new(10, Duration::from_secs(600)),
        telephony_reveal_limiter: RateLimiter::new(5, Duration::from_secs(300)),
        provisioning_limiter: RateLimiter::new(20, Duration::from_secs(60)),
        telephony: telephony_service::Adapters::from_config(&config, &outbound),
        outbound,
        compose_slots: fair_slots::FairSlots::new(config.ffmpeg_max_concurrent),
        dub_slots: fair_slots::FairSlots::new(config.dubbing_max_concurrent),
        config: config.clone(),
        redis_bus: redis_bus.clone(),
        metrics,
        session_kills: sessions::KillRegistry::default(),
        webauthn: passkeys::build(&config),
    });

    // A dobragem ao vivo (ADR-0030): a frase final que a sala já difundiu
    // chega à voz por aqui. Sem `TTS_URL` o registo fica sempre vazio e isto
    // não faz nada — é a mesma forma fail-closed do resto da IA. Aqui e não no
    // `run()`: lá, nenhum teste de integração a exercitava (R314).
    {
        // `Weak`: o `hub` vive dentro do estado, e uma referência forte aqui
        // fechava um ciclo que nunca o deixava cair.
        struct DobragemNoRegisto(std::sync::Weak<AppState>);
        impl signaling::DubControl for DobragemNoRegisto {
            fn say(&self, room_id: uuid::Uuid, text: &str, spoken: Option<&str>) {
                // Não bloqueia: quem chama está a tratar uma mensagem do
                // WebSocket, e a tradução e a síntese são pedidos de rede.
                if let Some(s) = self.0.upgrade() {
                    s.dub.say(room_id, text, spoken);
                }
            }
            fn close(&self, room_id: uuid::Uuid) {
                if let Some(s) = self.0.upgrade() {
                    s.dub.close(room_id);
                }
            }
        }
        let _ = state
            .hub
            .dub
            .set(Arc::new(DobragemNoRegisto(Arc::downgrade(&state)))
                as Arc<dyn signaling::DubControl>);
    }

    // Subscriber Redis: ouve mensagens de outros nós e entrega localmente.
    if let Some(bus) = redis_bus {
        let state_ref_sessions = Arc::downgrade(&state);
        pubsub::start_session_revoked_subscriber(bus.clone(), move |sid| {
            if let Some(s) = state_ref_sessions.upgrade() {
                s.session_kills.kill_local(sid);
            }
        });

        let state_ref = Arc::downgrade(&state);
        pubsub::start_subscriber(bus.clone(), move |user_id, msg| {
            if let Some(s) = state_ref.upgrade() {
                s.presence.send_to_user(user_id, msg);
            }
        });

        let state_ref2 = Arc::downgrade(&state);
        pubsub::start_signaling_subscriber(bus, move |room_id, event| {
            if let Some(s) = state_ref2.upgrade() {
                match event {
                    pubsub::RedisRoomEvent::Broadcast { node_id, from, msg } => {
                        if node_id != *pubsub::NODE_ID {
                            s.hub.broadcast_local(room_id, from, msg);
                        }
                    }
                    pubsub::RedisRoomEvent::SendTo { node_id, to, msg } => {
                        if node_id != *pubsub::NODE_ID && s.hub.has_peer(room_id, to) {
                            s.hub.send_to_local(room_id, to, msg);
                        }
                    }
                    pubsub::RedisRoomEvent::BroadcastAll { node_id, msg } => {
                        if node_id != *pubsub::NODE_ID {
                            s.hub.broadcast_all_local(room_id, msg);
                        }
                    }
                    pubsub::RedisRoomEvent::BroadcastHosts { node_id, msg } => {
                        if node_id != *pubsub::NODE_ID {
                            s.hub.broadcast_hosts_local(room_id, msg);
                        }
                    }
                    pubsub::RedisRoomEvent::BroadcastAdmitters { node_id, msg } => {
                        if node_id != *pubsub::NODE_ID {
                            s.hub.broadcast_admitters_local(room_id, msg);
                        }
                    }
                    pubsub::RedisRoomEvent::BroadcastNonHosts { node_id, msg } => {
                        if node_id != *pubsub::NODE_ID {
                            s.hub.broadcast_non_hosts_local(room_id, msg);
                        }
                    }
                }
            }
        });
    }

    state
}

/// Logs em texto (desenvolvimento) ou JSON (`LOG_FORMAT=json`, K8s/Loki), e —
/// com `OTEL_EXPORTER_OTLP_ENDPOINT` — rastos por OTLP (ADR-0020, fase 5).
///
/// A camada de rastos SÓ existe se a variável estiver definida e não vazia.
/// Sem ela, o servidor arranca exactamente como arrancava: nada se exporta,
/// nada se liga, e quem corre o Meet fora de um cluster não paga por isto.
///
/// Devolve o provider, se houver, para quem arranca o servidor o poder
/// desligar no fim. Sem esse `shutdown`, os spans do último lote ficam no
/// buffer e o rasto de um pedido que correu mal — que é precisamente o que se
/// quer ver — nunca sai da máquina.
#[must_use = "o provider tem de ser desligado no fim, senão os últimos spans perdem-se"]
fn init_tracing(json: bool) -> Option<opentelemetry_sdk::trace::SdkTracerProvider> {
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "delonix_server=info,tower_http=info".into());

    let endpoint = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());

    let registo = tracing_subscriber::registry().with(filter);
    // Duas formas da MESMA camada de texto. O `if json` tem de estar aqui e
    // não à volta de tudo porque os dois tipos não são o mesmo tipo.
    let (texto_json, texto_simples) = if json {
        (
            Some(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_current_span(true),
            ),
            None,
        )
    } else {
        (None, Some(tracing_subscriber::fmt::layer()))
    };

    let Some(endpoint) = endpoint else {
        registo.with(texto_json).with(texto_simples).init();
        return None;
    };

    match construir_otlp(&endpoint) {
        Ok((provider, camada)) => {
            registo
                .with(texto_json)
                .with(texto_simples)
                .with(camada)
                .init();
            tracing::info!(endpoint, "rastos OTLP ligados");
            Some(provider)
        }
        Err(e) => {
            // FALHA ABERTA, de propósito: um colector em baixo não pode
            // impedir o servidor de arrancar. Perde-se observabilidade, não o
            // serviço — e o aviso fica no log para não se perder em silêncio.
            registo.with(texto_json).with(texto_simples).init();
            tracing::warn!(endpoint, error = %e, "OTLP indisponível — o servidor arranca sem rastos");
            None
        }
    }
}

/// O exportador e a camada de rastos. Separado para o `init_tracing` poder
/// tratar a falha num sítio só.
/// Genérica sobre o subscriber de propósito: quando a camada se junta, o
/// subscriber já não é o `Registry` nu — é o `Registry` com o filtro e com a
/// camada de texto por cima, e um tipo fixo aqui não casava com ele.
#[allow(clippy::type_complexity)]
fn construir_otlp<S>(
    endpoint: &str,
) -> Result<
    (
        opentelemetry_sdk::trace::SdkTracerProvider,
        tracing_opentelemetry::OpenTelemetryLayer<S, opentelemetry_sdk::trace::SdkTracer>,
    ),
    Box<dyn std::error::Error>,
>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    use opentelemetry::trace::TracerProvider as _;
    use opentelemetry_otlp::WithExportConfig as _;

    let exportador = opentelemetry_otlp::SpanExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint)
        .build()?;
    let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
        // Em lote e não a cada span: um export por pedido punha o colector no
        // caminho quente da media.
        .with_batch_exporter(exportador)
        .with_resource(
            opentelemetry_sdk::Resource::builder()
                .with_service_name("delonix-server")
                .build(),
        )
        .build();
    let camada = tracing_opentelemetry::layer().with_tracer(provider.tracer("delonix-server"));
    Ok((provider, camada))
}

/// Arranca o servidor: configuração, base, estado partilhado, tarefas de
/// fundo e o listener HTTP, até ao fim do drain.
pub async fn run() {
    // `delonix-server openapi bff|v1`: imprime o spec e sai. Não precisa de
    // configuração nem de base — é o que o portão e o gerador do cliente usam.
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("openapi") {
        let doc = match args.next().as_deref() {
            Some("v1") => openapi::v1(),
            Some("operator") => openapi::operator(),
            Some("integrations") => openapi::integrations(),
            _ => openapi::bff(),
        };
        print!("{}", openapi::to_pretty(&doc));
        return;
    }
    let config = Config::from_env();
    let rastos = init_tracing(config.log_json);
    // Avisado DEPOIS de os logs existirem — antes perdia-se sem ninguém ver.
    if config.allow_insecure {
        tracing::warn!(
            "DELONIX_ALLOW_INSECURE=1 — a usar segredos de desenvolvimento. NÃO usar em produção."
        );
    }
    tracing::info!(
        edition = ?config.edition,
        registration = ?config.registration_mode,
        tenancy = ?config.tenancy_mode,
        "perfil da instalação"
    );
    // Os tectos da admissão, ditos no arranque (ADR-0017). O inventário do
    // operador publica o NÚMERO mas não de onde veio, e um tecto que vale por
    // omissão é indistinguível de um declarado depois de gravado — é aqui que
    // a diferença fica escrita. Um nó sem tecto nenhum passa a ser um AVISO,
    // porque é um estado que só uma medição de carga deve querer.
    match (config.node_peer_capacity, config.org_max_participants) {
        (None, None) => tracing::warn!(
            "SEM TECTO DE ADMISSÃO: NODE_PEER_CAPACITY=0 e nenhum tecto de organização. \
             O nó aceita participantes até degradar e nada se recusa — é o que uma rampa \
             de carga quer, e não o que uma instalação a servir gente quer."
        ),
        (node, org) => tracing::info!(
            node_peer_capacity = ?node,
            node_declarado = std::env::var("NODE_PEER_CAPACITY").is_ok(),
            org_max_participants = ?org,
            org_declarado = std::env::var("ORG_MAX_PARTICIPANTS").is_ok(),
            "tectos da admissão (`declarado = false` => omissão do código)"
        ),
    }

    // `delonix-server migrate`: corre as migrações e sai. É o que o Job de
    // migração do SaaS executa antes do rollout (ADR-0006 §4).
    let migrate_only = std::env::args().nth(1).as_deref() == Some("migrate");

    let db = PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(5))
        .connect(&config.database_url)
        .await
        .expect("failed to connect to Postgres — is `docker compose up -d postgres` running?");

    if migrate_only || config.migrate_on_start {
        sqlx::migrate!("./migrations")
            .run(&db)
            .await
            .expect("migrations failed");
        tracing::info!("migrações aplicadas");
    }
    if migrate_only {
        return;
    }

    let state = build_state(config.clone(), db).await;

    // Cron: lugares reservados que passaram da janela viram saídas a sério
    // (R91). O intervalo é uma fracção da janela para o atraso máximo ser
    // pequeno face a ela — com 45 s de janela e 5 s de passo, um lugar sai no
    // máximo 5 s depois de expirar.
    //
    // Porque é um varredor e não um `sleep` na tarefa do socket: um `sleep`
    // prenderia a tarefa durante a janela inteira, e uma sala com muita
    // rotação acumularia tarefas adormecidas sem tecto nenhum.
    {
        let state = state.clone();
        tokio::spawn(async move {
            let janela = state.config.reconnect_grace();
            let mut ticker = tokio::time::interval(Duration::from_secs(5));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                // Também avisa `meetings::on_room_emptied` para cada sala que
                // isto deixou vazia — sinal fiável de "a reunião acabou",
                // independente de topologia/SFU.
                let n = crate::meetings::sweep_expired_seats(&state, janela).await;
                if n > 0 {
                    state
                        .metrics
                        .seats_expired_total
                        .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                    tracing::info!(expirados = n, "reserved seats expired");
                }
            }
        });
    }

    // O palco do anfitrião vale no encaminhamento, não só na interface (R225).
    {
        struct PalcoNoSfu(Arc<sfu::SfuState>);
        impl signaling::StageControl for PalcoNoSfu {
            fn set_pinned(&self, room_id: uuid::Uuid, publisher: uuid::Uuid, on: bool) {
                // Despacha: quem chama está a tratar uma mensagem do WebSocket
                // e as publicações estão atrás de um `Mutex` assíncrono.
                let sfu = self.0.clone();
                tokio::spawn(async move {
                    if !sfu.set_audio_pinned(room_id, publisher, on).await {
                        tracing::debug!(%room_id, %publisher, "palco: sem áudio deste publicador");
                    }
                });
            }
            fn set_on_stage(&self, room_id: uuid::Uuid, peer_id: uuid::Uuid, on: bool) {
                let sfu = self.0.clone();
                tokio::spawn(async move {
                    if !sfu.set_on_stage(room_id, peer_id, on).await {
                        tracing::debug!(%room_id, %peer_id, "palco do webinar: peer fora da sala");
                    }
                });
            }
        }
        let _ = state
            .hub
            .stage
            .set(Arc::new(PalcoNoSfu(state.sfu.clone())) as Arc<dyn signaling::StageControl>);
    }

    // Ponte telefone↔sala (ADR-0010): o UA SIP que atende a segunda perna que
    // o FreeSWITCH origina. Sem configuração não abre socket nenhum.
    voice::start_phone_bridge(&state).await;
    ramais::warn_if_access_number_is_taken(&state).await;

    // Cron: sweep de quarentena a cada 5 min (marca não-respondentes de
    // reuniões já começadas). Idempotente. Nenhum handler varre a base inteira:
    // a analítica varre só a sua org e o seu período. Pára no shutdown.
    let quarantine_stop = tokio_util::sync::CancellationToken::new();
    let quarantine_sweeper = tokio::spawn(meetings::run_quarantine_sweeper(
        state.db.clone(),
        Duration::from_secs(300),
        quarantine_stop.clone(),
    ));

    // Cron: aparelhos de push (delonix-push) cuja sessão terminou ou expirou deixam de se poder ligar ao serviço
    // (ADR-0023). Sem o serviço configurado não faz nada.
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(60));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                match voice_devices::reconcile_delonix(&state).await {
                    0 => {}
                    n => tracing::info!(revogados = n, "aparelhos revogados no delonix-push"),
                }
            }
        });
    }

    // Cron: retenção de gravações (DLP-lite) a cada hora — apaga as que
    // passaram do prazo configurado por organização.
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(3600));
            // Como os outros cinco ciclos de `run()`: uma volta que passe da
            // hora não faz a seguinte disparar já. A varredura de artefactos
            // órfãos pode levar o seu tempo depois de uma cascata grande, e
            // reentrar de imediato era reler o mesmo conjunto.
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                recorder::retention_sweep(&state).await;
                // Os `tmp-*` que nenhuma composição reclama. Antes acumulavam
                // para sempre: só o caminho feliz os apagava.
                match recorder::sweep_orphan_segments(&state).await {
                    0 => {}
                    n => tracing::info!(apagados = n, "segmentos órfãos apagados"),
                }
                // E os ficheiros que o registo nomeia e cuja gravação já não
                // existe: um recorte levado pelo `ON DELETE CASCADE` da 0118,
                // ou uma gravação levada pela cascata de `rooms`/`users`. É o
                // backstop do caminho de cima — a retenção purga pelo registo
                // antes de apagar a linha, e isto apanha o que ninguém mandou
                // apagar. Não olha para o disco: a lista sai da tabela.
                recording_artifacts::sweep_orphans(&state).await;
                // As pastas de emissões que um pod morto a meio deixou.
                match live_pages::sweep_orphans(&state).await {
                    0 => {}
                    n => tracing::info!(apagadas = n, "pastas de emissão órfãs apagadas"),
                }
            }
        });
    }

    // Cron: gravações — as composições abandonadas por um pod que morreu são
    // RETOMADAS (o primeiro `tick` é imediato, que é o que importa: o caso
    // normal é este processo acabar de arrancar depois de um rollout que
    // interrompeu uma composição); só depois se fecham as que já não têm
    // retoma possível, e as transcritas ganham capítulos automáticos.
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(300));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                match recorder::resume_due(&state).await {
                    0 => {}
                    n => tracing::info!(retomadas = n, "composições retomadas"),
                }
                recorder::fail_stale_processing(&state).await;
                recording_chapters::auto_chapters_sweep(&state).await;
            }
        });
    }

    // Cron: extensão do horizonte de recorrência — gera instâncias para os
    // próximos 6 meses para todas as reuniões recorrentes ainda ativas.
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(86400)); // diário
            loop {
                ticker.tick().await;
                meetings::extend_recurrence_horizon(&state.db).await;
            }
        });
    }

    // Cron: auto-ring — a cada minuto verifica reuniões que começam agora
    // e chama os convidados que ainda não estão na sala.
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(60));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                meetings::ring_upcoming_meetings(&state).await;
            }
        });
    }

    // Cron: retenção do chat da sala (G9) — até ao fim do dia UTC da última
    // mensagem da sala, a promessa da migração 0018.
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(3600));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                match room_chat::retention_sweep(&state).await {
                    Ok(n) if n > 0 => tracing::info!(apagadas = n, "chat retention sweep"),
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "chat retention sweep failed"),
                }
            }
        });
    }

    // Cron: autorização (ADR-0008) a cada hora — aprovações e convites fora de
    // prazo passam a `expired`, e convidados externos cujo acesso expirou são
    // arquivados (`guest_expired`).
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(3600));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                authorization_sweep(&state).await;
            }
        });
    }

    // Cron: registo de entregas de webhooks (G7) a cada hora — fecha as
    // `pending` abandonadas por um processo que morreu e apaga as que passaram
    // da retenção (30 dias).
    {
        let db = state.db.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(3600));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                match webhooks::sweep_deliveries(&db).await {
                    Ok((0, 0)) => {}
                    Ok((abandoned, deleted)) => {
                        tracing::info!(abandoned, deleted, "webhook deliveries sweep")
                    }
                    Err(e) => tracing::warn!(error = %e, "webhook deliveries sweep failed"),
                }
            }
        });
    }

    // Worker: repetição automática de webhooks falhados, a cada 15 s. Todos os
    // nós correm este ciclo; `retry_due` reclama com `SKIP LOCKED`, por isso
    // não se repetem uns aos outros. Sem `JoinHandle`, como os ciclos vizinhos.
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(15));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                match webhooks::retry_due(&state).await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(n, "webhook: repetições enviadas"),
                    Err(e) => tracing::warn!(error = %e, "webhook: passo de repetição falhou"),
                }
            }
        });
    }

    // Cron: segredos de integração herdados em claro (S5) — no arranque (o
    // primeiro `tick` é imediato) e de hora a hora: com DATA_ENCRYPTION_KEYS
    // cifra-os; sem chaves, avisa quantos continuam em claro. A hora apanha
    // escritas em claro que ainda não passem por `secrets_at_rest`.
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(3600));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                secrets_at_rest::reseal_pass(&state.db, &state.config).await;
            }
        });
    }

    // Cron: retenção das notificações (G8) a cada 6 h — lidas com mais de 90
    // dias, todas com mais de 180 (regra em `domain::notification`).
    {
        let db = state.db.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(6 * 3600));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                match notifications::retention_sweep(&db).await {
                    Ok(n) if n > 0 => tracing::info!(deleted = n, "retenção de notificações"),
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "retenção de notificações falhou"),
                }
            }
        });
    }

    // Batimento deste nó para o inventário do operador (G10), e limpeza dos
    // nós esquecidos. O primeiro batimento sai já: um pod novo aparece antes
    // de receber a primeira sala.
    {
        let state = state.clone();
        let started_at = chrono::Utc::now();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(
                delonix_meet_domain::operations::media_node::HEARTBEAT_SECS as u64,
            ));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut n: u64 = 0;
            loop {
                ticker.tick().await;
                if let Err(e) = nodes::heartbeat(&state, started_at).await {
                    tracing::warn!(error = %e, "batimento do nó falhou");
                }
                n += 1;
                if n.is_multiple_of(240) {
                    let _ = nodes::forget_old(&state.db).await;
                }
            }
        });
    }

    // Cron: sessões de conta sem refresh token vivo passam a `expired`, as
    // terminadas há 90 dias saem, e as cerimónias WebAuthn vencidas também.
    {
        let db = state.db.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(3600));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                match sessions::sweep(&db).await {
                    Ok((0, 0)) => {}
                    Ok((expired, deleted)) => {
                        tracing::info!(expired, deleted, "varrimento de sessões")
                    }
                    Err(e) => tracing::warn!(error = %e, "varrimento de sessões falhou"),
                }
            }
        });
    }

    // Cron: exportações «os meus dados» — pedidos na fila (e os abandonados)
    // a cada minuto; ficheiros vencidos apagados.
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(60));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                data_exports::run_queue(&state).await;
                match data_exports::sweep_expired(&state).await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(expired = n, "exportações vencidas apagadas"),
                    Err(e) => tracing::warn!(error = %e, "varrimento de exportações falhou"),
                }
            }
        });
    }

    // As filas de trabalho durável: tarefas com `CancellationToken`, paradas no
    // drain em vez de abortadas a meio da volta (ver `jobs.rs`). Os ciclos
    // acima são `tokio::spawn` soltos por migrar — à medida que cada fila passa
    // pela peça comum, desce para aqui.
    let mut filas = jobs::Filas::new();
    sms::levanta_filas(&mut filas, state.clone());
    // Chamadas penduradas (trabalho nº5): o `finish_stale` só corria de
    // handlers de LEITURA, por isso uma chamada que ficou a tocar sem fim
    // bloqueava o ramal e contava para o limite de concorrência até alguém
    // abrir o ecrã daquela sala ou organização. Agora não precisa de ninguém a
    // olhar. São `UPDATE`s idempotentes, não reivindicações — dois nós fecham
    // as mesmas linhas com o mesmo resultado.
    {
        let db = state.db.clone();
        filas.levanta("telephony_stale", Duration::from_secs(60), move || {
            let db = db.clone();
            async move {
                let a = dial_outs::finish_stale_all(&db).await?;
                let b = telephony_service::finish_stale_all(&db).await?;
                Ok::<_, sqlx::Error>((a + b) as usize)
            }
        });
    }

    // Correio (D7, ADR-0025): a cada 15 s manda o que está na caixa de saída e
    // repete o que falhou. No-op sem `SMTP_HOST`/`SMTP_FROM` — o relay é do
    // operador e um servidor sem ele simplesmente não envia.
    {
        let s = state.clone();
        filas.levanta("mail_send", Duration::from_secs(15), move || {
            let s = s.clone();
            async move { mail::send_due(&s).await }
        });
    }
    // As abandonadas (um processo que morreu a meio de um envio) e a retenção.
    {
        let db = state.db.clone();
        filas.levanta("mail_sweep", Duration::from_secs(120), move || {
            let db = db.clone();
            async move {
                let (reagendadas, apagadas) = mail::sweep(&db).await?;
                Ok::<_, sqlx::Error>((reagendadas + apagadas) as usize)
            }
        });
    }

    // Os recortes e os shorts: a cada 20 s, dois por volta. A espera pelo
    // ffmpeg é das vagas do gravador (`fair_slots`), não deste ritmo — um
    // agente a pedir vinte recortes não afoga as composições de outra
    // organização.
    {
        let s = state.clone();
        filas.levanta("recording_clip", Duration::from_secs(20), move || {
            let s = s.clone();
            async move { recording_clips::render_due(&s).await }
        });
    }

    // O resumo da acta pelo LLM (trabalho nº4): a cada minuto, o que foi
    // enfileirado ao gravar a ata ou pela rota. No-op sem `OLLAMA_URL`.
    {
        let s = state.clone();
        filas.levanta("mom_summary", Duration::from_secs(60), move || {
            let s = s.clone();
            async move { ai::mom_summary_due(&s).await }
        });
    }

    if let Some(addr) = config.internal_bind_addr.clone() {
        let internal = build_internal_router(state.clone());
        let listener = tokio::net::TcpListener::bind(&addr)
            .await
            .expect("failed to bind INTERNAL_BIND_ADDR");
        tracing::info!("listener interno (IVR, métricas) em {addr}");
        tokio::spawn(async move {
            if let Err(e) = axum::serve(
                listener,
                internal.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            {
                tracing::error!(error = %e, "listener interno terminou");
            }
        });
    }

    if let Some(addr) = config.grpc_bind_addr.clone() {
        let listener = tokio::net::TcpListener::bind(&addr)
            .await
            .expect("failed to bind GRPC_BIND_ADDR");
        tracing::info!("gRPC interno (IVR, transcrição) em {addr}");
        let grpc_state = state.clone();
        tokio::spawn(async move {
            // Pára com o sinal de shutdown; as chamadas em curso terminam.
            if let Err(e) = grpc::serve(grpc_state, listener, shutdown_signal()).await {
                // Configuração inválida (mTLS em falta) não pode ficar em silêncio.
                tracing::error!(error = %e, "gRPC interno não arrancou");
                std::process::exit(2);
            }
        });
    }

    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind(&config.bind_addr)
        .await
        .expect("failed to bind");
    tracing::info!("Delonix Meet server listening on {}", config.bind_addr);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown({
        let state = state.clone();
        async move {
            shutdown_signal().await;
            quarantine_stop.cancel();
            // As filas param ANTES do drain das salas: uma volta que esteja a
            // escrever na base acaba enquanto a base ainda está lá, e nenhuma
            // nova começa durante o drain.
            filas.parar(std::time::Duration::from_secs(5)).await;
            drenar(state).await;
        }
    })
    .await
    .unwrap();
    // Uma passagem em curso acaba; nenhuma nova começa.
    let _ = quarantine_sweeper.await;
    // Depois do drain e das tarefas de fundo: é agora que o último lote de
    // spans tem de sair, e é o lote de quem estava a fechar que interessa ver.
    desligar_rastos(rastos);
}

/// Espera SIGTERM (K8s rollout/drain) ou Ctrl-C. Quando dispara, o axum PÁRA de
/// aceitar novas ligações e deixa os handlers HTTP em curso terminar dentro do
/// `terminationGracePeriodSeconds` (45s, ver 02-server.yaml). O endpoint do pod
/// já foi removido do Service, portanto não chegam novos WS ao pod a terminar;
/// os WS existentes correm até ao fim da graça e o cliente reconecta (reload em
/// Room.tsx). NOTA: o drain PROATIVO dos WS (difundir "server-shutdown" para os
/// clientes fecharem já, em vez de esperar a graça) fica deferido de propósito —
/// mexeria no loop de inbound do signaling (território das regressões R1/R2) e
/// exige teste dedicado de 2 browsers.
/// Readiness: 200 enquanto aceita tráfego novo, 503 enquanto drena.
async fn readiness(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
) -> impl axum::response::IntoResponse {
    if state.draining.load(std::sync::atomic::Ordering::Relaxed) {
        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "draining")
    } else {
        (axum::http::StatusCode::OK, "ready")
    }
}

async fn shutdown_signal() {
    use tokio::signal;
    let ctrl_c = async {
        let _ = signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match signal::unix::signal(signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => tracing::error!("falha a instalar handler de SIGTERM: {e}"),
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("sinal de shutdown recebido — a drenar");
}

/// Drena o pod: pára de aceitar tráfego novo, avisa quem está em chamada, e
/// espera que as salas esvaziem antes de deixar o servidor fechar.
///
/// Antes desta função, o SIGTERM só fazia o axum parar de ACEITAR ligações. As
/// WebSockets em curso não fecham sozinhas, por isso o processo ficava a
/// aguardá-las até o K8s mandar SIGKILL ao fim do `terminationGracePeriod` — e
/// aí todas as reuniões daquele pod caíam de uma vez. Com a afinidade por sala
/// (ADR-0001) a concentrar salas no mesmo pod, isso é muita gente ao mesmo
/// tempo.
async fn drenar(state: Arc<AppState>) {
    use std::sync::atomic::Ordering::Relaxed;
    state.draining.store(true, Relaxed);

    // A readiness passa a falhar; o K8s tira o pod dos endpoints. Só depois
    // disso é que avisar os clientes serve de alguma coisa: se avisássemos
    // primeiro, eles reconectavam e o balanceador mandava-os de volta para
    // aqui.
    let espera_readiness = std::time::Duration::from_secs(state.config.drain_readiness_secs);
    tracing::info!(
        segundos = espera_readiness.as_secs(),
        "drain: readiness em 503 — a aguardar que o balanceador retire este pod"
    );
    tokio::time::sleep(espera_readiness).await;

    // Avisa TODA a gente em chamada. O cliente reconecta depois do atraso que
    // vai na mensagem, e como este pod já não está nos endpoints, o hash por
    // sala manda a sala INTEIRA para o mesmo pod novo — que é o que permite a
    // migração sem partir o SFU, que é in-memory por pod.
    let salas = state
        .hub
        .broadcast_draining(state.config.drain_reconnect_ms);
    tracing::info!(salas, "drain: participantes avisados para migrar");

    // Espera que esvaziem. Sai mal a última saia — não se gasta o orçamento
    // todo por hábito.
    let limite = std::time::Duration::from_secs(state.config.drain_grace_secs);
    let inicio = std::time::Instant::now();
    while inicio.elapsed() < limite {
        let restantes = state.hub.peers_ligados();
        if restantes == 0 {
            tracing::info!(
                segundos = inicio.elapsed().as_secs(),
                "drain: todas as salas esvaziaram"
            );
            esperar_composicoes(&state).await;
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    tracing::warn!(
        restantes = state.hub.peers_ligados(),
        segundos = limite.as_secs(),
        "drain: prazo esgotado — a fechar com participantes ainda ligados"
    );
    esperar_composicoes(&state).await;
}

/// Dá às composições em curso o que resta do prazo de terminação.
///
/// O drain contava só os peers do WebSocket, e por isso toda a gravação que
/// estivesse a compor durante um rollout morria com o pod: o ffmpeg tem
/// `FFMPEG_TIMEOUT_SECS` (3600 s por omissão) e o drain tinha 52 s. Isto não
/// resolve o desencontro — nem pode, o K8s manda SIGKILL aos 60 s —, resolve
/// o caso frequente: a composição que estava quase a acabar acaba.
///
/// O que NÃO acaba já não se perde: a linha ficou `processing` com manifesto e
/// a reserva expira, por isso o pod seguinte retoma-a (`recorder::resume_due`).
/// Esta espera é uma optimização, não a garantia.
async fn esperar_composicoes(state: &Arc<AppState>) {
    use std::sync::atomic::Ordering::Relaxed;
    let em_curso = || state.metrics.recording_compose_running.load(Relaxed);
    if em_curso() == 0 {
        return;
    }
    let limite = std::time::Duration::from_secs(state.config.drain_compose_secs);
    let inicio = std::time::Instant::now();
    tracing::info!(
        composicoes = em_curso(),
        segundos = limite.as_secs(),
        "drain: a aguardar composições em curso"
    );
    while inicio.elapsed() < limite {
        if em_curso() == 0 {
            tracing::info!(
                segundos = inicio.elapsed().as_secs(),
                "drain: composições terminadas"
            );
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    tracing::warn!(
        composicoes = em_curso(),
        "drain: prazo esgotado — as composições em curso vão ser retomadas por outro nó"
    );
}

/// Esvazia o que o exportador de rastos tem em buffer. Chama-se no fim do
/// `run()`: sem isto, o último lote de spans morre com o processo — e é
/// justamente o lote de quem estava a fechar que interessa ver.
fn desligar_rastos(provider: Option<opentelemetry_sdk::trace::SdkTracerProvider>) {
    if let Some(p) = provider {
        if let Err(e) = p.shutdown() {
            tracing::warn!(error = %e, "o exportador de rastos não fechou limpo");
        }
    }
}

/// Uma passagem do sweeper de autorização (ADR-0008 §6, §8, §11).
pub async fn authorization_sweep(state: &AppState) {
    match approvals::expire(state).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(expired = n, "pedidos de aprovação expirados"),
        Err(e) => tracing::warn!(error = %e, "sweep de aprovações falhou"),
    }
    match directory::expire_invitations(state).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(expired = n, "convites expirados"),
        Err(e) => tracing::warn!(error = %e, "sweep de convites falhou"),
    }
    match org::expire_guests(state).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(archived = n, "convidados externos expirados"),
        Err(e) => tracing::warn!(error = %e, "sweep de convidados falhou"),
    }
}
