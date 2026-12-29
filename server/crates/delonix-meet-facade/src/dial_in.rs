//! Contrato do acesso por telefone: salas de voz, números, registo de chamadas
//! e facturação.

use crate::Caller;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct VoiceRoom {
    pub id: Uuid,
    pub org_id: Uuid,
    pub room_code: String,
    /// PIN de 6 dígitos para o dial-in.
    pub pin: String,
    pub did_id: Option<Uuid>,
    /// `freeswitch` | `provider`.
    pub media_backend: String,
    /// `active` | `closed`.
    pub status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateVoiceRoomReq {
    /// Código da sala de conferência existente (rooms.code) a ligar ao dial-in.
    pub room_code: String,
    /// DID a usar; se omitido, o control plane escolhe segundo o modelo da org.
    #[serde(default)]
    pub did_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct VoiceRoomResp {
    pub id: Uuid,
    pub room_code: String,
    pub pin: String,
    pub dial_in_number: Option<String>,
    pub media_backend: String,
}

#[derive(Serialize, ToSchema)]
pub struct VoiceParticipant {
    pub id: Uuid,
    pub channel: String,
    pub caller_number: String,
    pub joined_at: DateTime<Utc>,
    pub left_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct VoiceDid {
    pub id: Uuid,
    /// `null` = pool partilhado entre organizações.
    pub org_id: Option<Uuid>,
    /// Número em +E.164.
    pub e164: String,
    pub market: String,
    /// `shared` | `dedicated`.
    pub model: String,
    pub provider: String,
    pub active: bool,
    pub created_at: DateTime<Utc>,
    /// Ramal a que este número está permanentemente atribuído (Fase 2, ver
    /// `ramais.rs::assign_extension_did`) — `None` enquanto o número está
    /// livre para dial-in por PIN ou por atribuir. Não é uma FK gerida por
    /// `voice.rs`; só exposta aqui para a consola saber que números já não
    /// estão disponíveis para uma sala de voz efémera.
    pub extension_id: Option<Uuid>,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateDidReq {
    /// `+` seguido do número; 8–20 caracteres.
    pub e164: String,
    /// Omissão `AO`.
    #[serde(default = "default_market")]
    pub market: String,
    /// `dedicated`; qualquer outro valor conta como `shared` (omissão).
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub provider: String,
    /// Se `shared`, pode ficar sem org (pool). Se ausente, atribui à org do path.
    #[serde(default)]
    pub org_scoped: Option<bool>,
}
fn default_market() -> String {
    "AO".into()
}
fn default_model() -> String {
    "shared".into()
}

#[derive(Serialize, ToSchema)]
pub struct VoiceCdr {
    pub id: Uuid,
    pub direction: String,
    pub caller_number: String,
    pub did_e164: String,
    pub duration_secs: i32,
    pub cost_estimate: f64,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct BillingSummary {
    pub period: String,
    pub calls: i64,
    pub total_minutes: i64,
    pub total_cost: f64,
    pub currency_note: String,
}

#[facade(version = "v1")]
pub trait DialIn {
    /// Liga uma sala de conferência da organização ao telefone.
    #[requires("org.member")]
    async fn open_room(
        &self,
        caller: &Caller,
        req: CreateVoiceRoomReq,
    ) -> Result<VoiceRoomResp, DomainError>;

    #[requires("org.member")]
    async fn room(&self, caller: &Caller, id: Uuid) -> Result<VoiceRoom, DomainError>;

    #[requires("org.member")]
    async fn participants(
        &self,
        caller: &Caller,
        id: Uuid,
    ) -> Result<Vec<VoiceParticipant>, DomainError>;

    /// Corta a chamada de todos: só quem a criou ou um administrador.
    #[requires("org.member")]
    async fn close_room(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError>;

    #[requires("org.administer")]
    async fn add_number(&self, caller: &Caller, req: CreateDidReq)
        -> Result<VoiceDid, DomainError>;

    #[requires("org.administer")]
    async fn numbers(&self, caller: &Caller) -> Result<Vec<VoiceDid>, DomainError>;

    #[requires("org.administer")]
    async fn call_records(&self, caller: &Caller) -> Result<Vec<VoiceCdr>, DomainError>;

    #[requires("org.administer")]
    async fn billing(&self, caller: &Caller, period: String)
        -> Result<BillingSummary, DomainError>;
}
