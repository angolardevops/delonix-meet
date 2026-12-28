//! A agenda de uma pessoa: as reuniões que criou e aquelas para que foi
//! convidada.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

const MAX_SYSTEM_BYTES: usize = 32;

/// Uma reunião como a vê quem abre a agenda.
#[derive(Debug, Clone)]
pub struct AgendaItem {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub owner_name: String,
    pub title: String,
    pub description: String,
    pub kind: String,
    pub starts_at: DateTime<Utc>,
    pub duration_min: i32,
    pub room_code: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub is_owner: bool,
    pub minutes: String,
    pub room_ref: Option<Uuid>,
    pub room_name: Option<String>,
    pub my_status: String,
    pub recurrence_freq: Option<String>,
    pub recurrence_interval: i16,
    pub recurrence_parent_id: Option<Uuid>,
    pub format: String,
    pub waiting_room: bool,
    pub auto_record: bool,
    pub record_quality: String,
    pub invitee_count: i64,
    pub external_source: Option<String>,
}

/// O sistema que criou a reunião, lido da referência externa: `odoo:…` é
/// `odoo`; uma que não declara sistema é `api`. A referência inteira é da
/// integração e nunca sai daqui.
#[must_use]
pub fn source_system(external_ref: &str) -> String {
    let named = |s: &&str| {
        (1..=MAX_SYSTEM_BYTES).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    };
    external_ref
        .split_once(':')
        .map(|(system, _)| system)
        .filter(named)
        .map_or_else(|| "api".to_string(), str::to_ascii_lowercase)
}

#[async_trait]
pub trait AgendaReader: Send + Sync {
    /// As de `user_id`, por data; com `ids`, só essas.
    async fn of(&self, user_id: Uuid, ids: Option<&[Uuid]>)
        -> Result<Vec<AgendaItem>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_declared_system_is_named() {
        for (reference, system) in [
            ("odoo:acme:calendar.event:7", "odoo"),
            ("Outlook-365:x", "outlook-365"),
            ("AAMkAD-segredo", "api"),
            ("com espaço:7", "api"),
            (":7", "api"),
        ] {
            assert_eq!(source_system(reference), system, "{reference}");
        }
        assert_eq!(source_system(&format!("{}:1", "a".repeat(33))), "api");
    }
}
