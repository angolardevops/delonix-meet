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

use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Utc};
use delonix_meet_application::{integration_meetings::IntegrationMeetingsService, meeting_options};
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::{
    integration_meetings::{usable_email, OrgPeople, Resolved, RoomLinks},
    meeting_booking::{NewMeeting, Recurrence, DESCRIPTION_MAX_CHARS},
    session_options::{refuse_auto_record_on_e2ee, Options},
};
use delonix_meet_facade::integration_meetings::IntegrationMeetings;
pub use delonix_meet_facade::integration_meetings::{
    DeleteMeetingResp, InviteeReq, InviteeResp, MeetingResp, PatchMeetingReq, SkippedInvitee,
};
use delonix_meet_store::scheduling::{
    integration_meetings::PgIntegrationMeetings, meeting_booking, session_options::PgSessionOptions,
};
use serde::Deserialize;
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

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateMeetingReq {
    /// Referência do sistema chamador. Opcional, mas **sem ela não há
    /// idempotência** — recomendada para qualquer integração de calendário.
    #[serde(default)]
    pub external_ref: Option<String>,
    /// Obrigatório; cortado a 120 caracteres.
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub starts_at: DateTime<Utc>,
    /// 1-1440 minutos.
    #[serde(default = "default_duration")]
    #[schema(default = 30)]
    pub duration_min: i32,
    /// Email do anfitrião. **Obrigatório**: é ele que fica `owner_id` da sala
    /// e o único que pode admitir convidados (ver `signaling::decide_waiting`).
    pub host_email: String,
    #[serde(default)]
    pub host_name: Option<String>,
    /// No máximo 200.
    #[serde(default)]
    pub invitees: Vec<InviteeReq>,
    /// `video` (omissão) | `voice`.
    #[serde(default = "default_kind")]
    #[schema(default = "video")]
    pub kind: String,
    /// Com `auto_record: true` é recusado (`422 meeting.auto_record_e2ee`).
    #[serde(default)]
    pub e2ee: bool,
    /// `format`, `waiting_room`, `auto_record`, `record_quality` — as mesmas
    /// opções e regras da BFF (R184). Passam à sala logo aqui.
    #[serde(flatten)]
    pub options: SessionOptions,
}

fn default_duration() -> i32 {
    30
}
fn default_kind() -> String {
    "video".into()
}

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

type Service<'a> = IntegrationMeetingsService<
    PgIntegrationMeetings,
    PgSessionOptions,
    People<'a>,
    Links<'a>,
    AuditTrail,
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
    }
}

/// A reunião que a `external_ref` já tinha.
async fn existing(service: &Service<'_>, org_id: Uuid, id: Uuid) -> Result<MeetingResp, ApiError> {
    let meeting = service.find(org_id, id).await?;
    Ok(service.answer(org_id, meeting, vec![], true).await?)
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
    let title: String = req.title.trim().chars().take(120).collect();
    if title.is_empty() {
        return Err(ApiError::BadRequest("title é obrigatório".into()));
    }
    if !matches!(req.kind.as_str(), "video" | "voice") {
        return Err(ApiError::BadRequest(
            "kind tem de ser 'video' ou 'voice'".into(),
        ));
    }
    if !(1..=24 * 60).contains(&req.duration_min) {
        return Err(ApiError::BadRequest(
            "duration_min tem de estar entre 1 e 1440".into(),
        ));
    }
    if req.invitees.len() > 200 {
        return Err(ApiError::BadRequest("máximo de 200 convidados".into()));
    }
    // A mesma validação das opções que a BFF usa (regra 8).
    meeting_options::validate(&req.options)?;
    refuse_auto_record_on_e2ee(req.options.auto_record, req.e2ee)?;
    let external_ref: Option<String> = req
        .external_ref
        .as_deref()
        .map(|r| r.trim().chars().take(200).collect::<String>())
        .filter(|r| !r.is_empty());

    // Idempotência: já existe uma reunião para esta referência nesta org?
    if let Some(ext) = &external_ref {
        let found: Option<(Uuid,)> = sqlx::query_as(
            "SELECT meeting_id FROM meeting_external_refs
             WHERE org_id = $1 AND external_ref = $2",
        )
        .bind(key.org_id)
        .bind(ext)
        .fetch_optional(&state.db)
        .await?;
        if let Some((meeting_id,)) = found {
            // A linha de mapeamento cai em CASCATA com a reunião (migração 0031),
            // portanto se a linha existe a reunião existe. Quando mesmo assim não
            // se consegue resolver, o estado é incoerente e dizê-lo é o correcto.
            //
            // BUG CORRIGIDO AQUI: isto era `if let Ok(...)`, e o `Err` caía para o
            // "criar de novo" logo abaixo. Esse caminho não podia ter sucesso: a
            // linha de mapeamento velha continua lá, portanto o INSERT do
            // `external_ref` colide sempre; o tratamento da colisão APAGA a
            // reunião e a sala acabadas de criar, relê o MESMO `meeting_id` que
            // já falhara e propaga o erro à mesma. Ou seja — devolvia erro na
            // mesma, depois de escrever e apagar na base de dados para nada.
            return Ok(Json(
                existing(&service(&state), key.org_id, meeting_id).await?,
            ));
        }
    }

    // Anfitrião: sem um utilizador humano real a sala fica sem quem admita.
    let host_email = usable_email(&req.host_email)
        .ok_or_else(|| ApiError::BadRequest("host_email inválido".into()))?;
    let host_id =
        match resolve_org_user(&state, key.org_id, &host_email, req.host_name.as_deref()).await? {
            Resolved::User(uid) => uid,
            Resolved::ForeignOrg => {
                return Err(ApiError::Conflict(
                    "o anfitrião pertence a outra organização".into(),
                ))
            }
            Resolved::OutsideDomain => {
                return Err(delonix_meet_core::DomainError::precondition(
                    "meeting.host_outside_org_domain",
                    "o anfitrião não tem conta e o email não é do domínio da organização",
                )
                .into())
            }
            Resolved::Invalid => return Err(ApiError::BadRequest("host_email inválido".into())),
        };

    // A sala nasce já aqui (e não só no `start`) porque o chamador precisa do
    // link para o gravar no evento de calendário dele.
    // `sessions.create` sobre o anfitrião, na org da chave (ADR-0008 §1).
    crate::org::require_session_create(&state, host_id, Some(key.org_id)).await?;
    let room = crate::rooms::insert_room(
        &state.db,
        host_id,
        &title,
        "sfu",
        req.options.waiting_room,
        req.e2ee,
        crate::rooms::room_format_for_meeting(&req.options.format),
    )
    .await?;
    crate::rooms::apply_session_options(&state.db, &room.code, &req.options).await?;

    // `org_id` é a organização da CHAVE que está a criar — não uma inferência
    // a partir de quem o anfitrião é membro de quê. É exactamente o que
    // `meeting_in_org` (e as equivalentes em `apikeys.rs`) passam a exigir
    // (migração 0104) em vez de pertença do dono.
    let new = NewMeeting {
        host: host_id,
        org_id: Some(key.org_id),
        title: title.clone(),
        description: req
            .description
            .trim()
            .chars()
            .take(DESCRIPTION_MAX_CHARS)
            .collect(),
        kind: req.kind.clone(),
        starts_at: req.starts_at,
        duration_min: req.duration_min,
        room_ref: None,
        room_code: room.code.clone(),
        recurrence: Recurrence::none(),
        options: Options {
            format: req.options.format.clone(),
            waiting_room: req.options.waiting_room,
            auto_record: req.options.auto_record,
            record_quality: req.options.record_quality.clone(),
        },
        sms_reminder_min: None,
        // Entram a seguir, por email.
        invitees: vec![],
        external_emails: vec![],
    };
    let mut tx = state.db.begin().await?;
    let id = meeting_booking::insert(&mut tx, &new).await?;
    let meeting = crate::meetings::load_meeting(&mut *tx, id).await?;
    let meeting = meeting.ok_or(ApiError::NotFound)?;
    tx.commit().await?;

    if let Some(ext) = &external_ref {
        let res = sqlx::query(
            "INSERT INTO meeting_external_refs (org_id, external_ref, meeting_id)
             VALUES ($1, $2, $3)",
        )
        .bind(key.org_id)
        .bind(ext)
        .bind(meeting.id)
        .execute(&state.db)
        .await;
        if let Err(sqlx::Error::Database(db)) = &res {
            if db.is_unique_violation() {
                // Corrida com outro pedido para a mesma referência: desfaz o
                // que criámos e devolve o vencedor. A sala cai por cascata
                // não — `rooms` não referencia `meetings`, por isso é
                // apagada explicitamente.
                let _ = sqlx::query("DELETE FROM meetings WHERE id = $1")
                    .bind(meeting.id)
                    .execute(&state.db)
                    .await;
                let _ = sqlx::query("DELETE FROM rooms WHERE id = $1")
                    .bind(room.id)
                    .execute(&state.db)
                    .await;
                let (winner,): (Uuid,) = sqlx::query_as(
                    "SELECT meeting_id FROM meeting_external_refs
                     WHERE org_id = $1 AND external_ref = $2",
                )
                .bind(key.org_id)
                .bind(ext)
                .fetch_one(&state.db)
                .await?;
                return Ok(Json(existing(&service(&state), key.org_id, winner).await?));
            }
        }
        res?;
    }

    let service = service(&state);
    let created = service.find(key.org_id, meeting.id).await?;
    let skipped = service.invite(key.org_id, &created, &req.invitees).await?;

    // NOTA DE ÂMBITO (trabalho nº3): aqui a transacção agrupa só o REGISTO das
    // entregas, não a escrita de negócio. A `/api/v1` cria a reunião mais
    // acima, passa por um caminho de IDEMPOTÊNCIA que pode sair antes
    // (`meeting_external_refs` com conflito) e chama o `add_invitees`, que usa
    // a pool — enfiar uma transacção por aí exigiria mudar essa função e tratar
    // o rollback do caminho de saída, com risco para a idempotência, que é o
    // contrato desta rota. Fica anotado: a janela entre o commit da reunião e
    // este registo NÃO está fechada nesta superfície.
    //
    // O que ganha mesmo assim: as entregas das várias organizações nascem todas
    // ou nenhuma, e uma vez nascidas o varredor e o `retry_due` recuperam-nas.
    // O dono lê-se ANTES da transacção (as consultas usam a pool).
    let dono = crate::meetings::dono_do_evento(&state, host_id).await;
    let fila = match (dono, state.db.begin().await) {
        (Some(d), Ok(mut tx)) => {
            let ctx = crate::meetings::monta_meeting_webhook(d, &meeting, "meeting.created");
            match crate::meetings::enqueue_meeting_webhook(&mut tx, ctx, "meeting.created").await {
                Ok(f) if tx.commit().await.is_ok() => f,
                Ok(_) => {
                    tracing::warn!("v1: o registo das entregas não ficou");
                    Vec::new()
                }
                Err(e) => {
                    tracing::warn!(error = %e, "v1: o registo das entregas falhou");
                    Vec::new()
                }
            }
        }
        (None, _) => Vec::new(),
        (_, Err(e)) => {
            tracing::warn!(error = %e, "v1: sem transacção para registar as entregas");
            Vec::new()
        }
    };
    crate::webhooks::envia(&state, "meeting.created", fila).await;
    crate::audit::log(
        &state.db,
        Some(key.org_id),
        host_id,
        "meeting.created_via_api",
        &title,
    )
    .await;

    Ok(Json(
        service.answer(key.org_id, created, skipped, false).await?,
    ))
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

    let owner_name: String = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
        .bind(meeting.owner_id)
        .fetch_optional(&state.db)
        .await?
        .unwrap_or_default();

    // Mesma mecânica do arranque manual (meetings::start) e do auto-ring por
    // cron (meetings::ring_upcoming_meetings) — ver ADR-0004, Fase 3.
    let targets = crate::meetings::invitees_to_ring(&state, id, meeting.owner_id, &room_code).await;

    if targets.is_empty() {
        return Ok(Json(serde_json::json!({
            "ringing": [], "offline": [],
            "reason": "sem convidados por chamar (já na sala, ou nenhum)",
            "join_url": crate::apikeys::room_link(&state, key.org_id, &room_code).await,
        })));
    }

    let (ringing, offline) = crate::meetings::register_and_ring(
        &state,
        &room_code,
        meeting.owner_id,
        &owner_name,
        targets,
        &meeting.kind,
        &meeting.title,
    )
    .await;

    // NOTA DE ÂMBITO (trabalho nº3): aqui a transacção agrupa só o REGISTO das
    // entregas, não a escrita de negócio. A `/api/v1` cria a sala e marca o arranque
    // mais acima, por caminhos partilhados com a BFF. Fica anotado: a janela
    // entre esse commit e este registo NÃO está fechada nesta superfície.
    //
    // O que ganha mesmo assim: as entregas das várias organizações nascem todas
    // ou nenhuma, e uma vez nascidas o varredor e o `retry_due` recuperam-nas.
    // O dono lê-se ANTES da transacção (as consultas usam a pool).
    let dono = crate::meetings::dono_do_evento(&state, meeting.owner_id).await;
    let fila = match (dono, state.db.begin().await) {
        (Some(d), Ok(mut tx)) => {
            let ctx = crate::meetings::monta_meeting_webhook(d, &meeting, "meeting.started");
            match crate::meetings::enqueue_meeting_webhook(&mut tx, ctx, "meeting.started").await {
                Ok(f) if tx.commit().await.is_ok() => f,
                Ok(_) => {
                    tracing::warn!("v1: o registo das entregas não ficou");
                    Vec::new()
                }
                Err(e) => {
                    tracing::warn!(error = %e, "v1: o registo das entregas falhou");
                    Vec::new()
                }
            }
        }
        (None, _) => Vec::new(),
        (_, Err(e)) => {
            tracing::warn!(error = %e, "v1: sem transacção para registar as entregas");
            Vec::new()
        }
    };
    crate::webhooks::envia(&state, "meeting.started", fila).await;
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
