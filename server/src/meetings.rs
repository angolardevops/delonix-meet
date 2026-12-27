//! Calendário: reuniões agendadas com convidados. A partir de uma reunião
//! é possível arrancar a chamada (cria a sala e devolve o código), seja
//! vídeo ou só voz.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use delonix_meet_domain::scheduling::calendar;
pub(crate) use delonix_meet_domain::scheduling::calendar::Method as IcsMethod;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use crate::{auth::AuthUser, error::ApiError, AppState};

#[derive(Debug, Clone, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct Meeting {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub title: String,
    pub description: String,
    pub kind: String,
    pub starts_at: DateTime<Utc>,
    pub duration_min: i32,
    pub room_code: Option<String>,
    /// Instante em que o anfitrião arrancou a reunião, ou `null` se ainda não
    /// arrancou. Desde a migração 0114 a sala nasce com a reunião, por isso
    /// `room_code` já não distingue «agendada» de «a decorrer» — esta coluna
    /// é que distingue.
    pub started_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub room_ref: Option<Uuid>,
    #[serde(default)]
    pub minutes: String,
    #[serde(default)]
    pub transcript: String,
    /// `daily` | `weekly` | `monthly` | `yearly`, ou `null` se não recorrente.
    pub recurrence_freq: Option<String>,
    pub recurrence_interval: i16,
    pub recurrence_until: Option<NaiveDate>,
    pub recurrence_count: Option<i16>,
    pub recurrence_byday: Option<String>,
    pub recurrence_parent_id: Option<Uuid>,
    // Organização em cujo contexto a reunião nasceu (migração 0104). Fonte
    // de verdade de `meetings_v1::meeting_in_org` e das equivalentes em
    // `apikeys.rs` — nunca a pertença (actual OU arquivada) do dono. `NULL`
    // numa reunião órfã (dono sem organização nenhuma na altura da
    // criação/backfill): fica invisível a qualquer chave `dlx_`. Nota de
    // implementação — `//`, não `///`: não é descrição pública do contrato.
    pub org_id: Option<Uuid>,
}

/// Documentação OpenAPI das rotas deste módulo (`openapi.rs` junta-as).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        list,
        get_one,
        patch,
        create,
        check_conflicts,
        reschedule,
        delete,
        start,
        ics,
        minutes,
        save_minutes,
        request_mom_summary,
        invitees,
        external_invitees,
        add_external_invitee,
        remove_external_invitee,
        respond,
        quarantine_analytics,
        save_minutes_by_room,
        notes_by_room
    ),
    components(schemas(
        RescheduleMeetingReq,
        Meeting,
        MeetingItem,
        SessionOptions,
        PatchMeetingOptionsReq,
        CreateMeetingReq,
        CreateMeetingResp,
        ParticipantConflict,
        RoomConflict,
        Conflicts,
        MinutesReq,
        MeetingMinutes,
        MomSummaryState,
        RoomNotes,
        StartResp,
        ConflictCheckReq,
        InviteeResponse,
        ExternalInvitee,
        ExternalInviteeReq,
        ExternalInviteeResp,
        RespondReq,
        QuarantineRow
    ))
)]
pub struct ApiDoc;

/// Lista de colunas que cobre **todos** os campos de `Meeting` — usar sempre
/// que se hidrata `Meeting` (`SELECT`, `INSERT ... RETURNING`,
/// `UPDATE ... RETURNING`). O `FromRow` derivado faz `try_get` por campo: uma
/// coluna em falta é um erro de RUNTIME, não de compilação — foi assim que a
/// migração 0022 (recorrência) partiu `start` e `ics` em silêncio, com esta
/// mesma lista repetida à mão em três sítios diferentes dentro deste ficheiro
/// e mais um em `meetings_v1.rs`. Um só lugar, uma só vez (ADR-0004, Fase 3).
pub const MEETING_COLUMNS: &str =
    "id, owner_id, title, description, kind, starts_at, duration_min, \
     room_code, started_at, created_at, room_ref, minutes, transcript, recurrence_freq, \
     recurrence_interval, recurrence_until, recurrence_count, recurrence_byday, \
     recurrence_parent_id, org_id";

/// Reunião enriquecida para a UI do calendário.
#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct MeetingItem {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub owner_name: String,
    pub title: String,
    pub description: String,
    pub kind: String,
    pub starts_at: DateTime<Utc>,
    pub duration_min: i32,
    pub room_code: Option<String>,
    /// `null` enquanto o anfitrião não arrancar. A consola usa-o para saber se
    /// mostra «entrar» ou a contagem até à hora (migração 0114).
    pub started_at: Option<DateTime<Utc>>,
    pub is_owner: bool,
    pub minutes: String,
    pub room_ref: Option<Uuid>,
    pub room_name: Option<String>,
    /// A minha resposta enquanto convidado: 'owner' | 'pending' | 'accepted' | 'declined' | 'tentative'.
    pub my_status: String,
    pub recurrence_freq: Option<String>,
    pub recurrence_interval: i16,
    pub recurrence_parent_id: Option<Uuid>,
    /// `meeting` | `training` | `broadcast` | `hybrid` (migração 0059).
    pub format: String,
    pub waiting_room: bool,
    pub auto_record: bool,
    /// `2160p` | `1080p` | `720p` | `audio`.
    pub record_quality: String,
    /// Convidados (sem contar o anfitrião), qualquer que seja a resposta.
    pub invitee_count: i64,
    /// Sistema que criou a reunião, lido da referência externa
    /// (`odoo:<bd>:calendar.event:<id>` → `odoo`; uma referência que não
    /// declara sistema → `api`). `None` = criada no Meet.
    pub external_source: Option<String>,
}

/// Opções de sessão de uma reunião (migração 0059).
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct SessionOptions {
    #[serde(default = "default_format")]
    pub format: String,
    #[serde(default)]
    pub waiting_room: bool,
    #[serde(default)]
    pub auto_record: bool,
    #[serde(default = "default_record_quality")]
    pub record_quality: String,
}

pub const MEETING_FORMATS: &[&str] = &["meeting", "training", "broadcast", "hybrid"];
pub const RECORD_QUALITIES: &[&str] = &["2160p", "1080p", "720p", "audio"];

fn default_format() -> String {
    "meeting".into()
}
fn default_record_quality() -> String {
    "1080p".into()
}

fn validate_format(format: &str) -> Result<(), ApiError> {
    if !MEETING_FORMATS.contains(&format) {
        return Err(ApiError::BadRequest(
            "format must be meeting, training, broadcast or hybrid".into(),
        ));
    }
    Ok(())
}

fn validate_record_quality(quality: &str) -> Result<(), ApiError> {
    if !RECORD_QUALITIES.contains(&quality) {
        return Err(ApiError::BadRequest(
            "record_quality must be 2160p, 1080p, 720p or audio".into(),
        ));
    }
    Ok(())
}

impl SessionOptions {
    pub(crate) fn validate(&self) -> Result<(), ApiError> {
        validate_format(&self.format)?;
        validate_record_quality(&self.record_quality)
    }
}

/// Alteração parcial das opções de sessão: o campo ausente fica como está.
#[derive(Debug, Default, Deserialize, utoipa::ToSchema)]
pub struct SessionOptionsPatch {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub waiting_room: Option<bool>,
    #[serde(default)]
    pub auto_record: Option<bool>,
    #[serde(default)]
    pub record_quality: Option<String>,
}

impl SessionOptionsPatch {
    pub(crate) fn validate(&self) -> Result<(), ApiError> {
        if let Some(f) = &self.format {
            validate_format(f)?;
        }
        if let Some(q) = &self.record_quality {
            validate_record_quality(q)?;
        }
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.format.is_none()
            && self.waiting_room.is_none()
            && self.auto_record.is_none()
            && self.record_quality.is_none()
    }
}

/// Gravação automática numa sala E2EE: o gravador do servidor não tem a chave,
/// e gravaria ruído cifrado. Recusa-se em vez de aceitar e não gravar.
pub(crate) fn refuse_auto_record_on_e2ee(auto_record: bool, e2ee: bool) -> Result<(), ApiError> {
    if auto_record && e2ee {
        return Err(delonix_meet_core::DomainError::precondition(
            "meeting.auto_record_e2ee",
            "a gravação automática do servidor não é possível numa sala com encriptação ponta-a-ponta",
        )
        .with_field("auto_record", "incompatível com e2ee")
        .into());
    }
    Ok(())
}

/// As opções de sessão guardadas de uma reunião.
pub(crate) async fn load_session_options(
    db: &sqlx::PgPool,
    meeting_id: Uuid,
) -> Result<SessionOptions, ApiError> {
    sqlx::query_as(
        "SELECT format, waiting_room, auto_record, record_quality FROM meetings WHERE id = $1",
    )
    .bind(meeting_id)
    .fetch_optional(db)
    .await?
    .ok_or(ApiError::NotFound)
}

/// Aplica uma alteração das opções de sessão a uma reunião e, se a sala já
/// existe, à sala — a mesma função para o `PATCH` da BFF e o da v1. Valida
/// antes de escrever. Não verifica quem pede: é do chamador. Devolve as opções
/// como ficaram.
pub(crate) async fn patch_session_options(
    state: &AppState,
    meeting_id: Uuid,
    patch: &SessionOptionsPatch,
) -> Result<SessionOptions, ApiError> {
    patch.validate()?;
    let current = load_session_options(&state.db, meeting_id).await?;
    if patch.is_empty() {
        return Ok(current);
    }
    let next = SessionOptions {
        format: patch.format.clone().unwrap_or(current.format),
        waiting_room: patch.waiting_room.unwrap_or(current.waiting_room),
        auto_record: patch.auto_record.unwrap_or(current.auto_record),
        record_quality: patch
            .record_quality
            .clone()
            .unwrap_or(current.record_quality),
    };
    let room_code: Option<String> =
        sqlx::query_scalar("SELECT room_code FROM meetings WHERE id = $1")
            .bind(meeting_id)
            .fetch_one(&state.db)
            .await?;
    if let Some(code) = &room_code {
        let e2ee: Option<bool> = sqlx::query_scalar("SELECT e2ee FROM rooms WHERE code = $1")
            .bind(code)
            .fetch_optional(&state.db)
            .await?;
        refuse_auto_record_on_e2ee(next.auto_record, e2ee.unwrap_or(false))?;
    }
    sqlx::query(
        "UPDATE meetings SET format = $2, waiting_room = $3, auto_record = $4, record_quality = $5
         WHERE id = $1",
    )
    .bind(meeting_id)
    .bind(&next.format)
    .bind(next.waiting_room)
    .bind(next.auto_record)
    .bind(&next.record_quality)
    .execute(&state.db)
    .await?;
    if let Some(code) = &room_code {
        crate::rooms::apply_session_options(&state.db, code, &next).await?;
    }
    Ok(next)
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateMeetingReq {
    /// 1-140 caracteres (depois de `trim`).
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// `video` (omissão) | `voice`.
    #[serde(default = "default_kind")]
    #[schema(default = "video")]
    pub kind: String,
    pub starts_at: DateTime<Utc>,
    /// 5-1440 minutos.
    #[serde(default = "default_duration")]
    #[schema(default = 30)]
    pub duration_min: i32,
    #[serde(default)]
    pub invitee_ids: Vec<Uuid>,
    /// Endereços de email de convidados **sem conta aqui**. Cada um recebe o
    /// seu convite com o `.ics`; entram pela porta de convidado (nome + sala de
    /// espera), como manda a R290. Máximo 50 por reunião.
    #[serde(default)]
    pub external_emails: Vec<String>,
    #[serde(default)]
    pub room_ref: Option<Uuid>,
    // Recorrência
    pub recurrence_freq: Option<String>,
    #[serde(default = "default_rrule_interval")]
    #[schema(default = 1)]
    pub recurrence_interval: i16,
    pub recurrence_until: Option<NaiveDate>,
    pub recurrence_count: Option<i16>,
    /// Dias da semana para freq=weekly: "MON,WED,FRI"
    pub recurrence_byday: Option<String>,
    #[serde(flatten)]
    pub options: SessionOptions,
    /// Avisar os convidados por SMS ao agendar (sms_notify).
    #[serde(default)]
    pub sms_invite: bool,
    /// Lembrete por SMS N minutos antes (5–1440). Nulo = sem lembrete.
    #[serde(default)]
    pub sms_reminder_min: Option<i32>,
}

fn default_kind() -> String {
    "video".into()
}
fn default_duration() -> i32 {
    30
}
fn default_rrule_interval() -> i16 {
    1
}

// ---------- deteção de colisão ----------

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ParticipantConflict {
    pub user_id: Uuid,
    pub username: String,
    pub meeting_id: Uuid,
    pub meeting_title: String,
    pub starts_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct RoomConflict {
    pub meeting_id: Uuid,
    pub meeting_title: String,
    pub starts_at: DateTime<Utc>,
}

/// Sobreposições encontradas. As de participantes só avisam; as de sala
/// física bloqueiam a criação.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Conflicts {
    pub participants: Vec<ParticipantConflict>,
    pub room: Vec<RoomConflict>,
}

/// Deteta sobreposições de agenda (para os utilizadores dados) e de sala
/// física, na janela [starts_at, starts_at+duration]. Ignora `exclude`.
/// Sobreposição: a.start < b.end AND b.start < a.end.
async fn detect_conflicts(
    state: &AppState,
    starts_at: DateTime<Utc>,
    duration_min: i32,
    user_ids: &[Uuid],
    room_ref: Option<Uuid>,
    exclude: Option<Uuid>,
) -> Result<Conflicts, ApiError> {
    let ends_at = starts_at + chrono::Duration::minutes(duration_min as i64);

    let participants: Vec<ParticipantConflict> = if user_ids.is_empty() {
        vec![]
    } else {
        sqlx::query_as(
            r#"
            SELECT DISTINCT part.user_id, u.username,
                   m.id AS meeting_id, m.title AS meeting_title, m.starts_at
            FROM meetings m
            JOIN LATERAL (
                SELECT m.owner_id AS user_id
                UNION
                SELECT i.user_id FROM meeting_invitees i
                WHERE i.meeting_id = m.id AND i.status <> 'declined'
            ) part ON part.user_id = ANY($3)
            JOIN users u ON u.id = part.user_id
            WHERE m.starts_at < $2
              AND (m.starts_at + make_interval(mins => m.duration_min)) > $1
              AND ($4::uuid IS NULL OR m.id <> $4)
            ORDER BY m.starts_at
            "#,
        )
        .bind(starts_at)
        .bind(ends_at)
        .bind(user_ids)
        .bind(exclude)
        .fetch_all(&state.db)
        .await?
    };

    let room: Vec<RoomConflict> = match room_ref {
        None => vec![],
        Some(r) => {
            sqlx::query_as(
                r#"
            SELECT m.id AS meeting_id, m.title AS meeting_title, m.starts_at
            FROM meetings m
            WHERE m.room_ref = $1
              AND m.starts_at < $3
              AND (m.starts_at + make_interval(mins => m.duration_min)) > $2
              AND ($4::uuid IS NULL OR m.id <> $4)
            ORDER BY m.starts_at
            "#,
            )
            .bind(r)
            .bind(starts_at)
            .bind(ends_at)
            .bind(exclude)
            .fetch_all(&state.db)
            .await?
        }
    };

    Ok(Conflicts { participants, room })
}

/// Marca em quarentena quem não respondeu (ainda 'pending') a reuniões que
/// já começaram, em toda a base. Idempotente. Corre só na tarefa de fundo
/// (`run_quarantine_sweeper`): NUNCA num handler, porque o custo cresce com
/// todos os convidados que nunca responderam (medido a 2026-09-17: 1,2-1,8 s
/// com 287 000 convidados, e corria em cada `GET /api/meetings`).
///
/// O `NOT EXISTS` filtra antes de inserir o que já está em quarentena: o
/// `ON CONFLICT` sozinho pagava uma inserção especulativa por linha repetida
/// (48 000 por passagem). Fica na mesma para a corrida entre réplicas.
///
/// Não é incremental por `starts_at` de propósito: uma reunião criada com
/// início no passado, ou remarcada para trás pela v1, nunca entraria numa
/// janela «desde a última passagem».
pub async fn quarantine_sweep(db: &sqlx::PgPool) -> Result<u64, ApiError> {
    let res = sqlx::query(
        "INSERT INTO meet_quarantine (user_id, meeting_id)
         SELECT i.user_id, i.meeting_id FROM meeting_invitees i
         JOIN meetings m ON m.id = i.meeting_id
         WHERE i.status = 'pending' AND m.starts_at < now()
           AND NOT EXISTS (
                 SELECT 1 FROM meet_quarantine q
                 WHERE q.user_id = i.user_id AND q.meeting_id = i.meeting_id)
         ON CONFLICT DO NOTHING",
    )
    .execute(db)
    .await?;
    Ok(res.rows_affected())
}

/// A mesma marcação, limitada ao que `quarantine_analytics` lê: membros da
/// organização e reuniões começadas nos últimos `days` dias. Deixa a
/// analítica exacta sem esperar pela tarefa de fundo, a um custo que depende
/// da organização e não da base inteira (5-26 ms nas orgs maiores da base
/// semeada).
async fn quarantine_sweep_org(db: &sqlx::PgPool, org_id: Uuid, days: i32) -> Result<u64, ApiError> {
    let in_org = crate::org::quarantine_subject_in_org_sql("$1", "i.user_id");
    let res = sqlx::query(&format!(
        "INSERT INTO meet_quarantine (user_id, meeting_id)
         SELECT i.user_id, i.meeting_id FROM meeting_invitees i
         JOIN meetings m ON m.id = i.meeting_id
         WHERE i.status = 'pending'
           AND m.starts_at >= now() - make_interval(days => $2)
           AND m.starts_at < now()
           AND {in_org}
           AND NOT EXISTS (
                 SELECT 1 FROM meet_quarantine q
                 WHERE q.user_id = i.user_id AND q.meeting_id = i.meeting_id)
         ON CONFLICT DO NOTHING"
    ))
    .bind(org_id)
    .bind(days)
    .execute(db)
    .await?;
    Ok(res.rows_affected())
}

/// Tarefa de fundo da quarentena: uma passagem de `quarantine_sweep` a cada
/// `every`, a primeira logo ao arrancar. Pára quando `stop` é cancelado —
/// entre passagens; uma passagem em curso acaba antes de sair.
pub async fn run_quarantine_sweeper(
    db: sqlx::PgPool,
    every: std::time::Duration,
    stop: tokio_util::sync::CancellationToken,
) {
    let mut ticker = tokio::time::interval(every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = ticker.tick() => {}
        }
        match quarantine_sweep(&db).await {
            Ok(n) if n > 0 => tracing::info!(added = n, "quarantine sweep"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "quarantine sweep failed"),
        }
    }
}

/// A reunião criada (campos de `Meeting` ao nível de topo) mais os avisos de
/// colisão de agenda.
#[derive(Serialize, utoipa::ToSchema)]
pub struct CreateMeetingResp {
    #[serde(flatten)]
    pub meeting: Meeting,
    #[serde(flatten)]
    pub options: SessionOptions,
    pub conflicts: Conflicts,
    /// Só presente quando o pedido trouxe opções de SMS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sms: Option<crate::sms_notify::MeetingSmsReport>,
}

#[utoipa::path(
    post, path = "/api/meetings", tag = "meetings",
    security(("session" = [])),
    request_body = CreateMeetingReq,
    responses(
        (status = 200, body = CreateMeetingResp),
        (status = 400, body = crate::openapi::ErrorBody, description = "título, `kind` ou duração inválidos"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 409, body = crate::openapi::ErrorBody, description = "quota de reuniões da organização atingida, ou sala física já reservada nesse horário"),
    )
)]
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<CreateMeetingReq>,
) -> Result<Json<CreateMeetingResp>, ApiError> {
    let title = req.title.trim();
    if title.is_empty() || title.len() > 140 {
        return Err(ApiError::BadRequest("title must be 1-140 chars".into()));
    }
    if !matches!(req.kind.as_str(), "video" | "voice") {
        return Err(ApiError::BadRequest(
            "kind must be 'video' or 'voice'".into(),
        ));
    }
    if !(5..=1440).contains(&req.duration_min) {
        return Err(ApiError::BadRequest("duration must be 5-1440 min".into()));
    }
    // Os endereços externos validam-se ANTES de escrever: um endereço mal
    // formado no meio da lista não pode deixar meia reunião criada.
    let externos = normalize_external_emails(&req.external_emails)?;
    // `sessions.create` (ADR-0008 §1): o poder de criar, avaliado sobre o dono.
    crate::org::require_session_create(&state, auth.user_id, None).await?;
    req.options.validate()?;
    if let Some(min) = req.sms_reminder_min {
        if !crate::sms_notify::REMINDER_MIN_RANGE.contains(&min) {
            return Err(ApiError::BadRequest(
                "sms_reminder_min tem de estar entre 5 e 1440".into(),
            ));
        }
        // As instâncias de uma série nascem sem lembrete; aceitar o campo aqui
        // era prometer um SMS por ocorrência e mandar só o primeiro.
        if req.recurrence_freq.is_some() {
            return Err(ApiError::Unprocessable(
                "sms.reminder_recurring_unsupported: lembrete por SMS ainda não existe em reuniões recorrentes".into(),
            ));
        }
    }
    // Permissão ANTES de criar: pedir SMS sem poder enviá-los recusa o pedido.
    let sms_org = if req.sms_invite || req.sms_reminder_min.is_some() {
        Some(crate::sms_notify::authorize(&state, auth.user_id).await?)
    } else {
        None
    };

    // Organização em cujo contexto a reunião nasce (migração 0104): a
    // primeira organização ACTIVA do criador — mesma heurística que já
    // servia só para a quota abaixo, agora também gravada em `meetings.org_id`
    // (ver `meeting_in_org`/`v1_meetings`/`v1_meeting_notes`, que passam a
    // confiar nesta coluna e não em pertença inferida). `None` só para uma
    // conta sem organização nenhuma — a reunião nasce sem dono-de-org.
    let creator_org_id = crate::org::orgs_of_user(&state, auth.user_id)
        .await
        .first()
        .copied();

    // Quota de reuniões da organização (agenda): conta as reuniões cujo dono é
    // membro da org do criador. NULL => ilimitado.
    if let Some(org_id) = creator_org_id {
        let limit: Option<i32> =
            sqlx::query_scalar("SELECT max_meetings FROM organizations WHERE id = $1")
                .bind(org_id)
                .fetch_one(&state.db)
                .await?;
        if let Some(max) = limit {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM meetings WHERE owner_id IN
                     (SELECT user_id FROM org_members WHERE org_id = $1)",
            )
            .bind(org_id)
            .fetch_one(&state.db)
            .await?;
            if count >= max as i64 {
                return Err(ApiError::Conflict(format!(
                    "limite de reuniões da organização atingido ({max})"
                )));
            }
        }
    }

    // Colisão de agenda (anfitrião + convidados) e de sala física, antes de criar.
    let mut all_users: Vec<Uuid> = req
        .invitee_ids
        .iter()
        .copied()
        .filter(|u| *u != auth.user_id)
        .collect();
    all_users.push(auth.user_id);
    let conflicts = detect_conflicts(
        &state,
        req.starts_at,
        req.duration_min,
        &all_users,
        req.room_ref,
        None,
    )
    .await?;

    // Uma sala física não pode acolher duas reuniões em simultâneo — bloqueio.
    // (A colisão de agenda de participantes só avisa; eles aceitam/recusam.)
    if !conflicts.room.is_empty() {
        let other = &conflicts.room[0];
        return Err(ApiError::Conflict(format!(
            "a sala presencial já está reservada por «{}» nesse horário",
            other.meeting_title
        )));
    }

    // A SALA NASCE AQUI, antes da transacção (migração 0114). Era criada só no
    // `start`, e por isso uma reunião agendada não tinha link nenhum para
    // partilhar: nem botão de copiar, nem URL no `.ics`, nem `join_url`
    // utilizável na v1. Fica fora da transacção porque `insert_room` recebe a
    // pool; o pior caso de a transacção abortar a seguir é uma sala vazia sem
    // reunião, que não é alcançável por ninguém (o código nunca foi dado) e
    // que nada no sistema confunde com uma sala a decorrer.
    let room = criar_sala_da_reuniao(&state, auth.user_id, title, &req.options).await?;

    // ANTES da transacção: as consultas do dono usam a pool.
    let dono = dono_do_evento(&state, auth.user_id).await;
    let mut tx = state.db.begin().await?;
    let meeting: Meeting = sqlx::query_as(&format!(
        "INSERT INTO meetings (owner_id, title, description, kind, starts_at, duration_min, room_ref,
                               recurrence_freq, recurrence_interval, recurrence_until, recurrence_count, recurrence_byday,
                               format, waiting_room, auto_record, record_quality, sms_reminder_min, org_id,
                               room_code)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)
         RETURNING {MEETING_COLUMNS}"
    ))
    .bind(auth.user_id)
    .bind(title)
    .bind(req.description.trim().chars().take(4000).collect::<String>())
    .bind(&req.kind)
    .bind(req.starts_at)
    .bind(req.duration_min)
    .bind(req.room_ref)
    .bind(&req.recurrence_freq)
    .bind(req.recurrence_interval)
    .bind(req.recurrence_until)
    .bind(req.recurrence_count)
    .bind(&req.recurrence_byday)
    .bind(&req.options.format)
    .bind(req.options.waiting_room)
    .bind(req.options.auto_record)
    .bind(&req.options.record_quality)
    .bind(req.sms_reminder_min)
    .bind(creator_org_id)
    .bind(&room.code)
    .fetch_one(&mut *tx)
    .await?;

    for uid in req.invitee_ids.iter().filter(|u| **u != auth.user_id) {
        sqlx::query(
            "INSERT INTO meeting_invitees (meeting_id, user_id) VALUES ($1, $2)
             ON CONFLICT DO NOTHING",
        )
        .bind(meeting.id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    }

    for email in &externos {
        sqlx::query(
            "INSERT INTO meeting_external_invitees (meeting_id, email, invited_by)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(meeting.id)
        .bind(email)
        .bind(auth.user_id)
        .execute(&mut *tx)
        .await?;
    }

    // A reunião, os convidados e o registo do `meeting.created`: uma
    // transacção (trabalho nº3). Fecha a janela em que um SIGTERM apagava o
    // aviso sem deixar rasto, E de passagem torna atómico o que já não era —
    // a reunião e os seus convidados eram duas escritas soltas, e uma falha
    // no meio deixava uma reunião sem as pessoas convidadas.
    let fila = match dono {
        Some(d) => {
            let ctx = monta_meeting_webhook(d, &meeting, "meeting.created");
            enqueue_meeting_webhook(&mut tx, ctx, "meeting.created").await?
        }
        None => Vec::new(),
    };
    tx.commit().await?;

    // Depois do commit: HTTP para fora, notificações e as instâncias filhas não
    // seguram locks. As recorrentes já eram escritas à parte (cada instância é
    // uma linha própria) — ficam onde estavam em efeito, só mais abaixo.
    if meeting.recurrence_freq.is_some() {
        let invitees: Vec<Uuid> = req
            .invitee_ids
            .iter()
            .filter(|u| **u != auth.user_id)
            .copied()
            .collect();
        generate_instances(&state.db, &meeting, &invitees).await;
    }
    crate::webhooks::envia(&state, "meeting.created", fila).await;
    crate::notifications::meeting_invited(&state, &meeting, auth.user_id, &req.invitee_ids).await;
    // Os externos não passam pelo centro de notificações (não têm conta nem
    // preferências): é um email directo, best-effort, com o `.ics` deste
    // endereço. Depois do commit, como o resto do que sai para fora.
    for email in &externos {
        crate::meeting_invite_mail::send_best_effort(&state, &meeting, email).await;
    }

    let sms = match sms_org {
        None => None,
        Some(org_id) => {
            let invite = if req.sms_invite {
                let meeting_ref = crate::sms_notify::MeetingRef {
                    id: meeting.id,
                    owner_id: meeting.owner_id,
                    title: &meeting.title,
                    starts_at: meeting.starts_at,
                };
                Some(
                    crate::sms_notify::queue_for_meeting(
                        &state,
                        org_id,
                        &meeting_ref,
                        &req.invitee_ids,
                        crate::sms::Purpose::MeetingInvite,
                    )
                    .await?,
                )
            } else {
                None
            };
            Some(crate::sms_notify::MeetingSmsReport {
                invite,
                reminder_min: req.sms_reminder_min,
            })
        }
    };

    Ok(Json(CreateMeetingResp {
        meeting,
        options: req.options,
        conflicts,
        sms,
    }))
}

/// Dispara um evento de reunião para os webhooks das organizações do dono.
/// O link usa o domínio de produção da org, se configurado (settings).
/// **Registra** as entregas de um evento de reunião na transacção de quem
/// chama (trabalho nº3). Devolve o que há a enviar depois do commit.
///
/// Era um `fire` disparado numa tarefa à parte: entre o `COMMIT` que criava ou
/// arrancava a reunião e o `INSERT` da entrega havia uma janela em que um
/// SIGTERM apagava o aviso sem deixar rasto — e o `meeting.created` é o que um
/// ERP integrado usa para saber que há reunião.
///
/// **O contexto LÊ-SE ANTES de abrir a transacção** — ver
/// [`contexto_meeting_webhook`]. Segurar uma transacção enquanto se pede outra
/// ligação à pool é a armadilha que a `delonix-meet-backend` avisa pelo nome: o
/// `acquire` espera, e sob a pool pequena dos testes o handler estoura. Foi
/// exactamente o que esta função fazia na primeira versão.
/// O que o registo de um evento de reunião precisa, calculado **fora** da
/// transacção: as organizações do dono, o texto e o payload. As duas consultas
/// que isto faz (`orgs_of_user`, `primary_domain`) usam a pool, e por isso não
/// podem correr com uma transacção aberta na mão.
pub(crate) struct ContextoWebhook {
    orgs: Vec<Uuid>,
    text: String,
    payload: serde_json::Value,
}

/// Prepara o contexto. `None` quando não há nada a enviar (dono sem organização).
/// O que se sabe do DONO antes de a reunião existir: as organizações e a base
/// do link. **Lê-se ANTES de abrir a transacção** — as duas consultas usam a
/// pool, e pedir uma segunda ligação com uma transacção na mão é a armadilha que
/// a `delonix-meet-backend` avisa pelo nome («um handler que segura duas
/// ligações espera 30 s pelo acquire e responde 500»). Foi o que a primeira
/// versão deste trabalho fez, e foi um teste pré-existente que o apanhou.
pub(crate) struct DonoDoEvento {
    orgs: Vec<Uuid>,
    base: String,
}

/// `None` quando não há nada a enviar (dono sem organização).
pub(crate) async fn dono_do_evento(state: &Arc<AppState>, owner: Uuid) -> Option<DonoDoEvento> {
    let orgs = crate::org::orgs_of_user(state, owner).await;
    if orgs.is_empty() {
        return None;
    }
    let domain = crate::org::primary_domain(state, owner).await;
    let base = if domain.is_empty() {
        String::new()
    } else {
        format!("https://{domain}")
    };
    Some(DonoDoEvento { orgs, base })
}

/// Monta o texto e o payload. **Puro** — nada de IO, por isso corre sem
/// problema com a transacção aberta, que é onde a reunião já existe.
pub(crate) fn monta_meeting_webhook(
    dono: DonoDoEvento,
    meeting: &Meeting,
    event: &'static str,
) -> ContextoWebhook {
    let DonoDoEvento { orgs, base } = dono;
    let link = meeting
        .room_code
        .as_ref()
        .map(|c| format!("{base}/#/r/{c}"))
        .unwrap_or_default();
    let when = meeting.starts_at.format("%Y-%m-%d %H:%M UTC");
    let sufixo = if link.is_empty() {
        String::new()
    } else {
        format!(" · {link}")
    };
    // `meeting.ended` não fala do `starts_at` (não é «termina PARA»,
    // é um facto já consumado) — os outros dois continuam com a frase
    // original.
    let text = if event == "meeting.ended" {
        format!("Reunião «{}» terminou{sufixo}", meeting.title)
    } else {
        let verb = if event == "meeting.started" {
            "começou"
        } else {
            "agendada"
        };
        format!("Reunião «{}» {verb} para {when}{sufixo}", meeting.title)
    };
    let payload = serde_json::json!({
        "meeting_id": meeting.id,
        "title": meeting.title,
        "kind": meeting.kind,
        "starts_at": meeting.starts_at,
        "duration_min": meeting.duration_min,
        "room_code": meeting.room_code,
        "link": link,
    });
    ContextoWebhook {
        orgs,
        text,
        payload,
    }
}

pub(crate) async fn enqueue_meeting_webhook(
    conn: &mut sqlx::PgConnection,
    ctx: ContextoWebhook,
    event: &'static str,
) -> Result<Vec<crate::webhooks::Enfileirada>, sqlx::Error> {
    let ContextoWebhook {
        orgs,
        text,
        payload,
    } = ctx;
    let mut fila = Vec::new();
    for org_id in orgs {
        fila.extend(
            crate::webhooks::enqueue(
                &mut *conn,
                org_id,
                &crate::webhooks::Event {
                    name: event,
                    title: "Delonix Meet".into(),
                    text: text.clone(),
                    payload: payload.clone(),
                },
            )
            .await?,
        );
    }
    Ok(fila)
}

/// Tempo de graça entre a sala ficar vazia e considerarmos a acta por IA
/// encalhada. Dá tempo ao fluxo normal — o `PUT .../minutes` do cliente
/// (que já chama `ai::enqueue_mom_summary`) mais a fila `mom_summary_due`
/// (`ai.rs`, até três tentativas com 2 e 10 minutos de intervalo) — de
/// terminar sozinho antes de reenfileirarmos por cima.
const GRACA_REENFILEIRAMENTO_MOM_MIN: i64 = 15;

/// Chamado quando uma sala fica genuinamente vazia (peers E sala de espera)
/// — por `signaling::expire_disconnected` (via [`sweep_expired_seats`], a
/// fonte normal) ou, raramente, por um `leave()` imediato que já a esvaziou.
/// Dispara `meeting.ended` e reenfileira defensivamente o resumo da acta —
/// SÓ quando a sala tem mesmo uma reunião associada: uma sala ad-hoc ou
/// pessoal não tem `room_code` em nenhuma linha de `meetings`, e não produz
/// nada aqui. As duas metades são independentes — uma falhar não impede a
/// outra — e ambas best-effort, como o resto dos webhooks.
pub(crate) async fn on_room_emptied(state: Arc<AppState>, room_id: Uuid) {
    let code: Option<(String,)> = sqlx::query_as("SELECT code FROM rooms WHERE id = $1")
        .bind(room_id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten();
    let Some((code,)) = code else { return };

    // `started_at IS NOT NULL` é o que impede o falso `meeting.ended`: desde a
    // migração 0114 a sala existe assim que a reunião é agendada, por isso
    // alguém que abra o link na véspera, espreite e saia esvazia uma sala cuja
    // reunião ainda nem começou. E `ORDER BY started_at DESC` desempata as
    // ocorrências de uma série, que PARTILHAM o código da sala: a que acabou é
    // a última que começou.
    let meeting: Option<Meeting> = sqlx::query_as(&format!(
        "SELECT {MEETING_COLUMNS} FROM meetings
          WHERE room_code = $1 AND started_at IS NOT NULL
          ORDER BY started_at DESC LIMIT 1"
    ))
    .bind(&code)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    let Some(meeting) = meeting else { return };

    if let Err(e) = sqlx::query("UPDATE meetings SET ended_at = now() WHERE id = $1")
        .bind(meeting.id)
        .execute(&state.db)
        .await
    {
        tracing::warn!(meeting_id = %meeting.id, error = %e, "a hora do fim da reunião não ficou gravada");
    }
    fire_meeting_ended(&state, &meeting).await;
    reenfileira_mom_se_encalhada(&state, meeting.id).await;
}

/// Varre os lugares reservados expirados (`signaling::expire_disconnected`) e
/// chama [`on_room_emptied`] para cada sala que isso deixou vazia — a mesma
/// lógica do cron em `lib.rs`, extraída para que os testes de integração a
/// possam invocar directamente (com `janela = Duration::ZERO` para expirar
/// já, por exemplo) em vez de esperar por um temporizador real, que
/// `TestApp` não arranca. Devolve quantos lugares expiraram.
pub async fn sweep_expired_seats(state: &Arc<AppState>, janela: std::time::Duration) -> usize {
    let (n, esvaziadas) = state.hub.expire_disconnected(janela);
    for room_id in esvaziadas {
        on_room_emptied(state.clone(), room_id).await;
    }
    n
}

/// Regista e envia o `meeting.ended`. Sem escrita de negócio para emparelhar
/// (ao contrário de `start`, que grava o `room_code` na mesma transacção), por
/// isso regista directamente numa ligação adquirida — o mesmo padrão de
/// `broadcast::fire_stream_event` para um evento disparado fora do pedido
/// HTTP que o originou.
async fn fire_meeting_ended(state: &Arc<AppState>, meeting: &Meeting) {
    let Some(dono) = dono_do_evento(state, meeting.owner_id).await else {
        return;
    };
    let ctx = monta_meeting_webhook(dono, meeting, "meeting.ended");
    let mut conn = match state.db.acquire().await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(meeting_id = %meeting.id, error = %e, "meeting.ended: sem ligação à base");
            return;
        }
    };
    let fila = match enqueue_meeting_webhook(&mut conn, ctx, "meeting.ended").await {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(meeting_id = %meeting.id, error = %e, "meeting.ended: registo da entrega falhou");
            return;
        }
    };
    drop(conn);
    crate::webhooks::envia(state, "meeting.ended", fila).await;
}

/// Estado mínimo de `meetings` para decidir se a acta por IA encalhou.
#[derive(sqlx::FromRow)]
struct EstadoMom {
    transcript: String,
    minutes: String,
    minutes_ai_at: Option<DateTime<Utc>>,
    mom_queued_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

/// Reenfileira o resumo da acta quando os dados chegaram (transcrição ou ata
/// não vazias) mas `minutes_ai_at` continua por preencher passado o tempo de
/// graça — o caso mais comum de falha silenciosa (o processamento nunca
/// correu, ou correu e esgotou as tentativas). NÃO cobre o caso em que
/// ninguém gravou nada: essa falha fica para uma fase futura.
async fn reenfileira_mom_se_encalhada(state: &Arc<AppState>, meeting_id: Uuid) {
    let estado: Option<EstadoMom> = sqlx::query_as(
        "SELECT transcript, minutes, minutes_ai_at, mom_queued_at, created_at
           FROM meetings WHERE id = $1",
    )
    .bind(meeting_id)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    let Some(estado) = estado else { return };

    if estado.minutes_ai_at.is_some() {
        return; // já tem ata final — nada a fazer
    }
    let ha_dados = !estado.transcript.trim().is_empty() || !estado.minutes.trim().is_empty();
    if !ha_dados {
        return; // ninguém gravou nada — fora do âmbito (ver doc acima)
    }
    // Referência: o último pedido explícito (`mom_queued_at`), ou o
    // nascimento da reunião se nunca chegou a ser pedido.
    let referencia = estado.mom_queued_at.unwrap_or(estado.created_at);
    if Utc::now() - referencia < ChronoDuration::minutes(GRACA_REENFILEIRAMENTO_MOM_MIN) {
        return; // ainda dentro da janela normal (fila + retries)
    }

    let mut conn = match state.db.acquire().await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(%meeting_id, error = %e, "reenfileiramento defensivo da acta: sem ligação");
            return;
        }
    };
    match crate::ai::enqueue_mom_summary(&mut conn, meeting_id).await {
        Ok(()) => tracing::info!(%meeting_id, "acta encalhada — reenfileirada defensivamente"),
        Err(e) => {
            tracing::warn!(%meeting_id, error = %e, "reenfileiramento defensivo da acta falhou")
        }
    }
}

/// Só o dono ou um convidado pode arrancar/exportar a reunião. Antes desta
/// função, `start` e `ics` repetiam a mesma verificação lado a lado
/// (ADR-0004, Fase 3).
async fn is_owner_or_invitee(
    state: &AppState,
    meeting_id: Uuid,
    owner_id: Uuid,
    user_id: Uuid,
) -> Result<bool, ApiError> {
    if owner_id == user_id {
        return Ok(true);
    }
    let row: Option<(i32,)> =
        sqlx::query_as("SELECT 1 FROM meeting_invitees WHERE meeting_id = $1 AND user_id = $2")
            .bind(meeting_id)
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    Ok(row.is_some())
}

/// Convidados que ainda não estão na sala (participantes ativos menos quem
/// já está dentro e o próprio anfitrião). O alvo do "toca ao vivo" que
/// `start`, `ring_upcoming_meetings` (cron) e `meetings_v1::ring` (API
/// pública) reimplementavam cada um à sua maneira (ADR-0004, Fase 3).
pub(crate) async fn invitees_to_ring(
    state: &AppState,
    meeting_id: Uuid,
    owner_id: Uuid,
    room_code: &str,
) -> std::collections::HashSet<Uuid> {
    let already_in: std::collections::HashSet<Uuid> =
        match sqlx::query_as::<_, (Uuid,)>("SELECT id FROM rooms WHERE code = $1")
            .bind(room_code)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten()
        {
            Some((rid,)) => state.hub.users_in_room(rid),
            None => Default::default(),
        };

    let invitees: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT user_id FROM meeting_invitees WHERE meeting_id = $1 AND status <> 'declined'",
    )
    .bind(meeting_id)
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();

    invitees
        .into_iter()
        .map(|(uid,)| uid)
        .filter(|uid| !already_in.contains(uid) && *uid != owner_id)
        .collect()
}

/// Regista a chamada e toca aos alvos já filtrados por `invitees_to_ring`.
/// O `register_call` é o que falta para quem atende entrar directo na sala
/// em vez de cair na sala de espera — mesma mecânica nos três chamadores.
pub(crate) async fn register_and_ring(
    state: &Arc<AppState>,
    room_code: &str,
    owner_id: Uuid,
    owner_name: &str,
    targets: std::collections::HashSet<Uuid>,
    kind: &str,
    title: &str,
) -> (Vec<Uuid>, Vec<Uuid>) {
    state
        .presence
        .register_call(room_code.to_string(), owner_id, targets.clone());
    crate::presence::ring_users(state, owner_id, owner_name, targets, room_code, kind, title).await
}

/// Reuniões do utilizador: as que criou + aquelas para que foi convidado.
#[utoipa::path(
    get, path = "/api/meetings", tag = "meetings",
    security(("session" = [])),
    params(crate::search::SearchParams),
    responses(
        (status = 200, body = Vec<MeetingItem>, description = "Sem parâmetros: reuniões criadas pelo utilizador e aquelas para que foi convidado, por data. Com parâmetros de pesquisa: a página do ADR-0007 (`items`, `next_page_token`, `total`, `groups`)."),
        (status = 400, description = "Códigos `search.*` e `page.invalid_token` (docs/reference/pesquisa.md §2.4).", body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    axum::extract::Query(params): axum::extract::Query<crate::search::SearchParams>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    if params.is_search() {
        let page = crate::search::list_meetings(&state, auth.user_id, &params).await?;
        return Ok(Json(page).into_response());
    }
    // Sem varredura da quarentena aqui: esta lista não lê `meet_quarantine`.
    // Parte dos dois índices (`meetings_owner_idx`, `meeting_invitees_user_idx`)
    // e só depois junta `meetings`: um `WHERE m.owner_id = $1 OR i.user_id IS NOT
    // NULL` obriga a varrer a tabela inteira. O `UNION` tira o duplicado do dono
    // que também é convidado.
    let items: Vec<MeetingItem> = sqlx::query_as(
        r#"
        WITH mine AS (
            SELECT id FROM meetings WHERE owner_id = $1
            UNION
            SELECT meeting_id FROM meeting_invitees WHERE user_id = $1
        )
        SELECT m.id, m.owner_id, u.username AS owner_name, m.title, m.description,
               m.kind, m.starts_at, m.duration_min, m.room_code, m.started_at,
               (m.owner_id = $1) AS is_owner, m.minutes,
               m.room_ref, mr.name AS room_name,
               CASE WHEN m.owner_id = $1 THEN 'owner' ELSE COALESCE(i.status, 'pending') END AS my_status,
               m.recurrence_freq, m.recurrence_interval, m.recurrence_parent_id,
               m.format, m.waiting_room, m.auto_record, m.record_quality,
               (SELECT COUNT(*) FROM meeting_invitees ic WHERE ic.meeting_id = m.id) AS invitee_count,
               -- Só o prefixo com forma de identificador (`odoo:…` → `odoo`); uma
               -- referência que não declara sistema é `api`. A referência inteira
               -- é da integração e nunca sai pela BFF.
               CASE WHEN x.external_ref IS NULL THEN NULL
                    WHEN x.external_ref ~ '^[A-Za-z0-9_-]{1,32}:'
                    THEN lower(split_part(x.external_ref, ':', 1))
                    ELSE 'api' END AS external_source
        FROM mine
        JOIN meetings m ON m.id = mine.id
        JOIN users u ON u.id = m.owner_id
        LEFT JOIN meeting_invitees i ON i.meeting_id = m.id AND i.user_id = $1
        LEFT JOIN meeting_rooms mr ON mr.id = m.room_ref
        LEFT JOIN meeting_external_refs x ON x.meeting_id = m.id
        ORDER BY m.starts_at ASC
        "#,
    )
    .bind(auth.user_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(items).into_response())
}

#[utoipa::path(
    delete, path = "/api/meetings/{meeting_id}", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 204, description = "Apagada."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe ou não é o dono"),
    )
)]
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<axum::http::StatusCode, ApiError> {
    // ANTES do DELETE, e com o que o `.ics` de cancelamento precisa: depois
    // dele não há `SEQUENCE`, nem sala, nem endereços externos para ler.
    let audience =
        crate::notifications::meeting_audience_for_cancel(&state, id, auth.user_id).await;
    let res = sqlx::query("DELETE FROM meetings WHERE id = $1 AND owner_id = $2")
        .bind(id)
        .bind(auth.user_id)
        .execute(&state.db)
        .await?;
    if res.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    crate::notifications::meeting_cancelled(&state, audience).await;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct MinutesReq {
    #[serde(default)]
    pub minutes: String,
    #[serde(default)]
    pub transcript: String,
    /// Se dado, associa/cria pela sala em vez do id da reunião.
    #[serde(default)]
    pub room_code: Option<String>,
}

/// O estado do resumo da acta pelo LLM, devolvido no `202` de
/// `POST …/minutes/summary`: é a «operação a consultar» que a checklist da
/// `delonix-meet-api` pede para trabalho assíncrono.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct MomSummaryState {
    /// Quando o pedido entrou na fila.
    pub queued_at: Option<chrono::DateTime<Utc>>,
    /// Quantas tentativas já foram gastas (tecto de 3).
    pub attempts: i32,
    /// Quando a próxima tentativa pode correr. `null` = pronta já.
    pub next_attempt_at: Option<chrono::DateTime<Utc>>,
    /// Preenchido quando o resumo FICOU. É o que o Odoo lê para saber que a
    /// ata é a versão final.
    pub summarized_at: Option<chrono::DateTime<Utc>>,
}

/// Pede (ou repete) o resumo da acta pelo LLM local.
///
/// PORQUE EXISTE (trabalho nº4): o resumo era um `tokio::spawn` com um só
/// chamador. Se o Ollama estivesse em baixo ou o pod reiniciasse, não havia
/// coluna de estado, nem varredor, nem forma de pedir outra vez — a ata por
/// regras ficava, mas o Odoo passava a ver para sempre uma reunião sem ata
/// final, sem ninguém poder corrigir.
///
/// Repetir é SEGURO e deliberadamente idempotente no efeito: põe o pedido na
/// fila com as tentativas a zero. Se o resumo já existir, a fila não o
/// selecciona (`minutes_ai_at IS NULL` no `ready_when`), e a resposta mostra-o
/// em `summarized_at` — quem chamou vê que não havia nada a fazer.
#[utoipa::path(
    post, path = "/api/meetings/{meeting_id}/minutes/summary", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 202, body = MomSummaryState, description = "Na fila. O estado lê-se aqui e em `GET /api/meetings`."),
        (status = 401, body = crate::openapi::ErrorBody, description = "sessão inválida"),
        (status = 404, body = crate::openapi::ErrorBody, description = "a reunião não existe, ou não é dono nem convidado"),
        (status = 422, body = crate::openapi::ErrorBody, description = "`mom.no_transcript`: sem transcrição suficiente para valer um resumo"),
    )
)]
pub async fn request_mom_summary(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<MomSummaryState>), ApiError> {
    // A MESMA regra de acesso do `save_minutes`: dono ou convidado. A quem não
    // chega dá-se `404` e não se confirma que a reunião existe.
    // `(i32,)` e não `(i64,)`: o `length()` do Postgres devolve `integer`, e
    // descodificá-lo como `bigint` falha no sqlx — o handler respondia `500`
    // opaco em vez do `422`. O SQL é de runtime neste repo (zero macros
    // `query!`), por isso o tipo errado só aparece a correr.
    let transcript_len: Option<(i32,)> = sqlx::query_as(
        "SELECT length(btrim(COALESCE(m.transcript, ''))) FROM meetings m
         LEFT JOIN meeting_invitees i ON i.meeting_id = m.id AND i.user_id = $2
         WHERE m.id = $1 AND (m.owner_id = $2 OR i.user_id IS NOT NULL)",
    )
    .bind(id)
    .bind(auth.user_id)
    .fetch_optional(&state.db)
    .await?;
    let Some((len,)) = transcript_len else {
        return Err(ApiError::NotFound);
    };
    if len < 80 {
        return Err(delonix_meet_core::DomainError::precondition(
            "mom.no_transcript",
            "esta reunião não tem transcrição suficiente para valer um resumo",
        )
        .into());
    }
    let mut conn = state.db.acquire().await?;
    crate::ai::enqueue_mom_summary(&mut conn, id).await?;
    let (queued_at, attempts, next_attempt_at, summarized_at) = sqlx::query_as(
        "SELECT mom_queued_at, mom_attempts, mom_next_attempt_at, minutes_ai_at
           FROM meetings WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(MomSummaryState {
            queued_at,
            attempts,
            next_attempt_at,
            summarized_at,
        }),
    ))
}

#[derive(sqlx::FromRow)]
struct MinutesRow {
    owner_id: Uuid,
    title: String,
    minutes: String,
    transcript: String,
    minutes_ai_at: Option<DateTime<Utc>>,
}

/// A acta (MoM) e a transcrição de uma reunião.
#[derive(Serialize, utoipa::ToSchema)]
pub struct MeetingMinutes {
    pub id: Uuid,
    pub title: String,
    /// Acta (MoM). Vazia enquanto ninguém a gravar.
    pub minutes: String,
    /// Transcrição bruta.
    pub transcript: String,
    /// Presente quando a acta já é a versão final do LLM local.
    pub minutes_ai_at: Option<DateTime<Utc>>,
}

/// Lê a acta de uma reunião que ESTA pessoa alcança.
///
/// Não existia: o BFF tinha `PUT` da acta e a leitura só por CÓDIGO DE SALA
/// (`notes_by_room`); por `meeting_id` a única leitura era a da v1
/// (`apikeys::v1_meeting_notes`), com o `SELECT` dentro do handler e âmbito de
/// ORGANIZAÇÃO — a chave `dlx_` age pela org, e vê qualquer reunião dela.
///
/// Reaproveitar essa consulta para um agente seria dar-lhe MAIS do que a
/// pessoa tem. Aqui o portão é o mesmo do resto do BFF: dono ou convidado
/// (`is_owner_or_invitee`), e o que não se alcança dá `404`.
#[utoipa::path(
    get, path = "/api/meetings/{meeting_id}/minutes", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 200, body = MeetingMinutes),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe, ou não é dono nem convidado"),
    )
)]
pub async fn minutes(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<MeetingMinutes>, ApiError> {
    let row: Option<MinutesRow> = sqlx::query_as(
        "SELECT owner_id, title, minutes, transcript, minutes_ai_at
           FROM meetings WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?;
    let Some(r) = row else {
        return Err(ApiError::NotFound);
    };
    if !is_owner_or_invitee(&state, id, r.owner_id, auth.user_id).await? {
        return Err(ApiError::NotFound);
    }
    Ok(Json(MeetingMinutes {
        id,
        title: r.title,
        minutes: r.minutes,
        transcript: r.transcript,
        minutes_ai_at: r.minutes_ai_at,
    }))
}

/// O que fazer a uma acta que chega quando já pode haver outra.
#[derive(Debug, PartialEq, Eq)]
enum Acta {
    /// Traz mais da reunião do que a que havia: fica, e resume-se de novo.
    Nova,
    /// A mesma transcrição com outra acta: fica a acta, o resumo não se repete.
    Corrigida,
    /// Traz menos: fica a que havia.
    ADeAntes,
}

/// Cada participante grava, ao sair, o que o SEU browser ouviu. Fica a mais
/// longa: gravar sempre a última trocava a reunião inteira pelos dez minutos de
/// quem entrou tarde.
fn que_acta_fica(antes: &str, agora: &str) -> Acta {
    if antes == agora {
        Acta::Corrigida
    } else if agora.chars().count() >= antes.chars().count() {
        Acta::Nova
    } else {
        Acta::ADeAntes
    }
}

/// Guarda as MoM (notas AI) numa reunião. Dono ou convidado podem guardar.
#[utoipa::path(
    put, path = "/api/meetings/{meeting_id}/minutes", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    request_body = MinutesReq,
    responses(
        (status = 204, description = "Guardada. O resumo AI é gerado em segundo plano e substitui `minutes`."),
        (status = 401, body = crate::openapi::ErrorBody, description = "sessão inválida"),
        (status = 404, body = crate::openapi::ErrorBody, description = "a reunião não existe, ou não é dono nem convidado"),
    )
)]
pub async fn save_minutes(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<MinutesReq>,
) -> Result<StatusCode, ApiError> {
    store_minutes(&state, auth.user_id, id, req).await
}

async fn store_minutes(
    state: &AppState,
    user_id: Uuid,
    id: Uuid,
    req: MinutesReq,
) -> Result<StatusCode, ApiError> {
    let allowed = {
        let row: Option<(i32,)> = sqlx::query_as(
            "SELECT 1 FROM meetings m
             LEFT JOIN meeting_invitees i ON i.meeting_id = m.id AND i.user_id = $2
             WHERE m.id = $1 AND (m.owner_id = $2 OR i.user_id IS NOT NULL)",
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&state.db)
        .await?;
        row.is_some()
    };
    if !allowed {
        return Err(ApiError::NotFound);
    }
    // DLP À ENTRADA (R231). O que o cliente acumula na sala e envia no fim
    // nunca passava pelo filtro que a sinalização já aplica ao que é
    // DIFUNDIDO: um cartão de crédito dito em voz alta ficava gravado, ia no
    // prompt do resumo para o LLM, e saía no webhook `meeting.mom_ready`.
    // Censurar aqui protege de uma vez todos os leitores a jusante.
    let minutes = crate::dlp::censor(req.minutes.trim());
    let transcript = crate::dlp::censor(req.transcript.trim());
    // A ata e o PEDIDO do resumo numa transacção (trabalho nº4): antes, o
    // resumo era um `tokio::spawn` sem estado — se o Ollama estivesse em baixo
    // ou o pod reiniciasse, não havia coluna, nem varredor, nem rota, e o Odoo
    // ficava a ver para sempre uma reunião sem ata final. Agora o pedido é uma
    // linha na fila, e ou fica com a ata ou com nenhuma.
    let mut tx = state.db.begin().await?;
    let minutes: String = minutes.chars().take(200_000).collect();
    let transcript: String = transcript.chars().take(200_000).collect();
    let antes: String =
        sqlx::query_scalar("SELECT transcript FROM meetings WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    match que_acta_fica(&antes, &transcript) {
        // Quem sai a meio grava o que ouviu até ali; quem fica até ao fim ouviu
        // mais. O resumo feito com a parte de um deixa de valer: apaga-se a
        // marca, e larga-se a trava, para que uma geração a decorrer com o texto
        // antigo seja descartada (`grava_ata_e_avisa` escreve só com a sua).
        Acta::Nova => {
            sqlx::query(
                "UPDATE meetings SET minutes = $1, transcript = $2, minutes_ai_at = NULL,
                        mom_running_at = NULL
                  WHERE id = $3",
            )
            .bind(&minutes)
            .bind(&transcript)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        // A mesma transcrição: alguém corrigiu a acta à mão.
        Acta::Corrigida => {
            sqlx::query("UPDATE meetings SET minutes = $1 WHERE id = $2")
                .bind(&minutes)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        Acta::ADeAntes => {
            tracing::debug!(meeting_id = %id, "acta: já há uma com mais da reunião");
            tx.commit().await?;
            return Ok(StatusCode::NO_CONTENT);
        }
    }
    crate::ai::enqueue_mom_summary(&mut tx, id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Guarda MoM associando pela sala: encontra a reunião cuja `room_code` bate
/// certo (reuniões iniciadas a partir do calendário). Usado quando se grava
/// a partir de dentro da chamada.
#[utoipa::path(
    put, path = "/api/rooms/{room_code}/minutes", tag = "meetings",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala")),
    request_body = MinutesReq,
    responses(
        (status = 204, description = "Guardada. O resumo AI é gerado em segundo plano."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "sem reunião nesta sala de que seja dono ou convidado (os dois casos não se distinguem)"),
    )
)]
pub async fn save_minutes_by_room(
    State(state): State<Arc<AppState>>,
    caller: crate::entry::RoomCaller,
    Path(code): Path<String>,
    Json(req): Json<MinutesReq>,
) -> Result<StatusCode, ApiError> {
    caller.ensure_code(&state, &code).await?;
    // A AUTORIZAÇÃO VEM PRIMEIRO (R96). Antes, a consulta corria para toda a
    // gente e a resposta dizia se a sala tinha reunião agendada — a quem
    // apenas soubesse o código, e de outra organização. O código da sala é uma
    // capability para VER metadados e PEDIR entrada; não é um passe para saber
    // o que está agendado lá dentro.
    //
    // Encontrado pelo teste de isolamento: `POST` de outro inquilino devolvia
    // `200 {"ok":false,"reason":"no meeting for room"}`. Nada era escrito — o
    // delegado `save_minutes` autoriza —, mas o 200 e a razão já eram resposta
    // a mais.
    let meeting: Option<(Uuid,)> = sqlx::query_as(
        // A ordem não é enfeite: numa SÉRIE as ocorrências partilham o código
        // da sala (migração 0114), e sem ela a acta caía numa ocorrência à
        // sorte — provavelmente a de daqui a três meses. A acta é da que está
        // a decorrer, isto é, a última que arrancou.
        "SELECT m.id FROM meetings m
         LEFT JOIN meeting_invitees i ON i.meeting_id = m.id AND i.user_id = $2
         WHERE m.room_code = $1 AND (m.owner_id = $2 OR i.user_id IS NOT NULL)
         ORDER BY m.started_at DESC NULLS LAST, m.starts_at DESC LIMIT 1",
    )
    .bind(&code)
    .bind(caller.user_id)
    .fetch_optional(&state.db)
    .await?;
    let Some((mid,)) = meeting else {
        // Uma resposta só para os dois casos: «não há reunião» e «não é tua».
        // Distingui-los é o que fazia a fuga — e um `404` é o que as outras
        // rotas de recurso já devolvem (ver R95).
        return Err(ApiError::NotFound);
    };
    store_minutes(&state, caller.user_id, mid, req).await
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoomNotes {
    pub title: String,
    pub minutes: String,
    pub transcript: String,
}

/// Ata e transcrição da reunião associada a uma sala — para o leitor da
/// biblioteca de gravações. Só participantes da sala têm acesso.
#[utoipa::path(
    get, path = "/api/rooms/{room_code}/minutes", tag = "meetings",
    security(("session" = [])),
    params(("room_code" = String, Path, description = "Código da sala")),
    responses(
        (status = 200, body = RoomNotes, description = "Ata da reunião mais recente da sala; campos vazios se a sala não tiver reunião"),
        (status = 401, body = crate::openapi::ErrorBody, description = "sessão inválida"),
        (status = 404, body = crate::openapi::ErrorBody, description = "a sala não existe, ou não participou nela"),
    )
)]
pub async fn notes_by_room(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(code): Path<String>,
) -> Result<Json<RoomNotes>, ApiError> {
    let participated: Option<(i32,)> = sqlx::query_as(
        "SELECT 1 FROM room_participants rp JOIN rooms r ON r.id = rp.room_id
         WHERE r.code = $1 AND rp.user_id = $2",
    )
    .bind(&code)
    .bind(auth.user_id)
    .fetch_optional(&state.db)
    .await?;
    if participated.is_none() {
        return Err(ApiError::NotFound);
    }
    let row: Option<(String, String, String)> = sqlx::query_as(
        // Mesma razão da `save_minutes_by_room`: numa série, a que interessa é
        // a que arrancou por último, não a mais distante no calendário.
        "SELECT title, minutes, transcript FROM meetings WHERE room_code = $1
         ORDER BY started_at DESC NULLS LAST, starts_at DESC LIMIT 1",
    )
    .bind(&code)
    .fetch_optional(&state.db)
    .await?;
    let (title, minutes, transcript) = row.unwrap_or_default();
    Ok(Json(RoomNotes {
        title,
        minutes,
        transcript,
    }))
}

/// Resposta de `POST /api/meetings/{id}/start`.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct StartResp {
    /// Código da sala a que o cliente se liga.
    pub code: String,
    /// `video` | `voice`.
    pub kind: String,
    /// `meeting` | `training` | `broadcast` | `hybrid` (migração 0059).
    pub format: String,
    pub waiting_room: bool,
    pub auto_record: bool,
    /// `2160p` | `1080p` | `720p` | `audio`.
    pub record_quality: String,
}

/// Cria a sala de uma reunião com as opções agendadas (R184): sala de espera,
/// formato (a videoaula abre salas de grupo), gravação automática e a
/// qualidade que o gravador do servidor tem de cumprir. Uma só definição para
/// os dois caminhos que a podem criar — a criação da reunião (desde a migração
/// 0114) e o `start` de uma reunião agendada ANTES dessa migração, que nasceu
/// sem sala.
async fn criar_sala_da_reuniao(
    state: &AppState,
    owner_id: Uuid,
    title: &str,
    opts: &SessionOptions,
) -> Result<crate::rooms::Room, ApiError> {
    let room = crate::rooms::insert_room(
        &state.db,
        owner_id,
        title,
        "sfu",
        opts.waiting_room,
        false,
        crate::rooms::room_format_for_meeting(&opts.format),
    )
    .await?;
    crate::rooms::set_recording_options(
        &state.db,
        room.id,
        opts.auto_record,
        Some(&opts.record_quality),
    )
    .await?;
    Ok(room)
}

async fn sala_existe(state: &AppState, code: &str) -> Result<bool, ApiError> {
    Ok(
        sqlx::query_as::<_, (Uuid,)>("SELECT id FROM rooms WHERE code = $1")
            .bind(code)
            .fetch_optional(&state.db)
            .await?
            .is_some(),
    )
}

/// Arranca a reunião: marca o início, toca aos convidados e devolve o código
/// da sala — que existe desde que a reunião foi agendada (migração 0114).
/// Reuniões de voz têm sala na mesma: o cliente entra sem vídeo.
#[utoipa::path(
    post, path = "/api/meetings/{meeting_id}/start", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 200, body = StartResp),
        (status = 400, body = crate::openapi::ErrorBody, description = "reunião agendada antes da migração 0114, sem sala, e quem pede não é o anfitrião"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe, ou não és dono nem convidado"),
        (status = 422, body = crate::openapi::ErrorBody, description = "`meeting.not_started_yet`: um convidado pediu a sala antes da hora marcada e o anfitrião ainda não arrancou. O cliente mostra o ecrã de espera."),
    )
)]
pub async fn start(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<StartResp>, ApiError> {
    let meeting: Meeting = sqlx::query_as(&format!(
        "SELECT {MEETING_COLUMNS} FROM meetings WHERE id = $1"
    ))
    .bind(id)
    .fetch_one(&state.db)
    .await?;

    // Só dono ou convidado pode arrancar/entrar; para os outros não existe.
    // (Quem recebeu o LINK e não está na lista entra pela porta da sala —
    // `rooms::join_room` ou `guests::guest_join` —, não por aqui.)
    if !is_owner_or_invitee(&state, id, meeting.owner_id, auth.user_id).await? {
        return Err(ApiError::NotFound);
    }

    // As opções agendadas passam à sala. Lidas já aqui porque também vão na
    // resposta — a sala criada ao agendar e a criada agora devolvem as mesmas.
    let opts: SessionOptions = sqlx::query_as(
        "SELECT format, waiting_room, auto_record, record_quality FROM meetings WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&state.db)
    .await?;

    // A sala nasce com a reunião desde a migração 0114. Só as agendadas ANTES
    // dela chegam aqui sem sala — e essas só o dono as pode abrir.
    let code = match meeting.room_code.clone() {
        Some(code) if sala_existe(&state, &code).await? => code,
        _ => {
            if meeting.owner_id != auth.user_id {
                return Err(ApiError::BadRequest(
                    "a reunião ainda não foi iniciada pelo anfitrião".into(),
                ));
            }
            let room = criar_sala_da_reuniao(&state, auth.user_id, &meeting.title, &opts).await?;
            sqlx::query("UPDATE meetings SET room_code = $1 WHERE id = $2")
                .bind(&room.code)
                .bind(id)
                .execute(&state.db)
                .await?;
            room.code
        }
    };

    // Quem não é o anfitrião não abre a reunião antes da hora: a sala existe,
    // mas entrar nela às 9h uma reunião das 15h é entrar numa sala vazia. O
    // cliente lê este código e mostra o ecrã de espera com a contagem.
    if meeting.owner_id != auth.user_id
        && meeting.started_at.is_none()
        && Utc::now() < meeting.starts_at
    {
        return Err(delonix_meet_core::DomainError::precondition(
            "meeting.not_started_yet",
            "a reunião ainda não começou",
        )
        .into());
    }

    // Arrancar acontece UMA vez, e é o anfitrião que arranca. O `WHERE
    // started_at IS NULL` é o que garante o «uma vez» quando dois
    // separadores do mesmo anfitrião carregam ao mesmo tempo: só um escreve,
    // e só esse toca aos convidados e dispara o `meeting.started`.
    if meeting.owner_id == auth.user_id && meeting.started_at.is_none() {
        let dono = dono_do_evento(&state, auth.user_id).await;
        let mut tx = state.db.begin().await?;
        let marcou = sqlx::query(
            "UPDATE meetings SET started_at = now() WHERE id = $1 AND started_at IS NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if marcou {
            let mut started_meeting = meeting.clone();
            started_meeting.room_code = Some(code.clone());
            started_meeting.started_at = Some(Utc::now());
            let fila = match dono {
                Some(d) => {
                    let ctx = monta_meeting_webhook(d, &started_meeting, "meeting.started");
                    enqueue_meeting_webhook(&mut tx, ctx, "meeting.started").await?
                }
                None => Vec::new(),
            };
            tx.commit().await?;
            crate::webhooks::envia(&state, "meeting.started", fila).await;

            // Estilo Teams: a reunião começou → "desperta" os convidados. Quem
            // está online recebe a chamada a tocar (aceitar entra na sala);
            // quem não está fica com chamada perdida. Quem recusou o convite
            // não é incomodado.
            let targets = invitees_to_ring(&state, id, auth.user_id, &code).await;
            if !targets.is_empty() {
                let caller_name: (String,) =
                    sqlx::query_as("SELECT username FROM users WHERE id = $1")
                        .bind(auth.user_id)
                        .fetch_one(&state.db)
                        .await?;
                let (ringing, offline) = register_and_ring(
                    &state,
                    &code,
                    auth.user_id,
                    &caller_name.0,
                    targets,
                    &meeting.kind,
                    &meeting.title,
                )
                .await;
                tracing::info!(meeting = %id, ringing = ringing.len(), offline = offline.len(), "meeting start ring");
            }
        } else {
            tx.rollback().await?;
        }
    }

    Ok(Json(StartResp {
        code,
        kind: meeting.kind,
        format: opts.format,
        waiting_room: opts.waiting_room,
        auto_record: opts.auto_record,
        record_quality: opts.record_quality,
    }))
}

/// Uma reunião (dono ou convidado). Recurso completo: existe `DELETE`, existe `GET`.
#[utoipa::path(
    get, path = "/api/meetings/{meeting_id}", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 200, body = Meeting),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe, ou não és dono nem convidado"),
    )
)]
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Meeting>, ApiError> {
    let meeting: Option<Meeting> = sqlx::query_as(&format!(
        "SELECT {MEETING_COLUMNS} FROM meetings WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(&state.db)
    .await?;
    let meeting = meeting.ok_or(ApiError::NotFound)?;
    if !is_owner_or_invitee(&state, id, meeting.owner_id, auth.user_id).await? {
        return Err(ApiError::NotFound);
    }
    Ok(Json(meeting))
}

/// `PATCH /api/meetings/{meeting_id}` — só as opções de sessão (R184). Campos
/// fora destes são recusados, não ignorados: um título mandado aqui não muda
/// nada e o cliente tem de o saber.
#[derive(Debug, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchMeetingOptionsReq {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub waiting_room: Option<bool>,
    #[serde(default)]
    pub auto_record: Option<bool>,
    #[serde(default)]
    pub record_quality: Option<String>,
}

/// Altera as opções de sessão de uma reunião. Só o anfitrião. Se a sala já
/// existe, as opções passam-lhe logo: a sala de espera vale para as entradas
/// seguintes, e a gravação automática para a próxima vez que o anfitrião
/// entrar numa sala ainda sem gravação.
#[utoipa::path(
    patch, path = "/api/meetings/{meeting_id}", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    request_body = PatchMeetingOptionsReq,
    responses(
        (status = 200, body = SessionOptions, description = "As opções como ficaram."),
        (status = 400, body = crate::openapi::ErrorBody, description = "`format` ou `record_quality` fora dos valores aceites"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "`meeting.not_host`: é convidado, não anfitrião"),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe, ou não é dono nem convidado"),
        (status = 422, body = crate::openapi::ErrorBody, description = "campo desconhecido no corpo; ou `meeting.auto_record_e2ee`"),
    )
)]
pub async fn patch(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<PatchMeetingOptionsReq>,
) -> Result<Json<SessionOptions>, ApiError> {
    let owner: Option<Uuid> = sqlx::query_scalar("SELECT owner_id FROM meetings WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.db)
        .await?;
    match owner {
        Some(o) if o == auth.user_id => {}
        Some(o) if is_owner_or_invitee(&state, id, o, auth.user_id).await? => {
            return Err(
                delonix_meet_core::DomainError::forbidden("meeting.not_host")
                    .with_message("só o anfitrião altera as opções da reunião")
                    .into(),
            );
        }
        _ => return Err(ApiError::NotFound),
    }
    let patch = SessionOptionsPatch {
        format: req.format,
        waiting_room: req.waiting_room,
        auto_record: req.auto_record,
        record_quality: req.record_quality,
    };
    patch_session_options(&state, id, &patch).await.map(Json)
}

/// O que se precisa de saber da reunião ANTES de a remarcar. Tem nome próprio
/// porque a tupla de cinco era «very complex type» para o clippy — e porque os
/// cinco campos são as cinco perguntas que a rota faz.
#[derive(sqlx::FromRow)]
struct EstadoParaRemarcar {
    owner_id: Uuid,
    /// A hora que SAI da agenda: vai na notificação, ao lado da nova.
    starts_at: DateTime<Utc>,
    /// Não-nulo = já começou, e aí a hora de início é história.
    started_at: Option<DateTime<Utc>>,
    /// Não-nulo = é o pai de uma série.
    recurrence_freq: Option<String>,
    /// Não-nulo = é uma instância de uma série.
    recurrence_parent_id: Option<Uuid>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RescheduleMeetingReq {
    /// A hora nova. Tem de estar no futuro.
    pub starts_at: DateTime<Utc>,
    /// Nova duração em minutos (5–1440). Omissa = mantém a que está.
    #[serde(default)]
    pub duration_min: Option<i32>,
}

// PORQUE É UMA ROTA PRÓPRIA, e não um campo do PATCH: o
// `PATCH /api/meetings/{id}` responde `SessionOptions` e existe para as opções
// de sessão. A hora não é uma opção — mudá-la avisa gente, repõe o lembrete e
// sobe a revisão do calendário. Isso atrás de um contrato de opções era
// esconder um efeito grande.
//
// O LEMBRETE POR SMS é reposto a zero (`sms_reminder_done_at = NULL`): se já
// tinha saído para a hora antiga, tem de sair outra vez para a nova — senão
// remarcar para mais tarde comia-o.
//
// A REVISÃO DO CALENDÁRIO sobe (`sequence + 1`, RFC 5545 §3.8.7.4). Sem isso o
// `.ics` exportado depois de remarcar era silenciosamente ignorado pelo Outlook
// e pelo Google Calendar: a hora mudava aqui e não mudava na agenda de ninguém.
//
// E uma recorrente é recusada porque remarcar uma série precisa de semântica
// própria («esta ocorrência» ou «todas»), e escolher por adivinhação era pior
// do que recusar com razão.
/// Método personalizado: **remarcar** uma reunião. Só o anfitrião.
///
/// Recusa uma reunião recorrente, uma que já começou, e uma hora no passado.
/// Repõe o lembrete por SMS e sobe o `SEQUENCE` do `.ics`, para o calendário de
/// quem já tem o evento aceitar a versão nova.
#[utoipa::path(
    post, path = "/api/meetings/{meeting_id}/reschedule", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    request_body = RescheduleMeetingReq,
    responses(
        (status = 200, body = Meeting, description = "A reunião com a hora nova e o `sequence` já subido."),
        (status = 400, body = crate::openapi::ErrorBody, description = "`meeting.starts_in_past` ou duração fora de 5–1440"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "`meeting.not_host` — é convidado, não anfitrião"),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe, ou quem pede não é dono nem convidado"),
        (status = 409, body = crate::openapi::ErrorBody, description = "`meeting.already_started` ou `meeting.recurring_unsupported`"),
    )
)]
pub async fn reschedule(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<RescheduleMeetingReq>,
) -> Result<Json<Meeting>, ApiError> {
    let atual: Option<EstadoParaRemarcar> = sqlx::query_as(
        "SELECT owner_id, starts_at, started_at, recurrence_freq, recurrence_parent_id
           FROM meetings WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?;
    let Some(m0) = atual else {
        return Err(ApiError::NotFound);
    };
    let (owner_id, was_at) = (m0.owner_id, m0.starts_at);
    if owner_id != auth.user_id {
        // Um convidado fica a saber que a reunião existe (já o sabia); quem não
        // é nem dono nem convidado não fica.
        return Err(
            if is_owner_or_invitee(&state, id, owner_id, auth.user_id).await? {
                delonix_meet_core::DomainError::forbidden("meeting.not_host")
                    .with_message("só o anfitrião remarca a reunião")
                    .into()
            } else {
                ApiError::NotFound
            },
        );
    }
    if m0.recurrence_freq.is_some() || m0.recurrence_parent_id.is_some() {
        return Err(delonix_meet_core::DomainError::conflict(
            "meeting.recurring_unsupported",
            "remarcar uma reunião recorrente ainda não existe: cancele a série e marque outra",
        )
        .into());
    }
    if m0.started_at.is_some() {
        return Err(delonix_meet_core::DomainError::conflict(
            "meeting.already_started",
            "a reunião já começou: a hora de início deixou de ser uma marcação",
        )
        .into());
    }
    if req.starts_at <= Utc::now() {
        return Err(ApiError::BadRequest(
            "meeting.starts_in_past: a hora nova tem de estar no futuro".into(),
        ));
    }
    if let Some(d) = req.duration_min {
        if !(5..=1440).contains(&d) {
            return Err(ApiError::BadRequest("duration must be 5-1440 min".into()));
        }
    }

    sqlx::query(
        "UPDATE meetings
            SET starts_at = $2,
                duration_min = COALESCE($3, duration_min),
                sequence = sequence + 1,
                -- O lembrete que já saiu para a hora antiga tem de sair outra
                -- vez para a nova.
                sms_reminder_done_at = NULL
          WHERE id = $1",
    )
    .bind(id)
    .bind(req.starts_at)
    .bind(req.duration_min)
    .execute(&state.db)
    .await?;

    crate::audit::log(
        &state.db,
        None,
        auth.user_id,
        "meeting.rescheduled",
        &serde_json::json!({"meeting_id": id, "was_at": was_at, "starts_at": req.starts_at})
            .to_string(),
    )
    .await;

    // A audiência lê-se DEPOIS do UPDATE: traz a hora nova, e a antiga vai à
    // parte — quem recebe precisa de saber o que sai da agenda, não só o que
    // entra.
    let audience = crate::notifications::meeting_audience(&state, id, auth.user_id).await;
    crate::notifications::meeting_rescheduled(&state, audience, was_at).await;
    // Os externos recebem convite NOVO: a chave de dedupe leva a hora, por isso
    // uma hora diferente sai, e a mesma hora não sai duas vezes. É este segundo
    // `REQUEST` — mesmo UID, `SEQUENCE` maior — que SUBSTITUI o evento na agenda
    // de quem está de fora, em vez de lhe deixar dois.
    let externos: Vec<String> =
        sqlx::query_scalar("SELECT email FROM meeting_external_invitees WHERE meeting_id = $1")
            .bind(id)
            .fetch_all(&state.db)
            .await
            .unwrap_or_default();

    let m: Meeting = sqlx::query_as(&format!(
        "SELECT {MEETING_COLUMNS} FROM meetings WHERE id = $1"
    ))
    .bind(id)
    .fetch_one(&state.db)
    .await?;
    // Com a reunião já na hora NOVA: é essa que tem de ir no `.ics`.
    for email in &externos {
        crate::meeting_invite_mail::send_best_effort(&state, &m, email).await;
    }
    Ok(Json(m))
}

/// O link da sala, **absoluto ou nada**.
///
/// Um `.ics` e um email são lidos noutro programa, dias depois: um caminho
/// relativo lá dentro não aponta para lado nenhum (medido a 2026-10-13 contra um
/// servidor real — saía `URL:/#/r/zqc-ghvp-eie`). O `room_link` cai para
/// relativo quando a organização não declara domínio, e isso serve numa resposta
/// de API, que o cliente resolve contra o host a que chamou; aqui não serve.
///
/// A ordem é a do produto: o domínio da organização primeiro (é o endereço por
/// que os convidados dela conhecem o serviço), o `PUBLIC_URL` a seguir, e nada
/// em último. **Nunca o cabeçalho `Host` do pedido** — pela mesma razão que os
/// links de reposição de password não o usam.
pub(crate) async fn room_link_absolute(state: &AppState, meeting: &Meeting) -> Option<String> {
    let code = meeting.room_code.as_ref()?;
    let org_id = crate::org::orgs_of_user(state, meeting.owner_id)
        .await
        .first()
        .copied();
    if let Some(org_id) = org_id {
        let l = crate::apikeys::room_link(state, org_id, code).await;
        if l.starts_with("http") {
            return Some(l);
        }
    }
    state
        .config
        .public_url
        .as_deref()
        .map(|base| format!("{base}/#/r/{code}"))
}

/// O texto iCalendar de uma reunião — para descarregar (`PUBLISH`) ou para
/// anexar a um convite por correio (`REQUEST`) e a um corte (`CANCEL`).
///
/// **Não autoriza nada.** Quem chama já decidiu que esta pessoa pode saber da
/// reunião: o handler da descarga pela posse ou pelo convite, o correio pela
/// audiência que a notificação já resolveu.
///
/// O `attendee` é o endereço de QUEM recebe esta mensagem, um por mensagem: num
/// convite ele faz o cliente de calendário mostrar «aceitar», e manter um só
/// evita que um destinatário fique a saber a lista dos outros.
/// O que o `.ics` precisa da base de dados: a revisão, o link da sala e o
/// organizador. Lê-se À PARTE do `Meeting` porque o cancelamento tem de o ler
/// ANTES do `DELETE` — depois já não existe nada para ler.
pub(crate) struct IcsContext {
    pub sequence: i32,
    pub link: Option<String>,
    pub organizer: Option<String>,
}

/// Lê o contexto do `.ics` da base. Ver `IcsContext`.
pub(crate) async fn ics_context(
    state: &AppState,
    meeting: &Meeting,
    method: IcsMethod,
) -> IcsContext {
    // O `sequence` lê-se à parte e NÃO entra no `MEETING_COLUMNS`: aquela lista
    // é o contrato de várias respostas da API, e a revisão do calendário só
    // interessa ao `.ics`.
    let sequence: i32 = sqlx::query_scalar("SELECT sequence FROM meetings WHERE id = $1")
        .bind(meeting.id)
        .fetch_one(&state.db)
        .await
        .unwrap_or(0);
    let link = room_link_absolute(state, meeting).await;
    // O organizador é o anfitrião, e só entra onde serve: num `PUBLISH` ninguém
    // responde, e a descarga tem de continuar a sair igual ao que saía.
    let organizer: Option<String> = match method {
        IcsMethod::Publish => None,
        _ => sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
            .bind(meeting.owner_id)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten(),
    };
    IcsContext {
        sequence,
        link,
        organizer,
    }
}

/// O `.ics`, sem tocar na base. É esta metade que o cancelamento usa depois de
/// a reunião já não existir.
pub(crate) fn ics_with_context(
    meeting: &Meeting,
    ctx: &IcsContext,
    method: IcsMethod,
    attendee: Option<&str>,
) -> String {
    // O link vai nas duas formas (`URL:` e na descrição) porque os clientes de
    // calendário não concordam: o Google e o Outlook lêem `URL:`, muitos
    // telemóveis só mostram a descrição.
    let mut desc = meeting.description.clone();
    if let Some(link) = &ctx.link {
        if !desc.is_empty() {
            desc.push('\n');
        }
        desc.push_str(&format!("Delonix Meet — entrar: {link}"));
    }
    calendar::ics(
        &calendar::Event {
            uid: &format!("{}@delonix-meet", meeting.id),
            dtstamp: Utc::now(),
            sequence: ctx.sequence,
            starts_at: meeting.starts_at,
            duration_min: meeting.duration_min,
            title: &meeting.title,
            description: &desc,
            url: ctx.link.as_deref(),
            organizer: ctx.organizer.as_deref(),
            attendee,
        },
        method,
    )
}

pub(crate) async fn ics_for(
    state: &AppState,
    meeting: &Meeting,
    method: IcsMethod,
    attendee: Option<&str>,
) -> String {
    let ctx = ics_context(state, meeting, method).await;
    ics_with_context(meeting, &ctx, method, attendee)
}

/// O mesmo, para quem só tem o id (o correio). `None` quando a reunião já não
/// existe — apagar uma reunião não pode fazer uma notificação falhar.
pub(crate) async fn ics_by_id(
    state: &AppState,
    meeting_id: Uuid,
    method: IcsMethod,
    attendee: Option<&str>,
) -> Option<String> {
    let meeting: Meeting = sqlx::query_as(&format!(
        "SELECT {MEETING_COLUMNS} FROM meetings WHERE id = $1"
    ))
    .bind(meeting_id)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten()?;
    Some(ics_for(state, &meeting, method, attendee).await)
}

/// Exportação iCalendar (roadmap "Google e Outlook Calendar"): um .ics por
/// reunião — importa/abre no Google Calendar, Outlook, Apple Calendar, etc.
#[utoipa::path(
    get, path = "/api/meetings/{meeting_id}/calendar.ics", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 200, body = String, content_type = "text/calendar", description = "Um VEVENT iCalendar, como anexo `reuniao.ics`"),
        (status = 401, body = crate::openapi::ErrorBody, description = "não é dono nem convidado"),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn ics(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<axum::response::Response, ApiError> {
    let meeting: Meeting = sqlx::query_as(&format!(
        "SELECT {MEETING_COLUMNS} FROM meetings WHERE id = $1"
    ))
    .bind(id)
    .fetch_one(&state.db)
    .await?;
    if !is_owner_or_invitee(&state, id, meeting.owner_id, auth.user_id).await? {
        // Quem não é dono nem convidado não fica a saber que a reunião existe.
        return Err(ApiError::NotFound);
    }
    // A descarga é um `PUBLISH` sem destinatário: não pede resposta a ninguém.
    // O texto sai do mesmo construtor que o convite por correio usa
    // (`scheduling::calendar`), e um teste prende-o byte a byte.
    let body = ics_for(&state, &meeting, IcsMethod::Publish, None).await;
    Ok(axum::response::Response::builder()
        .header("Content-Type", "text/calendar; charset=utf-8")
        .header(
            "Content-Disposition",
            "attachment; filename=\"reuniao.ics\"",
        )
        .body(axum::body::Body::from(body))
        .unwrap())
}

// ---------- pré-verificação de conflitos (antes de agendar) ----------

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ConflictCheckReq {
    pub starts_at: DateTime<Utc>,
    #[serde(default = "default_duration")]
    #[schema(default = 30)]
    pub duration_min: i32,
    #[serde(default)]
    pub invitee_ids: Vec<Uuid>,
    #[serde(default)]
    pub room_ref: Option<Uuid>,
}

#[utoipa::path(
    post, path = "/api/meetings/check-conflicts", tag = "meetings",
    security(("session" = [])),
    request_body = ConflictCheckReq,
    responses(
        (status = 200, body = Conflicts),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn check_conflicts(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<ConflictCheckReq>,
) -> Result<Json<Conflicts>, ApiError> {
    let mut users: Vec<Uuid> = req
        .invitee_ids
        .iter()
        .copied()
        .filter(|u| *u != auth.user_id)
        .collect();
    users.push(auth.user_id);
    let c = detect_conflicts(
        &state,
        req.starts_at,
        req.duration_min,
        &users,
        req.room_ref,
        None,
    )
    .await?;
    Ok(Json(c))
}

// ---------- respostas dos convidados ----------

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct InviteeResponse {
    pub user_id: Uuid,
    pub username: String,
    /// `pending` | `accepted` | `declined` | `tentative`.
    pub status: String,
    pub decline_reason: String,
    pub responded_at: Option<DateTime<Utc>>,
}

/// Quantos endereços externos uma reunião aceita. Não é um número redondo por
/// gosto: cada um é um email a sair e um `.ics` a construir, e uma lista sem
/// tecto era um caminho para mandar correio em nome desta instalação.
pub(crate) const MAX_EXTERNAL_INVITEES: usize = 50;

/// Normaliza e valida a lista de endereços externos, **sem repetidos**.
///
/// A regra do que é um email válido NÃO se escreve aqui: vem de
/// `identity::validation`, que é quem a tem para os convites de organização e
/// para o registo. Copiá-la era a cópia que a catraca persegue.
pub(crate) fn normalize_external_emails(brutos: &[String]) -> Result<Vec<String>, ApiError> {
    use delonix_meet_domain::identity::validation::{normalize_email, validate_email};
    if brutos.len() > MAX_EXTERNAL_INVITEES {
        return Err(delonix_meet_core::DomainError::invalid(
            "meeting.too_many_external_invitees",
            format!("no máximo {MAX_EXTERNAL_INVITEES} endereços externos por reunião"),
        )
        .into());
    }
    let mut out: Vec<String> = Vec::with_capacity(brutos.len());
    for bruto in brutos {
        let email = normalize_email(bruto);
        validate_email(&email).map_err(|m| {
            ApiError::from(delonix_meet_core::DomainError::invalid(
                "meeting.invalid_external_email",
                m,
            ))
        })?;
        if !out.contains(&email) {
            out.push(email);
        }
    }
    Ok(out)
}

/// Um convidado externo de uma reunião: um endereço, sem conta aqui.
#[derive(serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ExternalInvitee {
    pub email: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ExternalInviteeReq {
    /// O endereço a convidar. Normalizado e validado como em qualquer outro
    /// sítio da casa (`identity::validation`).
    pub email: String,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct ExternalInviteeResp {
    pub email: String,
    /// `email` se o convite entrou na fila do correio, `manual` se não há por
    /// onde sair (sem relay ou sem `PUBLIC_URL`) — e aí o anfitrião entrega o
    /// link à mão, como no convite de organização.
    pub delivery_channel: String,
}

/// Só o anfitrião mexe nos convidados externos; um convidado com conta recebe
/// 403 e quem não tem nada a ver com a reunião recebe 404 — a mesma escada do
/// `invitees`, para não revelar que a reunião existe.
async fn require_host(state: &AppState, id: Uuid, user_id: Uuid) -> Result<Meeting, ApiError> {
    let meeting: Option<Meeting> = sqlx::query_as(&format!(
        "SELECT {MEETING_COLUMNS} FROM meetings WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(&state.db)
    .await?;
    let Some(meeting) = meeting else {
        return Err(ApiError::NotFound);
    };
    if meeting.owner_id == user_id {
        return Ok(meeting);
    }
    if is_owner_or_invitee(state, id, meeting.owner_id, user_id).await? {
        return Err(
            delonix_meet_core::DomainError::forbidden("meeting.not_host")
                .with_message("só o anfitrião convida de fora")
                .into(),
        );
    }
    Err(ApiError::NotFound)
}

/// Os convidados externos de uma reunião (só o anfitrião vê).
#[utoipa::path(
    get, path = "/api/meetings/{meeting_id}/external-invitees", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 200, body = Vec<ExternalInvitee>),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "`meeting.not_host`"),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe, ou nada tem a ver com ela"),
    )
)]
pub async fn external_invitees(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<ExternalInvitee>>, ApiError> {
    require_host(&state, id, auth.user_id).await?;
    let rows: Vec<ExternalInvitee> = sqlx::query_as(
        "SELECT email, created_at FROM meeting_external_invitees
          WHERE meeting_id = $1 ORDER BY email",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

/// Convida um endereço externo para uma reunião que já existe, e manda-lhe o
/// convite com o `.ics`.
#[utoipa::path(
    post, path = "/api/meetings/{meeting_id}/external-invitees", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    request_body = ExternalInviteeReq,
    responses(
        (status = 200, body = ExternalInviteeResp),
        (status = 400, body = crate::openapi::ErrorBody, description = "`meeting.invalid_external_email` ou `meeting.too_many_external_invitees`"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "`meeting.not_host`"),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn add_external_invitee(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<ExternalInviteeReq>,
) -> Result<Json<ExternalInviteeResp>, ApiError> {
    let meeting = require_host(&state, id, auth.user_id).await?;
    let email = normalize_external_emails(std::slice::from_ref(&req.email))?
        .pop()
        .ok_or_else(|| ApiError::BadRequest("email em falta".into()))?;
    // O tecto conta a lista INTEIRA, não só o que chega agora: senão
    // acrescentava-se um a um até não haver tecto nenhum.
    let quantos: i64 =
        sqlx::query_scalar("SELECT count(*) FROM meeting_external_invitees WHERE meeting_id = $1")
            .bind(id)
            .fetch_one(&state.db)
            .await?;
    if quantos as usize >= MAX_EXTERNAL_INVITEES {
        return Err(delonix_meet_core::DomainError::invalid(
            "meeting.too_many_external_invitees",
            format!("no máximo {MAX_EXTERNAL_INVITEES} endereços externos por reunião"),
        )
        .into());
    }
    sqlx::query(
        "INSERT INTO meeting_external_invitees (meeting_id, email, invited_by)
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(&email)
    .bind(auth.user_id)
    .execute(&state.db)
    .await?;
    let channel = crate::meeting_invite_mail::send_best_effort(&state, &meeting, &email).await;
    Ok(Json(ExternalInviteeResp {
        email,
        delivery_channel: channel.to_string(),
    }))
}

/// Tira um endereço externo da reunião. **Não desconvida quem já recebeu o
/// email** — o que isto impede é ele voltar a receber (uma hora nova, por
/// exemplo). Dito aqui porque é a pergunta seguinte de quem clica.
#[utoipa::path(
    delete, path = "/api/meetings/{meeting_id}/external-invitees/{email}", tag = "meetings",
    security(("session" = [])),
    params(
        ("meeting_id" = Uuid, Path, description = "Id da reunião"),
        ("email" = String, Path, description = "O endereço a tirar"),
    ),
    responses(
        (status = 204, description = "tirado (ou já não estava)"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "`meeting.not_host`"),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn remove_external_invitee(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, email)): Path<(Uuid, String)>,
) -> Result<axum::http::StatusCode, ApiError> {
    require_host(&state, id, auth.user_id).await?;
    let email = delonix_meet_domain::identity::validation::normalize_email(&email);
    sqlx::query("DELETE FROM meeting_external_invitees WHERE meeting_id = $1 AND email = $2")
        .bind(id)
        .bind(&email)
        .execute(&state.db)
        .await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Lista as respostas dos convidados (só o anfitrião vê tudo).
#[utoipa::path(
    get, path = "/api/meetings/{meeting_id}/invitees", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    responses(
        (status = 200, body = Vec<InviteeResponse>),
        (status = 401, body = crate::openapi::ErrorBody, description = "sessão inválida"),
        (status = 403, body = crate::openapi::ErrorBody, description = "`meeting.not_host`: é convidado, não anfitrião"),
        (status = 404, body = crate::openapi::ErrorBody, description = "não existe, ou não é dono nem convidado"),
    )
)]
pub async fn invitees(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<InviteeResponse>>, ApiError> {
    let owner: Option<(Uuid,)> = sqlx::query_as("SELECT owner_id FROM meetings WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.db)
        .await?;
    match owner {
        Some((o,)) if o == auth.user_id => {}
        Some((o,)) if is_owner_or_invitee(&state, id, o, auth.user_id).await? => {
            return Err(
                delonix_meet_core::DomainError::forbidden("meeting.not_host")
                    .with_message("só o anfitrião vê as respostas dos convidados")
                    .into(),
            );
        }
        _ => return Err(ApiError::NotFound),
    }
    let rows: Vec<InviteeResponse> = sqlx::query_as(
        "SELECT i.user_id, u.username, i.status, i.decline_reason, i.responded_at
         FROM meeting_invitees i JOIN users u ON u.id = i.user_id
         WHERE i.meeting_id = $1 ORDER BY u.username",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct RespondReq {
    /// `accepted` | `declined` | `tentative`.
    pub status: String,
    /// Obrigatório quando `status` é `declined`.
    #[serde(default)]
    pub reason: String,
}

/// O convidado aceita ou recusa (recusar exige motivo). Ao recusar, o
/// anfitrião é notificado em tempo real (se online) com o motivo.
#[utoipa::path(
    put, path = "/api/meetings/{meeting_id}/invitees/me", tag = "meetings",
    security(("session" = [])),
    params(("meeting_id" = Uuid, Path, description = "Id da reunião")),
    request_body = RespondReq,
    responses(
        (status = 200, body = InviteeResponse, description = "A resposta de quem pede, como ficou gravada."),
        (status = 400, body = crate::openapi::ErrorBody, description = "`status` inválido, ou recusa sem motivo"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "não é convidado desta reunião"),
    )
)]
pub async fn respond(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<RespondReq>,
) -> Result<Json<InviteeResponse>, ApiError> {
    if !matches!(req.status.as_str(), "accepted" | "declined" | "tentative") {
        return Err(ApiError::BadRequest("status inválido".into()));
    }
    let reason = req.reason.trim();
    if req.status == "declined" && reason.is_empty() {
        return Err(ApiError::BadRequest(
            "é obrigatório indicar o motivo da recusa".into(),
        ));
    }

    let res = sqlx::query(
        "UPDATE meeting_invitees SET status = $1, decline_reason = $2, responded_at = now()
         WHERE meeting_id = $3 AND user_id = $4",
    )
    .bind(&req.status)
    .bind(reason)
    .bind(id)
    .bind(auth.user_id)
    .execute(&state.db)
    .await?;
    if res.rows_affected() == 0 {
        return Err(ApiError::NotFound); // não é convidado desta reunião
    }

    // Sair da quarentena desta reunião — respondeu.
    sqlx::query("DELETE FROM meet_quarantine WHERE meeting_id = $1 AND user_id = $2")
        .bind(id)
        .bind(auth.user_id)
        .execute(&state.db)
        .await?;

    // Notificar o anfitrião da recusa (tempo real, se online).
    if req.status == "declined" {
        if let Some((owner, title)) = sqlx::query_as::<_, (Uuid, String)>(
            "SELECT owner_id, title FROM meetings WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        {
            let me = crate::users::fetch_public(&state.db, auth.user_id).await?;
            state.presence.notify(
                owner,
                crate::presence::CallServerMsg::MeetingDeclined {
                    meeting_id: id,
                    meeting_title: title,
                    by_id: auth.user_id,
                    by_name: me.username,
                    reason: reason.to_string(),
                },
            );
        }
    }

    let me: InviteeResponse = sqlx::query_as(
        "SELECT i.user_id, u.username, i.status, i.decline_reason, i.responded_at
         FROM meeting_invitees i JOIN users u ON u.id = i.user_id
         WHERE i.meeting_id = $1 AND i.user_id = $2",
    )
    .bind(id)
    .bind(auth.user_id)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(me))
}

// ---------- analytics de quarentena ----------

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct QuarantineRow {
    pub user_id: Uuid,
    pub username: String,
    pub count: i64,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AnalyticsQuery {
    /// `week` | `month` (omissão) | `quarter` | `year`. Valor desconhecido conta como `month`.
    #[serde(default = "default_period")]
    #[param(default = "month")]
    pub period: String,
}
fn default_period() -> String {
    "month".into()
}

/// Ranking de quem mais fica em quarentena na organização, no período pedido.
/// Só administradores da org.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/analytics/quarantine", tag = "meetings",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), AnalyticsQuery),
    responses(
        (status = 200, body = Vec<QuarantineRow>, description = "Até 100 linhas"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody, description = "membro sem papel de admin"),
        (status = 404, body = crate::openapi::ErrorBody, description = "não é membro da organização"),
    )
)]
pub async fn quarantine_analytics(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    axum::extract::Query(q): axum::extract::Query<AnalyticsQuery>,
) -> Result<Json<Vec<QuarantineRow>>, ApiError> {
    crate::org::require_admin_pub(&state, org_id, auth.user_id).await?;
    let days: i32 = match q.period.as_str() {
        "week" => 7,
        "month" => 30,
        "quarter" => 90,
        "year" => 365,
        _ => 30,
    };
    // Depois da autorização: quem não é admin da org não põe a base a escrever.
    quarantine_sweep_org(&state.db, org_id, days).await?;
    let in_org = crate::org::quarantine_subject_in_org_sql("$2", "u.id");
    let rows: Vec<QuarantineRow> = sqlx::query_as(&format!(
        "SELECT u.id AS user_id, u.username, COUNT(*) AS count
         FROM meet_quarantine mq
         JOIN users u ON u.id = mq.user_id
         JOIN meetings m ON m.id = mq.meeting_id
         WHERE m.starts_at >= now() - make_interval(days => $1::int)
           AND {in_org}
         GROUP BY u.id, u.username
         ORDER BY count DESC, u.username
         LIMIT 100"
    ))
    .bind(days)
    .bind(org_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

// ─── Recorrência ─────────────────────────────────────────────────────────────

/// Gera instâncias filhas para uma reunião recorrente.
/// Produz ocorrências de agora até 6 meses no futuro.
pub async fn generate_instances(db: &sqlx::PgPool, parent: &Meeting, invitee_ids: &[Uuid]) {
    let freq = match parent.recurrence_freq.as_deref() {
        Some(f) => f,
        None => return,
    };
    let horizon = Utc::now() + ChronoDuration::days(183);
    let byday: Vec<&str> = parent
        .recurrence_byday
        .as_deref()
        .unwrap_or("MON,TUE,WED,THU,FRI")
        .split(',')
        .collect();
    let interval = parent.recurrence_interval.max(1) as i64;

    let mut occurs: Vec<DateTime<Utc>> = Vec::new();
    let mut cursor = parent.starts_at;

    // Avança cursor para a próxima ocorrência após o pai.
    loop {
        cursor = next_occurrence(cursor, freq, interval, &byday);
        if parent
            .recurrence_until
            .is_some_and(|u| cursor.date_naive() > u)
        {
            break;
        }
        if cursor > horizon {
            break;
        }
        if let Some(max) = parent.recurrence_count {
            if occurs.len() as i16 >= max - 1 {
                // -1 porque o pai conta como a 1ª ocorrência
                occurs.push(cursor);
                break;
            }
        }
        occurs.push(cursor);
    }

    for ts in occurs {
        let child_id: Option<(Uuid,)> = sqlx::query_as(
            "INSERT INTO meetings (owner_id, title, description, kind, starts_at, duration_min, room_ref,
                                   recurrence_freq, recurrence_interval, recurrence_until, recurrence_count,
                                   recurrence_byday, recurrence_parent_id, org_id, room_code)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
             ON CONFLICT DO NOTHING
             RETURNING id",
        )
        .bind(parent.owner_id)
        .bind(&parent.title)
        .bind(&parent.description)
        .bind(&parent.kind)
        .bind(ts)
        .bind(parent.duration_min)
        .bind(parent.room_ref)
        .bind(&parent.recurrence_freq)
        .bind(parent.recurrence_interval)
        .bind(parent.recurrence_until)
        .bind(parent.recurrence_count)
        .bind(&parent.recurrence_byday)
        .bind(parent.id)
        // A ocorrência herda a organização da reunião-mãe (migração 0104) —
        // a mesma organização, nunca uma inferida de novo.
        .bind(parent.org_id)
        // E herda a SALA: uma série semanal tem UM link, como no Zoom e no
        // Teams. Criar uma sala por ocorrência daria 26 códigos diferentes
        // para a mesma reunião de equipa — e 26 salas que ninguém abriria.
        // Quem desempata a ocorrência que acabou é o `started_at`
        // (`on_room_emptied`).
        .bind(&parent.room_code)
        .fetch_optional(db)
        .await
        .ok()
        .flatten();

        if let Some((child_id,)) = child_id {
            for uid in invitee_ids {
                let _ = sqlx::query(
                    "INSERT INTO meeting_invitees (meeting_id, user_id) VALUES ($1, $2)
                     ON CONFLICT DO NOTHING",
                )
                .bind(child_id)
                .bind(uid)
                .execute(db)
                .await;
            }
        }
    }
    // As ocorrências herdam as opções de sessão da reunião-mãe.
    let _ = sqlx::query(
        "UPDATE meetings c SET format = p.format, waiting_room = p.waiting_room,
                auto_record = p.auto_record, record_quality = p.record_quality
         FROM meetings p
         WHERE p.id = $1 AND c.recurrence_parent_id = p.id",
    )
    .bind(parent.id)
    .execute(db)
    .await;
}

fn next_occurrence(
    from: DateTime<Utc>,
    freq: &str,
    interval: i64,
    byday: &[&str],
) -> DateTime<Utc> {
    match freq {
        "daily" => from + ChronoDuration::days(interval),
        "monthly" => {
            let y = from.year();
            let m = from.month() as i64 + interval;
            let (ny, nm) = ((y as i64 + (m - 1) / 12) as i32, ((m - 1) % 12 + 1) as u32);
            let day = from.day().min(days_in_month(ny, nm));
            from.with_year(ny)
                .and_then(|d| d.with_month(nm))
                .and_then(|d| d.with_day(day))
                .unwrap_or(from)
        }
        "yearly" => from
            .with_year(from.year() + interval as i32)
            .unwrap_or(from),
        "weekly" => {
            // Avança dia a dia até encontrar o próximo dia permitido
            let day_names = ["MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN"];
            let mut next = from + ChronoDuration::days(1);
            // Limite de 7*interval dias para não entrar em loop infinito
            let max = 7 * interval + 1;
            let mut tried = 0i64;
            while tried < max {
                let wd = next.weekday().number_from_monday() as usize - 1;
                if byday.contains(&day_names[wd]) {
                    return next;
                }
                next += ChronoDuration::days(1);
                tried += 1;
                // Quando completamos N semanas, só voltamos se passámos N semanas completas
            }
            next
        }
        _ => from + ChronoDuration::days(1),
    }
}

/// Cron diário: para cada reunião recorrente (pai) ainda ativa, garante que
/// existem instâncias filhas para os próximos 6 meses.
pub async fn extend_recurrence_horizon(db: &sqlx::PgPool) {
    // Pais com recorrência ativa (sem data de fim ou com data futura)
    let parents: Vec<Meeting> = sqlx::query_as(&format!(
        "SELECT {MEETING_COLUMNS}
         FROM meetings
         WHERE recurrence_freq IS NOT NULL
           AND recurrence_parent_id IS NULL
           AND (recurrence_until IS NULL OR recurrence_until > now()::date)"
    ))
    .fetch_all(db)
    .await
    .unwrap_or_default();

    for parent in parents {
        // Conta instâncias filhas já existentes
        let existing: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM meetings WHERE recurrence_parent_id = $1")
                .bind(parent.id)
                .fetch_one(db)
                .await
                .unwrap_or((0,));

        // Invitees do pai
        let invitees: Vec<Uuid> =
            sqlx::query_scalar("SELECT user_id FROM meeting_invitees WHERE meeting_id = $1")
                .bind(parent.id)
                .fetch_all(db)
                .await
                .unwrap_or_default();

        // Se count limitado e já gerámos tudo, skip
        if let Some(max) = parent.recurrence_count {
            if existing.0 >= (max - 1) as i64 {
                continue;
            }
        }

        generate_instances(db, &parent, &invitees).await;
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let next_month = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    next_month
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(30)
}

// ─── Auto-ring de reuniões agendadas ─────────────────────────────────────────

/// Cron: corre a cada minuto. Encontra reuniões que começam no próximo minuto
/// e envia chamada via Presence aos convidados que ainda não estão na sala.
pub async fn ring_upcoming_meetings(state: &Arc<AppState>) {
    let rows: Vec<(Uuid, String, String, String, Option<String>, Uuid)> = sqlx::query_as(
        "SELECT m.id, m.title, m.kind, u.username AS owner_name, m.room_code, m.owner_id
         FROM meetings m
         JOIN users u ON u.id = m.owner_id
         WHERE m.starts_at >= now()
           AND m.starts_at < now() + interval '1 minute'
           AND m.room_code IS NOT NULL",
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();

    for (meeting_id, title, kind, owner_name, room_code, owner_id) in rows {
        let room_code = match room_code {
            Some(c) => c,
            None => continue,
        };

        let targets = invitees_to_ring(state, meeting_id, owner_id, &room_code).await;
        if targets.is_empty() {
            continue;
        }
        crate::notifications::meeting_starting(state, meeting_id, &title, &room_code, &targets)
            .await;
        let (ringing, offline) = register_and_ring(
            state,
            &room_code,
            owner_id,
            &owner_name,
            targets,
            &kind,
            &title,
        )
        .await;
        tracing::info!(
            meeting = %meeting_id,
            ringing = ringing.len(),
            offline = offline.len(),
            "auto-ring de reunião agendada"
        );
    }
}

/// Uma reunião na forma da agenda, vista por `$1` — as mesmas colunas da
/// listagem (`list`), para a forma da pesquisa (`search`) não divergir.
const MEETING_ITEM_SELECT: &str = r#"
SELECT m.id, m.owner_id, u.username AS owner_name, m.title, m.description,
       m.kind, m.starts_at, m.duration_min, m.room_code, m.started_at,
       (m.owner_id = $1) AS is_owner, m.minutes,
       m.room_ref, mr.name AS room_name,
       CASE WHEN m.owner_id = $1 THEN 'owner' ELSE COALESCE(i.status, 'pending') END AS my_status,
       m.recurrence_freq, m.recurrence_interval, m.recurrence_parent_id,
       m.format, m.waiting_room, m.auto_record, m.record_quality,
       (SELECT COUNT(*) FROM meeting_invitees ic WHERE ic.meeting_id = m.id) AS invitee_count,
       NULLIF(split_part(x.external_ref, ':', 1), '') AS external_source
  FROM meetings m
  JOIN users u ON u.id = m.owner_id
  LEFT JOIN meeting_invitees i ON i.meeting_id = m.id AND i.user_id = $1
  LEFT JOIN meeting_rooms mr ON mr.id = m.room_ref
  LEFT JOIN meeting_external_refs x ON x.meeting_id = m.id
"#;

/// As reuniões de uma página de pesquisa, pelos ids e na ordem pedida. Volta
/// a exigir dono ou convidado (defesa em profundidade).
pub(crate) async fn items_by_ids(
    state: &AppState,
    user_id: Uuid,
    ids: &[Uuid],
) -> Result<Vec<MeetingItem>, ApiError> {
    let rows: Vec<MeetingItem> = sqlx::query_as(&format!(
        "{MEETING_ITEM_SELECT} WHERE m.id = ANY($2) AND (m.owner_id = $1 OR i.user_id IS NOT NULL)"
    ))
    .bind(user_id)
    .bind(ids)
    .fetch_all(&state.db)
    .await?;
    let mut by_id: std::collections::HashMap<Uuid, MeetingItem> =
        rows.into_iter().map(|m| (m.id, m)).collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}
