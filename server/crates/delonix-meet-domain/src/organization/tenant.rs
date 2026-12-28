//! Uma organização vista pelo operador da plataforma, e os tectos do seu plano.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub use crate::identity::api_key::RepositoryError;

#[derive(Debug, Clone)]
pub struct Tenant {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub domain: String,
    pub created_at: DateTime<Utc>,
    pub member_count: i64,
    pub max_groups: Option<i32>,
    pub max_rooms: Option<i32>,
    pub max_meetings: Option<i32>,
    pub max_storage_bytes: Option<i64>,
    pub max_seats: Option<i64>,
    pub max_concurrent_participants: Option<i32>,
}

/// Tectos do plano. `None` é ilimitado; na voz, `None` mantém o que está.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanQuotas {
    pub max_groups: Option<i32>,
    pub max_rooms: Option<i32>,
    pub max_meetings: Option<i32>,
    pub voice_media_backend: Option<String>,
    pub voice_did_model: Option<String>,
}

impl PlanQuotas {
    /// Um tecto negativo é ilimitado, e um valor de voz desconhecido ignora-se.
    #[must_use]
    pub fn normalized(self) -> Self {
        let limit = |v: Option<i32>| v.filter(|n| *n >= 0);
        let known =
            |v: Option<String>, values: [&str; 2]| v.filter(|v| values.contains(&v.as_str()));
        Self {
            max_groups: limit(self.max_groups),
            max_rooms: limit(self.max_rooms),
            max_meetings: limit(self.max_meetings),
            voice_media_backend: known(self.voice_media_backend, ["freeswitch", "provider"]),
            voice_did_model: known(self.voice_did_model, ["shared", "dedicated"]),
        }
    }
}

/// Participantes concorrentes por nó; `None` é o valor por omissão do nó.
pub fn validate_concurrency(limit: Option<i32>) -> Result<Option<i32>, DomainError> {
    if limit.is_some_and(|n| n <= 0) {
        return Err(DomainError::invalid(
            "invalid_argument",
            "max_concurrent_participants tem de ser maior que zero (ou null)",
        ));
    }
    Ok(limit)
}

/// A última linha mostrada, na ordem do nome.
#[derive(Debug, Clone)]
pub struct TenantPosition {
    pub name: String,
    pub id: Uuid,
}

/// As escritas devolvem `false` se a organização não existir.
#[async_trait]
pub trait TenantRepository: Send + Sync {
    async fn list(
        &self,
        after: Option<&TenantPosition>,
        limit: i64,
    ) -> Result<Vec<Tenant>, RepositoryError>;
    async fn find(&self, org_id: Uuid) -> Result<Option<Tenant>, RepositoryError>;
    async fn set_quotas(&self, org_id: Uuid, quotas: &PlanQuotas) -> Result<bool, RepositoryError>;
    async fn set_seat_limit(
        &self,
        org_id: Uuid,
        limit: Option<i64>,
    ) -> Result<bool, RepositoryError>;
    async fn set_concurrency(
        &self,
        org_id: Uuid,
        limit: Option<i32>,
    ) -> Result<bool, RepositoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_limits_are_unlimited_and_unknown_voice_values_change_nothing() {
        let quotas = PlanQuotas {
            max_groups: Some(-1),
            max_rooms: Some(0),
            max_meetings: None,
            voice_media_backend: Some("provider".into()),
            voice_did_model: Some("outro".into()),
        }
        .normalized();
        assert_eq!((quotas.max_groups, quotas.max_rooms), (None, Some(0)));
        assert_eq!(quotas.voice_media_backend.as_deref(), Some("provider"));
        assert_eq!(quotas.voice_did_model, None);
    }

    #[test]
    fn concurrency_is_positive_or_absent() {
        assert!(validate_concurrency(None).is_ok() && validate_concurrency(Some(1)).is_ok());
        for bad in [0, -5] {
            let refused = validate_concurrency(Some(bad)).unwrap_err();
            assert_eq!(refused.code, "invalid_argument");
        }
    }
}
