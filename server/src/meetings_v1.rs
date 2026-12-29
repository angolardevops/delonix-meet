//! Recurso `meetings` da **superfície pública v1** — criar, actualizar e
//! cancelar reuniões a partir de um sistema externo (hoje o módulo Odoo
//! `nk_delonix_meet`; amanhã o SDK público).
//!
//! # Porque é que isto não é `POST /api/v1/rooms`
//!
//! Uma *sala* é um artefacto efémero: tem código e dono, não tem horário,
//! convidados, ata nem lugar no calendário. Um integrador que só cria salas
//! produz links que ninguém consegue usar:
//!
//!   * o dono da sala fica a ser o utilizador de serviço do provisionamento,
//!     que nunca faz login — logo não há anfitrião;
//!   * sem registo em `meetings` não há `meeting_invitees`, e `room_access`
//!     só concede entrada DIRECTA a dono/convidado/co-anfitrião. Toda a gente
//!     cai na sala de espera à espera de um anfitrião que não existe (e a
//!     espera não tem timeout);
//!   * sem reunião não há ata, nem `minutes_ai_at`, nem entrada no
//!     `GET /api/v1/meetings` — o sync de MoM não tem a que se agarrar.
//!
//! Este módulo cria a reunião **e** a sala, com um anfitrião humano real
//! (`host_email`) e os convidados resolvidos por email.
//!
//! # Idempotência
//!
//! `external_ref` é a referência opaca do lado de lá (ex.:
//! `odoo:kaeso_prod:calendar.event:4821`). Está sob PK `(org_id, external_ref)`
//! em `meeting_external_refs` (migração 0031): repetir o POST devolve a reunião
//! existente em vez de duplicar. Sem isto, cada gravação do evento no Odoo
//! criaria uma sala nova.

use crate::webhooks::Attempt;
use axum::{
    extract::{Path, State},
    Json,
};
use delonix_meet_application::integration_meetings::IntegrationMeetingsService;
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::ringing::{RingCall, RingRepository, Rung};
use delonix_meet_domain::scheduling::meeting_event::Moment;
use delonix_meet_domain::scheduling::{
    integration_meetings::{usable_email, IntegrationBooking, OrgPeople, Resolved, RoomLinks},
    meeting_booking::NewMeeting,
    session_options::Options,
};
use delonix_meet_facade::integration_meetings::IntegrationMeetings;
pub use delonix_meet_facade::integration_meetings::{
    CreateMeetingReq, DeleteMeetingResp, InviteeReq, InviteeResp, MeetingResp, PatchMeetingReq,
    SkippedInvitee,
};
use delonix_meet_store::scheduling::{
    integration_meetings::{claim_ref, PgIntegrationMeetings},
    meeting_booking,
    session_options::PgSessionOptions,
};
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    apikeys::{ApiKeyAuth, Scope},
    error::ApiError,
    meetings::{Meeting, SessionOptions, SessionOptionsPatch},
    seiva_ports::AuditTrail,
    AppState,
};

// ---------- DTOs ----------

/// Documentação OpenAPI das rotas deste módulo (`openapi.rs` junta-as à v1).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(get_one, create, patch, ring, delete),
    components(schemas(
        InviteeReq,
        CreateMeetingReq,
        PatchMeetingReq,
        SessionOptions,
        SessionOptionsPatch,
        MeetingResp,
        InviteeResp,
        SkippedInvitee,
        DeleteMeetingResp
    ))
)]
pub struct ApiDoc;

// ---------- resolução de utilizadores por email ----------

/// True quando o endereço serve de identidade de conta. Exposto porque o
/// login por Odoo aplica a MESMA regra ao `email`/`login` que vem de lá — se
/// as duas divergissem, um utilizador criado por um caminho não conseguiria
/// entrar pelo outro.
pub fn is_usable_email(raw: &str) -> bool {
    usable_email(raw).is_some()
}

/// Ver `unique_username`. Exposto para o provisionamento por login Odoo.
pub async fn unique_username_pub(db: &sqlx::PgPool, base: &str) -> String {
    unique_username(db, base).await
}

/// Deriva um `username` único (a coluna é UNIQUE em toda a plataforma).
async fn unique_username(db: &sqlx::PgPool, base: &str) -> String {
    let base: String = base
        .trim()
        .chars()
        .take(40)
        .collect::<String>()
        .trim()
        .to_string();
    let base = if base.is_empty() {
        "utilizador".to_string()
    } else {
        base
    };
    for i in 0..12 {
        let candidate = if i == 0 {
            base.clone()
        } else {
            format!("{base} {i}")
        };
        let taken: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM users WHERE username = $1")
            .bind(&candidate)
            .fetch_optional(db)
            .await
            .ok()
            .flatten();
        if taken.is_none() {
            return candidate;
        }
    }
    // Último recurso: sufixo aleatório (colisão é praticamente impossível e o
    // INSERT trata a corrida na mesma).
    format!("{base} {}", delonix_meet_core::crypto::random_hex(4))
}

/// A pessoa da organização com este email, ou porque não serve. A mesma regra
/// do anfitrião de uma reunião.
pub(crate) async fn org_person(
    state: &AppState,
    org_id: Uuid,
    email: &str,
    name: Option<&str>,
) -> Result<Uuid, ApiError> {
    match resolve_org_user(state, org_id, email, name).await? {
        Resolved::User(id) => Ok(id),
        Resolved::Invalid => Err(ApiError::BadRequest("email inválido".into())),
        Resolved::ForeignOrg | Resolved::OutsideDomain => {
            Err(ApiError::Conflict("a pessoa não é da organização".into()))
        }
    }
}

/// Resolve um email para um utilizador membro de `org_id`, criando-o se ainda
/// não existir (JIT provisioning — o mesmo modelo de `odoo::provision`).
///
/// Regra de isolamento: um utilizador que já pertença a outra organização
/// **não** é adicionado a esta. É devolvido `ForeignOrg` e o chamador decide
/// (erro, se for o anfitrião; ignorar, se for convidado).
async fn resolve_org_user(
    state: &AppState,
    org_id: Uuid,
    email: &str,
    name: Option<&str>,
) -> Result<Resolved, ApiError> {
    let Some(email) = usable_email(email) else {
        return Ok(Resolved::Invalid);
    };
    // Domínio da org da chave. Vazio numa org LEGADA (anterior à 0010): aí não
    // há regra de domínio a aplicar, e o comportamento mantém-se.
    let org_domain: String =
        sqlx::query_scalar("SELECT email_domain FROM organizations WHERE id = $1")
            .bind(org_id)
            .fetch_optional(&state.db)
            .await?
            .unwrap_or_default();
    let in_org_domain =
        org_domain.is_empty() || email.split('@').nth(1) == Some(org_domain.as_str());

    let existing: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM users WHERE email = $1")
        .bind(&email)
        .fetch_optional(&state.db)
        .await?;

    let user_id = match existing {
        Some((uid,)) => {
            // Membro ACTIVO. Um membro arquivado desta org cai no ramo seguinte
            // (tem pertença, ainda que arquivada) e sai como `ForeignOrg`: a
            // integração de calendário não pode pôr como anfitrião, nem
            // convidar com entrada directa, quem a empresa arquivou — e também
            // não o desarquiva por efeito lateral (auditoria 2026-09-16, S3).
            let is_member: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM org_members
                               WHERE org_id = $1 AND user_id = $2 AND archived_at IS NULL)",
            )
            .bind(org_id)
            .bind(uid)
            .fetch_one(&state.db)
            .await?;
            if is_member {
                return Ok(Resolved::User(uid));
            }
            let has_any_org: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM org_members WHERE user_id = $1)")
                    .bind(uid)
                    .fetch_one(&state.db)
                    .await?;
            if has_any_org {
                return Ok(Resolved::ForeignOrg);
            }
            // Conta órfã (sem org nenhuma): só a juntamos se o email for do
            // domínio desta org — a mesma regra de uma conta nova.
            if !in_org_domain {
                return Ok(Resolved::OutsideDomain);
            }
            uid
        }
        None if !in_org_domain => return Ok(Resolved::OutsideDomain),
        None => {
            let username = unique_username(
                &state.db,
                name.unwrap_or_else(|| email.split('@').next().unwrap_or("utilizador")),
            )
            .await;
            // Sem password: o utilizador entra por SSO ou pelo login híbrido
            // contra o Odoo (ver odoo::odoo_authenticate). Um hash vazio nunca
            // valida em `verify_password`, portanto isto não abre uma conta.
            let res: Result<(Uuid,), sqlx::Error> = sqlx::query_as(
                "INSERT INTO users (email, username, password_hash, odoo_managed)
                 VALUES ($1, $2, '', TRUE) RETURNING id",
            )
            .bind(&email)
            .bind(&username)
            .fetch_one(&state.db)
            .await;
            match res {
                Ok((uid,)) => uid,
                // Corrida: outro pedido criou-o entretanto → relê.
                Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
                    match sqlx::query_as::<_, (Uuid,)>("SELECT id FROM users WHERE email = $1")
                        .bind(&email)
                        .fetch_optional(&state.db)
                        .await?
                    {
                        Some((uid,)) => uid,
                        // Colidiu no `username`, não no email — desiste deste
                        // convidado em vez de falhar a reunião inteira.
                        None => return Ok(Resolved::Invalid),
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    };

    // Sem ramal automático (R278): quem cria esta pertença é uma chave de API a
    // convidar um endereço — que pode nem existir —, não um administrador a
    // decidir uma entrada.
    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role) VALUES ($1, $2, 'member')
         ON CONFLICT (org_id, user_id) DO NOTHING",
    )
    .bind(org_id)
    .bind(user_id)
    .execute(&state.db)
    .await?;

    Ok(Resolved::User(user_id))
}

// ---------- helpers ----------

struct People<'a>(&'a AppState);

#[async_trait::async_trait]
impl OrgPeople for People<'_> {
    async fn resolve(
        &self,
        org_id: Uuid,
        email: &str,
        name: Option<&str>,
    ) -> Result<Resolved, DomainError> {
        let found = resolve_org_user(self.0, org_id, email, name).await;
        found.map_err(crate::sessions::to_domain)
    }
}

struct Links<'a>(&'a AppState);

#[async_trait::async_trait]
impl RoomLinks for Links<'_> {
    async fn link(&self, org_id: Uuid, room_code: &str) -> String {
        crate::apikeys::room_link(self.0, org_id, room_code).await
    }
}

struct Booking<'a>(&'a AppState);

#[async_trait::async_trait]
impl IntegrationBooking for Booking<'_> {
    type Pending = Vec<Attempt>;

    async fn ensure_may_create(&self, org_id: Uuid, host: Uuid) -> Result<(), DomainError> {
        let checked = crate::org::require_session_create(self.0, host, Some(org_id)).await;
        checked.map_err(crate::sessions::to_domain)
    }

    async fn open_room(
        &self,
        host: Uuid,
        title: &str,
        options: &Options,
        e2ee: bool,
    ) -> Result<String, DomainError> {
        let opened = open_room(&self.0.db, host, title, options, e2ee).await;
        opened.map_err(crate::sessions::to_domain)
    }

    async fn book(
        &self,
        org_id: Uuid,
        new: &NewMeeting,
        external_ref: Option<&str>,
    ) -> Result<Option<(Uuid, Vec<Attempt>)>, DomainError> {
        let booked = book(self.0, org_id, new, external_ref).await;
        booked.map_err(crate::sessions::to_domain)
    }

    async fn announce(&self, pending: Vec<Attempt>) {
        crate::webhooks::envia(self.0, pending).await;
    }
}

async fn open_room(
    db: &sqlx::PgPool,
    host: Uuid,
    title: &str,
    options: &Options,
    e2ee: bool,
) -> Result<String, ApiError> {
    let format = crate::rooms::room_format_for_meeting(&options.format);
    let waiting_room = options.waiting_room;
    let room =
        crate::rooms::insert_room(db, host, title, "sfu", waiting_room, e2ee, format).await?;
    let options = SessionOptions {
        format: options.format.clone(),
        waiting_room,
        auto_record: options.auto_record,
        record_quality: options.record_quality.clone(),
    };
    crate::rooms::apply_session_options(db, &room.code, &options).await?;
    Ok(room.code)
}

async fn book(
    state: &AppState,
    org_id: Uuid,
    new: &NewMeeting,
    external_ref: Option<&str>,
) -> Result<Option<(Uuid, Vec<Attempt>)>, ApiError> {
    // ANTES da transacção: as consultas do dono usam a pool.
    let audience = crate::meetings::event_audience(state, new.host).await;
    let mut tx = state.db.begin().await?;
    let id = meeting_booking::insert(&mut tx, new).await?;
    if let Some(reference) = external_ref {
        if !claim_ref(&mut tx, org_id, reference, id).await? {
            tx.rollback().await?;
            return Ok(None);
        }
    }
    let meeting = crate::meetings::load_meeting(&mut *tx, id).await?;
    let meeting = meeting.ok_or(ApiError::NotFound)?;
    let queued =
        crate::meetings::register_event(&mut tx, &audience, &meeting, Moment::Created).await?;
    tx.commit().await?;
    Ok(Some((id, queued)))
}

type Service<'a> = IntegrationMeetingsService<
    PgIntegrationMeetings,
    PgSessionOptions,
    People<'a>,
    Links<'a>,
    AuditTrail,
    Booking<'a>,
>;

fn service(state: &AppState) -> Service<'_> {
    IntegrationMeetingsService {
        meetings: PgIntegrationMeetings {
            db: state.db.clone(),
            in_org: crate::org::sql_meeting_in_org,
        },
        options: PgSessionOptions::new(state.db.clone()),
        people: People(state),
        links: Links(state),
        audit: AuditTrail::new(state.db.clone()),
        booking: Booking(state),
    }
}

/// A reunião inteira, para tocar aos convidados. Só a da organização da chave.
async fn meeting_in_org(state: &AppState, org_id: Uuid, id: Uuid) -> Result<Meeting, ApiError> {
    service(state).find(org_id, id).await?;
    let meeting = crate::meetings::load_meeting(&state.db, id).await?;
    meeting.ok_or(ApiError::NotFound)
}

// ---------- handlers ----------

/// `GET /api/v1/meetings/{meeting_id}` — uma reunião da organização da chave,
/// na mesma forma que a criação devolve.
#[utoipa::path(
    get, path = "/api/v1/meetings/{meeting_id}", tag = "meetings",
    security(("api_key" = ["meetings:read"])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 200, body = MeetingResp),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "a chave não tem o escopo `meetings:read`"),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe ou é de outra organização"),
    )
)]
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    key: ApiKeyAuth,
    Path(id): Path<Uuid>,
) -> Result<Json<MeetingResp>, ApiError> {
    key.require(Scope::MeetingsRead)?;
    Ok(Json(service(&state).one(key.org_id, id).await?))
}

/// Regista um evento fora da transacção que o causou: uma falha perde o aviso, e
/// não o pedido.
async fn announce(state: &AppState, meeting: &Meeting, moment: Moment) -> Vec<Attempt> {
    let audience = crate::meetings::event_audience(state, meeting.owner_id).await;
    let registered = async {
        let mut tx = state.db.begin().await?;
        let queued = crate::meetings::register_event(&mut tx, &audience, meeting, moment).await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(queued)
    };
    registered.await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "v1: o registo das entregas falhou");
        Vec::new()
    })
}

/// `POST /api/v1/meetings` — cria (ou reencontra) uma reunião agendada com
/// sala, anfitrião e convidados.
#[utoipa::path(
    post, path = "/api/v1/meetings", tag = "meetings",
    security(("api_key" = ["meetings:write"])),
    request_body = CreateMeetingReq,
    responses(
        (status = 200, body = MeetingResp, description = "Criada, ou reencontrada pela `external_ref` (`existing: true`)"),
        (status = 400, body = crate::openapi::ErrorBody, description = "`title` vazio, `kind`, `duration_min`, `host_email` inválidos ou mais de 200 convidados; `meeting.invalid_format` / `meeting.invalid_record_quality`"),
        (status = 401, body = crate::openapi::ErrorBody, description = "chave de API ausente, inválida ou revogada (`auth.unauthenticated`), ou expirada (`api_key.expired`)"),
        (status = 403, body = crate::openapi::ErrorBody, description = "a chave não tem o escopo `meetings:write` (`api_key.scope_missing`, escopo em `details`)"),
        (status = 404, body = crate::openapi::ErrorBody, description = "a `external_ref` aponta para uma reunião que já não se resolve na organização"),
        (status = 409, body = crate::openapi::ErrorBody, description = "o anfitrião pertence a outra organização"),
        (status = 422, body = crate::openapi::ErrorBody, description = "`meeting.host_outside_org_domain`; ou `meeting.auto_record_e2ee` (gravação automática pedida numa sala E2EE)"),
        (status = 429, body = crate::openapi::ErrorBody, description = "rate-limit da v1, por chave (`Retry-After` com o que falta da janela)"),
    )
)]
pub async fn create(
    State(state): State<Arc<AppState>>,
    key: ApiKeyAuth,
    Json(req): Json<CreateMeetingReq>,
) -> Result<Json<MeetingResp>, ApiError> {
    key.require(Scope::MeetingsWrite)?;
    Ok(Json(service(&state).create(key.org_id, req).await?))
}

/// `PATCH /api/v1/meetings/{id}` — reagendar / renomear / actualizar convidados.
#[utoipa::path(
    patch, path = "/api/v1/meetings/{meeting_id}", tag = "meetings",
    security(("api_key" = ["meetings:write"])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    request_body = PatchMeetingReq,
    responses(
        (status = 200, body = MeetingResp),
        (status = 400, body = crate::openapi::ErrorBody, description = "`title` vazio, `duration_min` fora de 1-1440 ou mais de 200 convidados; `meeting.invalid_format` / `meeting.invalid_record_quality`"),
        (status = 401, body = crate::openapi::ErrorBody, description = "chave de API ausente, inválida ou revogada (`auth.unauthenticated`), ou expirada (`api_key.expired`)"),
        (status = 403, body = crate::openapi::ErrorBody, description = "a chave não tem o escopo `meetings:write` (`api_key.scope_missing`, escopo em `details`)"),
        (status = 404, body = crate::openapi::ErrorBody, description = "a reunião não existe ou não pertence à organização da chave (`meetings.org_id`)"),
        (status = 422, body = crate::openapi::ErrorBody, description = "`meeting.auto_record_e2ee`: gravação automática numa sala E2EE"),
        (status = 429, body = crate::openapi::ErrorBody, description = "rate-limit da v1, por chave (`Retry-After` com o que falta da janela)"),
    )
)]
pub async fn patch(
    State(state): State<Arc<AppState>>,
    key: ApiKeyAuth,
    Path(id): Path<Uuid>,
    Json(req): Json<PatchMeetingReq>,
) -> Result<Json<MeetingResp>, ApiError> {
    key.require(Scope::MeetingsWrite)?;
    Ok(Json(service(&state).change(key.org_id, id, req).await?))
}

/// `POST /api/v1/meetings/{id}/ring` — toca nos dispositivos dos convidados.
///
/// É o "começar agora" a partir de um sistema externo: o anfitrião carrega em
/// iniciar no ERP e o Delonix faz aparecer a chamada no ecrã de cada convidado,
/// como uma chamada de telefone — não uma notificação que se perde no meio de
/// outras.
///
/// Já existia auto-ring por cron um minuto antes da hora marcada
/// (`meetings::ring_upcoming_meetings`); o que faltava era **sob comando**.
/// Reutiliza a mesma mecânica para o comportamento ser idêntico nos dois
/// casos, incluindo o `register_call` — sem ele, quem atende cairia na sala
/// de espera em vez de entrar directo.
#[utoipa::path(
    post, path = "/api/v1/meetings/{meeting_id}/ring", tag = "meetings",
    security(("api_key" = ["meetings:write"])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 200, body = serde_json::Value, description = "Com alvos: `{ringing: [uuid], offline: [uuid], room_code, join_url}`. Sem convidados por chamar: `{ringing: [], offline: [], reason, join_url}` (sem `room_code`)."),
        (status = 400, body = crate::openapi::ErrorBody, description = "a reunião ainda não tem sala"),
        (status = 401, body = crate::openapi::ErrorBody, description = "chave de API ausente, inválida ou revogada (`auth.unauthenticated`), ou expirada (`api_key.expired`)"),
        (status = 403, body = crate::openapi::ErrorBody, description = "a chave não tem o escopo `meetings:write` (`api_key.scope_missing`, escopo em `details`)"),
        (status = 404, body = crate::openapi::ErrorBody, description = "a reunião não existe ou não pertence à organização da chave (`meetings.org_id`)"),
        (status = 429, body = crate::openapi::ErrorBody, description = "rate-limit da v1, por chave (`Retry-After` com o que falta da janela)"),
    )
)]
pub async fn ring(
    State(state): State<Arc<AppState>>,
    key: ApiKeyAuth,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    key.require(Scope::MeetingsWrite)?;
    let meeting = meeting_in_org(&state, key.org_id, id).await?;
    let Some(room_code) = meeting.room_code.clone() else {
        return Err(ApiError::BadRequest(
            "a reunião ainda não tem sala — criar primeiro".into(),
        ));
    };

    // Mesma mecânica do arranque manual (meetings::start) e do auto-ring por
    // cron (meetings::ring_upcoming_meetings) — ver ADR-0004, Fase 3.
    let service = crate::presence::ringing(&state);
    let owner_name = service.repository.username(meeting.owner_id).await?;
    let targets = service
        .invitees_to_ring(id, meeting.owner_id, &room_code)
        .await;

    if targets.is_empty() {
        return Ok(Json(serde_json::json!({
            "ringing": [], "offline": [],
            "reason": "sem convidados por chamar (já na sala, ou nenhum)",
            "join_url": crate::apikeys::room_link(&state, key.org_id, &room_code).await,
        })));
    }

    let call = RingCall {
        room_code: room_code.clone(),
        kind: meeting.kind.clone(),
        caller: meeting.owner_id,
        caller_name: owner_name.unwrap_or_default(),
        title: meeting.title.clone(),
    };
    let Rung { ringing, offline } = service.ring(&call, targets).await;

    // NOTA DE ÂMBITO (trabalho nº3): aqui a transacção agrupa só o REGISTO das
    // entregas, não a escrita de negócio. A `/api/v1` cria a sala e marca o arranque
    // mais acima, por caminhos partilhados com a BFF. Fica anotado: a janela
    // entre esse commit e este registo NÃO está fechada nesta superfície.
    //
    // O que ganha mesmo assim: as entregas das várias organizações nascem todas
    // ou nenhuma, e uma vez nascidas o varredor e o `retry_due` recuperam-nas.
    // O dono lê-se ANTES da transacção (as consultas usam a pool).
    let fila = announce(&state, &meeting, Moment::Started).await;
    crate::webhooks::envia(&state, fila).await;
    tracing::info!(%id, ringing = ringing.len(), offline = offline.len(), "ring por API");

    Ok(Json(serde_json::json!({
        "ringing": ringing,
        "offline": offline,
        "room_code": room_code,
        "join_url": crate::apikeys::room_link(&state, key.org_id, &room_code).await,
    })))
}

/// `DELETE /api/v1/meetings/{id}` — cancela a reunião e liberta a sala.
///
/// A sala só é apagada se não tiver gravações: a reunião pode ter acontecido
/// e sido cancelada no calendário depois, e uma gravação é um artefacto que o
/// utilizador espera manter (a FK `recordings.room_id` é ON DELETE CASCADE —
/// apagar a sala apagaria o registo da gravação).
#[utoipa::path(
    delete, path = "/api/v1/meetings/{meeting_id}", tag = "meetings",
    security(("api_key" = ["meetings:write"])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 200, body = DeleteMeetingResp),
        (status = 401, body = crate::openapi::ErrorBody, description = "chave de API ausente, inválida ou revogada (`auth.unauthenticated`), ou expirada (`api_key.expired`)"),
        (status = 403, body = crate::openapi::ErrorBody, description = "a chave não tem o escopo `meetings:write` (`api_key.scope_missing`, escopo em `details`)"),
        (status = 404, body = crate::openapi::ErrorBody, description = "a reunião não existe ou não pertence à organização da chave (`meetings.org_id`)"),
        (status = 429, body = crate::openapi::ErrorBody, description = "rate-limit da v1, por chave (`Retry-After` com o que falta da janela)"),
    )
)]
pub async fn delete(
    State(state): State<Arc<AppState>>,
    key: ApiKeyAuth,
    Path(id): Path<Uuid>,
) -> Result<Json<DeleteMeetingResp>, ApiError> {
    key.require(Scope::MeetingsWrite)?;
    Ok(Json(service(&state).cancel(key.org_id, id).await?))
}
