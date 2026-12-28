//! Contrato da agenda de uma pessoa.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;
use uuid::Uuid;

/// Reunião enriquecida para a UI do calendário.
#[derive(Debug, Serialize, utoipa::ToSchema)]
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

/// `#[public]` quer dizer «sem permissão de organização»: cada pessoa, já
/// autenticada, só vê as reuniões que criou e aquelas para que foi convidada.
#[facade(version = "v1")]
pub trait Agenda {
    /// Por data.
    #[public]
    async fn mine(&self, user_id: Uuid) -> Result<Vec<MeetingItem>, DomainError>;

    /// As de `ids`, na mesma ordem. As que não são da pessoa ficam de fora.
    #[public]
    async fn pick(&self, user_id: Uuid, ids: &[Uuid]) -> Result<Vec<MeetingItem>, DomainError>;
}
