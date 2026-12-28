//! O par de tokens de uma sessão: o access token curto e o refresh token que
//! roda a cada uso. Do refresh token guarda-se só o hash.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{crypto, DomainError};
use uuid::Uuid;

pub use super::api_key::RepositoryError;

const TOKEN_BYTES: usize = 32;

/// O token (para o cookie) e o hash dele (para guardar).
#[must_use]
pub fn new_refresh_token() -> (String, String) {
    let token = crypto::random_hex(TOKEN_BYTES);
    let hash = hash_refresh_token(&token);
    (token, hash)
}

#[must_use]
pub fn hash_refresh_token(token: &str) -> String {
    crypto::sha256_hex(token)
}

/// Um refresh token emitido. `session_id` e `session_started_at` nascem no
/// login e viajam para cada linha seguinte: é o que mantém a sessão
/// reconhecível apesar de o token rodar.
#[derive(Clone, Debug)]
pub struct RefreshRecord {
    pub token_hash: String,
    pub user_id: Uuid,
    pub expires_at: DateTime<Utc>,
    pub session_id: Uuid,
    pub session_started_at: DateTime<Utc>,
    pub user_agent: Option<String>,
    pub ip: Option<String>,
}

/// A quem pertence um refresh token vivo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefreshOwner {
    pub user_id: Uuid,
    pub session_id: Uuid,
    pub session_started_at: DateTime<Utc>,
}

#[async_trait]
pub trait RefreshTokenRepository: Send + Sync {
    async fn insert(&self, token: &RefreshRecord) -> Result<(), RepositoryError>;
    /// Só um token por revogar, dentro da validade e de uma sessão activa.
    async fn owner(&self, token_hash: &str) -> Result<Option<RefreshOwner>, RepositoryError>;
    /// `false`: outro pedido gastou-o primeiro.
    async fn spend(&self, token_hash: &str) -> Result<bool, RepositoryError>;
    /// Revoga-o e diz de que utilizador e sessão era, mesmo já gasto.
    async fn revoke(&self, token_hash: &str) -> Result<Option<(Uuid, Uuid)>, RepositoryError>;
    /// O último acesso da conta.
    async fn touch_account(&self, user_id: Uuid) -> Result<(), RepositoryError>;
}

/// Assina o access token de uma sessão.
pub trait AccessTokenSigner: Send + Sync {
    fn sign(&self, user_id: Uuid, session_id: Uuid) -> Result<String, DomainError>;
}
