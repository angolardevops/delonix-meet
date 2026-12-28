//! Contrato de abrir uma gravação por um link público.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A password de um link, no CORPO.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct PublicShareAccessReq {
    pub password: String,
}

/// Metadados de uma gravação partilhada por link público.
#[derive(Serialize, utoipa::ToSchema)]
pub struct PublicShareResp {
    pub recording_id: Uuid,
    pub filename: String,
    pub size_bytes: i64,
    pub created_at: DateTime<Utc>,
    /// O caminho do conteúdo. Num link com password já leva o passe de
    /// leitura (`?grant=…`), para o `<video>` e o download o usarem tal e qual.
    pub download_url: String,
    pub has_password: bool,
}

/// `#[public]` à letra: ninguém entrou. O token do link é a credencial, e um
/// link que não existe, expirou ou não tem ficheiro responde sempre o mesmo.
#[facade(version = "v1")]
pub trait PublicRecordings {
    /// Só um link sem palavra-passe.
    #[public]
    async fn open(&self, token: &str) -> Result<PublicShareResp, DomainError>;

    /// O `download_url` traz um passe de leitura de uma hora.
    #[public]
    async fn open_with_password(
        &self,
        token: &str,
        password: &str,
    ) -> Result<PublicShareResp, DomainError>;

    /// A gravação e o nome do ficheiro, para quem o pode ler.
    #[public]
    async fn readable(
        &self,
        token: &str,
        grant: Option<String>,
    ) -> Result<(Uuid, String), DomainError>;
}
