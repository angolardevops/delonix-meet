//! Contrato dos dados da própria conta.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::Deserialize;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct PublicAccount {
    pub id: Uuid,
    pub email: String,
    pub username: String,
    pub created_at: DateTime<Utc>,
    pub locale: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct UpdateMeReq {
    pub username: Option<String>,
    pub password: Option<String>,
    /// A password ACTUAL. Obrigatória com `password`, a não ser que esta
    /// sessão se tenha reautenticado há menos de 5 minutos
    /// (`POST /api/users/me/reauthentication`).
    pub current_password: Option<String>,
    pub locale: Option<String>,
}

/// A sessão de onde vem o pedido.
#[derive(Clone, Copy, Debug)]
pub struct OwnSession {
    pub user_id: Uuid,
    pub session_id: Option<Uuid>,
    pub reauthenticated_at: Option<DateTime<Utc>>,
}

/// `#[public]` quer dizer «sem permissão de organização»: tudo se limita à conta
/// da sessão, e a pesquisa às organizações dela.
#[facade(version = "v1")]
pub trait OwnAccount {
    #[public]
    async fn get(&self, user_id: Uuid) -> Result<PublicAccount, DomainError>;

    #[public]
    async fn update(
        &self,
        session: OwnSession,
        cmd: UpdateMeReq,
    ) -> Result<PublicAccount, DomainError>;

    #[public]
    async fn search(&self, user_id: Uuid, term: String) -> Result<Vec<PublicAccount>, DomainError>;
}
