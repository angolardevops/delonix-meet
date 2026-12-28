//! Contrato de mostrar uma gravação a outrem.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = RecordingShareReq)]
pub struct ShareReq {
    /// Utilizador com quem partilhar (só-leitura). Não é verificado que exista
    /// nem que seja da mesma organização.
    pub user_id: Uuid,
}

/// Link público de uma gravação. O hash da password nunca sai.
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[schema(as = RecordingShareLink)]
pub struct ShareLink {
    pub id: Uuid,
    pub recording_id: Uuid,
    pub token: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = RecordingLinkReq)]
pub struct CreateLinkReq {
    /// Password opcional; vazia = sem password.
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}
