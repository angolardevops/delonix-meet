//! Sobreposições de agenda e de sala física.

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// O que se quer marcar.
#[derive(Debug, Clone)]
pub struct Slot {
    pub starts_at: DateTime<Utc>,
    pub duration_min: i32,
    pub user_ids: Vec<Uuid>,
    pub room_ref: Option<Uuid>,
}

impl Slot {
    /// Quem convida entra sempre, uma vez só.
    #[must_use]
    pub fn new(
        host: Uuid,
        invitees: &[Uuid],
        starts_at: DateTime<Utc>,
        duration_min: i32,
        room_ref: Option<Uuid>,
    ) -> Self {
        let mut user_ids: Vec<Uuid> = invitees.iter().copied().filter(|u| *u != host).collect();
        user_ids.push(host);
        Self {
            starts_at,
            duration_min,
            user_ids,
            room_ref,
        }
    }

    #[must_use]
    pub fn ends_at(&self) -> DateTime<Utc> {
        self.starts_at + Duration::minutes(i64::from(self.duration_min))
    }
}

#[derive(Debug, Clone)]
pub struct Overlap {
    pub meeting_id: Uuid,
    pub meeting_title: String,
    pub starts_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Busy {
    pub user_id: Uuid,
    pub username: String,
    pub overlap: Overlap,
}

/// Duas reuniões sobrepõem-se quando cada uma começa antes de a outra acabar.
#[async_trait]
pub trait AvailabilityReader: Send + Sync {
    async fn busy(&self, slot: &Slot) -> Result<Vec<Busy>, DomainError>;
    /// Vazio sem sala física.
    async fn room_overlaps(&self, slot: &Slot) -> Result<Vec<Overlap>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_counts_once() {
        let (host, ana) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let now = Utc::now();
        let slot = Slot::new(host, &[host, ana], now, 45, None);
        assert_eq!(slot.user_ids, [ana, host]);
        assert_eq!(slot.ends_at() - now, Duration::minutes(45));
    }
}
