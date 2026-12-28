//! O retrato de uma organização nos últimos 30 dias.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Uma reunião conta se o dono ou um convidado for da organização.
#[derive(Debug, Clone, Default)]
pub struct Period {
    pub meetings: i64,
    pub minutes: i64,
    pub active_users: i64,
}

impl Period {
    #[must_use]
    pub fn average_minutes(&self) -> i64 {
        self.minutes.checked_div(self.meetings).unwrap_or(0)
    }
}

/// Médias e percentagens das amostras que os clientes enviam. `None` = nenhuma
/// amostra traz o campo, que é «ainda não sei» e não zero.
#[derive(Debug, Clone, Default)]
pub struct Quality {
    pub samples: i64,
    pub rtt_ms: Option<f64>,
    pub loss_pct: Option<f64>,
    pub good_pct: Option<f64>,
    pub poor_pct: Option<f64>,
    pub score: Option<f64>,
    pub low_score_pct: Option<f64>,
    pub turn_relay_pct: Option<f64>,
    pub cpu_limited_pct: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct Overview {
    pub current: Period,
    /// Os 30 dias antes desses.
    pub previous: Period,
    pub video: i64,
    pub voice: i64,
    pub members: i64,
    pub recordings: i64,
    pub recordings_bytes: i64,
    /// Nome e número de reuniões.
    pub top_organizers: Vec<(String, i64)>,
    /// Início da semana, reuniões e minutos.
    pub weeks: Vec<(DateTime<Utc>, i64, i64)>,
    pub quality: Quality,
}

#[async_trait]
pub trait StatsRepository: Send + Sync {
    async fn overview(&self, org_id: Uuid) -> Result<Overview, DomainError>;
}
