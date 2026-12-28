//! Contrato das estatísticas de uma organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;

use crate::Caller;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct WeekBucket {
    pub week_start: DateTime<Utc>,
    pub count: i64,
    pub minutes: i64,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct OrgStats {
    pub meetings_30d: i64,
    pub meeting_minutes_30d: i64,
    pub active_users_30d: i64,
    pub members_total: i64,
    pub recordings_total: i64,
    pub recordings_bytes: i64,
    pub video_30d: i64,
    pub voice_30d: i64,
    pub avg_duration_min: i64,
    pub top_organizers: Vec<Organizer>,
    pub meetings_per_week: Vec<WeekBucket>,
    /// Qualidade das chamadas (amostras QoS dos clientes, últimos 30 dias).
    pub quality_samples_30d: i64,
    pub avg_rtt_ms: Option<i64>,
    pub avg_loss_pct: f64,
    /// % de amostras boas (perda < 2%) e fracas (perda > 5%).
    pub pct_good: i64,
    pub pct_poor: i64,
    /// Delonix Call Quality Score médio (0–100) das amostras que o trazem.
    /// `None` enquanto não houver clientes com a versão que o reporta — e
    /// `None` diz isso mesmo, ao contrário de um `0` que pareceria «péssimo».
    pub avg_score: Option<i64>,
    /// % de amostras com pontuação abaixo de 60 («fraca» ou pior).
    pub pct_low_score: Option<i64>,
    /// % de amostras em que a media passou por TURN relay. Sobe = custo de
    /// banda no relay e latência acrescida; é a métrica de factura.
    pub pct_turn_relay: Option<i64>,
    /// % de amostras em que o encoder estava travado por CPU. É a única forma
    /// portável de ver que o problema era a MÁQUINA do cliente, não a rede —
    /// sem isto, um portátil velho conta como «rede má» e enviesa o
    /// diagnóstico da plataforma inteira.
    pub pct_cpu_limited: Option<i64>,
    /// Período homólogo anterior (30–60 dias atrás) para os deltas dos KPIs.
    pub meetings_prev_30d: i64,
    pub meeting_minutes_prev_30d: i64,
    pub active_users_prev_30d: i64,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Organizer {
    pub username: String,
    pub count: i64,
}

#[facade(version = "v1")]
pub trait Stats {
    /// Volume, organizadores por nome e qualidade: só para quem administra.
    #[requires("org.administer")]
    async fn overview(&self, caller: &Caller) -> Result<OrgStats, DomainError>;
}
