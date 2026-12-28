//! Contrato de «Os meus dados», a exportação pessoal.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DataExport {
    pub id: Uuid,
    /// `queued` | `running` | `ready` | `failed` | `expired`.
    pub status: String,
    /// Motivo para pessoas, quando `failed`.
    pub error: Option<String>,
    pub size_bytes: Option<i64>,
    /// O que entrou: `recordings`, `transcripts`, `activity_events`.
    #[schema(value_type = Object)]
    pub summary: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    /// Quando o ficheiro é apagado (só com `ready`).
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DataExportPage {
    pub items: Vec<DataExport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DownloadLink {
    /// Caminho relativo, carregável sem sessão até `expires_at`.
    pub url: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// 1-100, omissão 50.
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

/// `#[public]` quer dizer «sem permissão de organização»: tudo se limita à conta
/// de `user_id`, já autenticado. O pedido de outra pessoa responde como se não
/// existisse.
#[facade(version = "v1")]
pub trait DataExports {
    /// Uma de cada vez e no máximo 3 por 24 h.
    #[public]
    async fn create(&self, user_id: Uuid) -> Result<DataExport, DomainError>;

    #[public]
    async fn list(&self, user_id: Uuid, q: ListQuery) -> Result<DataExportPage, DomainError>;

    #[public]
    async fn one(&self, user_id: Uuid, id: Uuid) -> Result<DataExport, DomainError>;

    #[public]
    async fn download_link(&self, user_id: Uuid, id: Uuid) -> Result<DownloadLink, DomainError>;

    /// O ZIP, sem sessão: a credencial é a assinatura. Errada, vencida ou de um
    /// ficheiro que já não existe dão todas o mesmo `not_found`.
    #[public]
    async fn content(&self, id: Uuid, exp: &str, sig: &str) -> Result<Vec<u8>, DomainError>;
}
