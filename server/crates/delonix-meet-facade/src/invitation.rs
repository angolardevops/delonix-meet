//! Contrato da gestão dos convites de uma organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Invitation {
    pub id: Uuid,
    pub org_id: Uuid,
    pub email: String,
    pub role_id: Uuid,
    pub role_name: String,
    pub department_id: Option<Uuid>,
    pub department_name: Option<String>,
    /// Convite de convidado externo (papel `external_guest`).
    pub external: bool,
    /// `link` | `code`.
    pub delivery: String,
    /// Primeiros caracteres do token, para o reconhecer (nunca o token).
    pub token_prefix: String,
    /// `pending` | `accepted` | `revoked` | `expired`.
    pub status: String,
    pub expires_at: DateTime<Utc>,
    pub invited_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub resent_at: Option<DateTime<Utc>>,
    pub accepted_at: Option<DateTime<Utc>>,
}

/// O convite e o token — só na criação e no reenvio.
#[derive(Serialize, utoipa::ToSchema)]
pub struct InvitationWithToken {
    #[serde(flatten)]
    pub invitation: Invitation,
    /// A credencial do convite, mostrada esta única vez. Vem **sempre**, mesmo
    /// quando o email sai: a consola oferece «copiar link» e quem convida pode
    /// querer entregá-la à mão de qualquer forma.
    pub token: String,
    /// `email` quando o convite entrou na fila do correio; `manual` quando não
    /// há relay configurado, falta o `PUBLIC_URL`, ou a fila recusou — nesse
    /// caso o convite vale e entrega-se à mão, como antes de haver correio.
    pub delivery_channel: &'static str,
}

#[derive(Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct InvitationQuery {
    /// `pending` (omissão) | `accepted` | `revoked` | `expired` | `all`.
    pub status: Option<String>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct InvitationPage {
    pub items: Vec<Invitation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `within` é o departamento a que quem pede está preso, decidido pelo bordo a
/// partir do papel; `None` é a organização inteira.
#[facade(version = "v1")]
pub trait Invitations {
    #[requires("admin.manage_accounts")]
    async fn list(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        query: InvitationQuery,
    ) -> Result<InvitationPage, DomainError>;

    #[requires("admin.manage_accounts")]
    async fn get(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        id: Uuid,
    ) -> Result<Invitation, DomainError>;

    #[requires("admin.manage_accounts")]
    async fn revoke(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        id: Uuid,
    ) -> Result<(), DomainError>;

    /// Roda o token (o anterior deixa de servir) e renova a validade.
    #[requires("admin.manage_accounts")]
    async fn resend(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        id: Uuid,
    ) -> Result<InvitationWithToken, DomainError>;
}
