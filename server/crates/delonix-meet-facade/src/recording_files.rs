//! Contrato das pistas por fonte de uma gravação.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Serialize;
use uuid::Uuid;

/// Uma pista por fonte, como vai para o ecrã.
#[derive(Serialize, utoipa::ToSchema)]
pub struct TrackItem {
    pub id: Uuid,
    pub kind: String,
    pub size_bytes: i64,
    pub starts_at_ms: i64,
    /// O número da câmara no estúdio (1–16), quando se soube resolver.
    pub source_number: Option<i32>,
    pub source_label: Option<String>,
    /// Quem publicou. Fica sempre, mesmo quando o nome não se resolveu — é o
    /// que torna uma pista sem etiqueta recuperável mais tarde.
    pub publisher_id: Uuid,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TracksResp {
    pub items: Vec<TrackItem>,
}

/// `#[public]` quer dizer «sem permissão de organização»: o que decide é a
/// relação de `user_id`, já autenticado, com a gravação.
#[facade(version = "v1")]
pub trait RecordingFiles {
    #[public]
    async fn tracks(&self, user_id: Uuid, recording_id: Uuid) -> Result<TracksResp, DomainError>;
}
