//! Contrato de marcar uma reunião.

use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::meeting_options::SessionOptions;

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
