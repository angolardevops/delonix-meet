//! Contrato das reuniões geridas por um sistema externo (`/api/v1/meetings`).

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::meeting_options::{SessionOptions, SessionOptionsPatch};

#[derive(Deserialize, utoipa::ToSchema)]
pub struct InviteeReq {
    pub email: String,
    #[serde(default)]
    pub name: Option<String>,
}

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

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PatchMeetingReq {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub starts_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub duration_min: Option<i32>,
    /// Se presente, **substitui** o conjunto de convidados. O estado de
    /// resposta (aceite/recusado) de quem se mantém é preservado.
    #[serde(default)]
    pub invitees: Option<Vec<InviteeReq>>,
    /// Opções de sessão; a ausente fica como está. Passam também à sala.
    #[serde(flatten)]
    pub options: SessionOptionsPatch,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct MeetingResp {
    pub id: Uuid,
    pub external_ref: Option<String>,
    pub title: String,
    pub starts_at: DateTime<Utc>,
    pub duration_min: i32,
    pub kind: String,
    #[serde(flatten)]
    pub options: SessionOptions,
    pub room_code: String,
    /// Link de entrada da sala. Vazio só numa reunião agendada antes da
    /// migração 0114, que nasceu sem sala — nunca um link incompleto.
    pub join_url: String,
    pub host_email: String,
    /// Convidados efectivamente registados (email -> id do utilizador).
    pub invitees: Vec<InviteeResp>,
    /// Emails NÃO registados e porquê. Nunca falha o pedido por causa de um
    /// convidado — o link tem de sair na mesma.
    pub skipped: Vec<SkippedInvitee>,
    /// `true` quando o pedido reencontrou uma reunião já existente pela
    /// `external_ref` em vez de criar uma nova.
    pub existing: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct InviteeResp {
    pub email: String,
    pub user_id: Uuid,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SkippedInvitee {
    pub email: String,
    pub reason: String,
}

/// Resposta de `DELETE /api/v1/meetings/{id}`.
#[derive(Serialize, utoipa::ToSchema)]
pub struct DeleteMeetingResp {
    /// Sempre `true`.
    pub ok: bool,
    /// `false` quando a sala foi mantida (tem gravações, ou está retida por ordem
    /// legal) ou a reunião não tinha sala.
    pub room_deleted: bool,
}

/// `#[public]` quer dizer «sem permissão de organização»: quem chama já provou
/// a chave e o escopo dela. `org_id` é a organização da CHAVE, e uma reunião de
/// outra responde como uma que não existe.
#[facade(version = "v1")]
pub trait IntegrationMeetings {
    #[public]
    async fn one(&self, org_id: Uuid, id: Uuid) -> Result<MeetingResp, DomainError>;

    /// Cria a reunião e a sala, ou reencontra-a pela `external_ref`
    /// (`existing`). Um convidado que não se resolva fica em `skipped`.
    #[public]
    async fn create(
        &self,
        org_id: Uuid,
        request: CreateMeetingReq,
    ) -> Result<MeetingResp, DomainError>;

    /// Reagendar, renomear, substituir os convidados. Valida tudo antes de
    /// escrever.
    #[public]
    async fn change(
        &self,
        org_id: Uuid,
        id: Uuid,
        change: PatchMeetingReq,
    ) -> Result<MeetingResp, DomainError>;

    /// A sala só se apaga se não tiver gravações.
    #[public]
    async fn cancel(&self, org_id: Uuid, id: Uuid) -> Result<DeleteMeetingResp, DomainError>;
}
