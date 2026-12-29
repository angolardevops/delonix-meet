//! Contrato do que se passa numa sala: a conversa e as medições da chamada.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, utoipa::ToSchema)]
pub struct ChatMessage {
    pub id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub message: String,
    pub created_at: DateTime<Utc>,
    /// Mensagem a que esta responde (fio), se houver.
    pub parent_id: Option<Uuid>,
    /// Contagem de reacções por emoji (`{}` sem reacções).
    pub reactions: serde_json::Value,
    /// Conversa directa: a conta que a recebe e o nome. `None` = pública.
    pub to_user_id: Option<Uuid>,
    pub to_username: Option<String>,
}

/// Amostra de qualidade reportada pelo CLIENTE.
///
/// Tudo aqui vem de fora e é tratado como tal: cada campo é limitado a um
/// intervalo plausível antes de ser gravado. Um
/// cliente alterado que mandasse `nack: 2_000_000_000` não pode envenenar as
/// médias do painel do administrador nem rebentar um `INT`.
///
/// Todos os campos novos são `Option` com `#[serde(default)]`: um cliente com a
/// app em cache antiga continua a reportar só os três originais, e a amostra
/// dele continua a contar. Exigi-los perderia exactamente as amostras das
/// sessões mais problemáticas.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct QosSample {
    pub rtt_ms: Option<i32>,
    pub loss_pct: f32,
    pub up_kbps: i32,
    #[serde(default)]
    pub down_kbps: Option<i32>,
    #[serde(default)]
    pub jitter_ms: Option<i32>,
    /// Delonix Call Quality Score, 0–100 (ver `web/src/callQuality.ts`).
    #[serde(default)]
    pub score: Option<i32>,
    #[serde(default)]
    pub freeze_ms: Option<i32>,
    #[serde(default)]
    pub concealment_pct: Option<f32>,
    #[serde(default)]
    pub frames_dropped: Option<i32>,
    #[serde(default)]
    pub nack: Option<i32>,
    #[serde(default)]
    pub pli: Option<i32>,
    #[serde(default)]
    pub fir: Option<i32>,
    #[serde(default)]
    pub turn_relay: Option<bool>,
    #[serde(default)]
    pub candidate_pair: Option<String>,
    #[serde(default)]
    pub limited_by: Option<String>,
}

/// Tempos de estabelecimento de UMA sessão, reportados quando a media aparece.
///
/// Todos os campos são `Option` e vêm do cliente: um marco que não aconteceu é
/// `null`, e `null` significa «não sei», que é diferente de zero. Zero seria
/// uma medição («foi instantâneo») e enviesava as médias para baixo.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct TimingsReq {
    #[serde(default)]
    pub join_ms: Option<i32>,
    #[serde(default)]
    pub ws_ms: Option<i32>,
    #[serde(default)]
    pub ice_gathering_ms: Option<i32>,
    #[serde(default)]
    pub first_audio_ms: Option<i32>,
    #[serde(default)]
    pub first_video_ms: Option<i32>,
    #[serde(default)]
    pub ice_restarts: Option<i32>,
    #[serde(default)]
    pub reconnects: Option<i32>,
}

/// `#[public]` quer dizer «sem permissão de organização»: em todas, quem pede
/// tem de poder entrar na sala.
#[facade(version = "v1")]
pub trait RoomActivity {
    /// As últimas 200 mensagens, por ordem cronológica.
    #[public]
    async fn chat(&self, reader: Uuid, room_code: &str) -> Result<Vec<ChatMessage>, DomainError>;

    /// Uma vez por sessão.
    #[public]
    async fn report_timings(
        &self,
        user: Uuid,
        room_code: &str,
        timings: TimingsReq,
    ) -> Result<(), DomainError>;

    /// A cada meio minuto, mais ou menos.
    #[public]
    async fn report_quality(
        &self,
        user: Uuid,
        room_code: &str,
        sample: QosSample,
    ) -> Result<(), DomainError>;
}
