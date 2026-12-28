//! Contrato da biblioteca de quadros brancos.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, utoipa::ToSchema)]
pub struct WhiteboardMeta {
    pub id: Uuid,
    pub title: String,
    pub room_code: String,
    pub is_public: bool,
    /// Token do link público; string vazia enquanto `is_public = false`.
    pub share_token: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = WhiteboardSaveReq)]
pub struct SaveReq {
    /// Truncado a 120 caracteres; vazio = «Quadro sem título».
    #[serde(default)]
    pub title: String,
    /// Truncado a 64 caracteres. Não é verificado.
    #[serde(default)]
    pub room_code: String,
    /// PNG em base64 (com ou sem prefixo `data:image/png;base64,`).
    pub png_base64: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = WhiteboardShareReq)]
pub struct ShareReq {
    pub public: bool,
}

/// URL assinado do PNG.
#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = WhiteboardSignedUrl)]
pub struct SignedUrl {
    /// Caminho relativo (`/api/whiteboards/{id}/image?exp=…&sig=…`), carregável sem sessão.
    pub url: String,
    pub expires_at: DateTime<Utc>,
}

/// `#[public]` quer dizer «sem permissão de organização»: o que decide é a
/// pertença de `user_id`, já autenticado, à organização do quadro.
#[facade(version = "v1")]
pub trait Whiteboards {
    /// Fica na organização de quem guarda (a primeira, se tiver várias).
    #[public]
    async fn save(&self, user_id: Uuid, board: SaveReq) -> Result<WhiteboardMeta, DomainError>;

    /// Mais recentes primeiro, até 200.
    #[public]
    async fn all(&self, user_id: Uuid) -> Result<Vec<WhiteboardMeta>, DomainError>;

    #[public]
    async fn one(&self, user_id: Uuid, id: Uuid) -> Result<WhiteboardMeta, DomainError>;

    /// Só o dono ou um administrador da organização.
    #[public]
    async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<(), DomainError>;

    /// Só o dono ou um administrador da organização. Desactivar roda o token.
    #[public]
    async fn set_public(
        &self,
        user_id: Uuid,
        id: Uuid,
        change: ShareReq,
    ) -> Result<WhiteboardMeta, DomainError>;

    /// Um URL de curta duração para a imagem, que se carrega sem sessão.
    #[public]
    async fn signed_url(&self, user_id: Uuid, id: Uuid) -> Result<SignedUrl, DomainError>;
}
