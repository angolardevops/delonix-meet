//! Contrato da consulta das mensagens de SMS de uma organização.

use crate::Caller;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Message {
    pub id: Uuid,
    pub to: String,
    pub body: String,
    pub encoding: String,
    pub segments: i32,
    pub route: String,
    pub operator: Option<String>,
    pub device_id: Option<Uuid>,
    pub status: String,
    pub error: Option<String>,
    pub provider_ref: Option<String>,
    pub created_at: DateTime<Utc>,
    pub sent_at: Option<DateTime<Utc>>,
    /// `direct` (admin, número escrito) | `contact` | `meeting_invite` | `meeting_reminder`.
    pub purpose: String,
    /// O contacto resolvido no servidor; `null` no modo `to`.
    pub recipient_user_id: Option<Uuid>,
    pub meeting_id: Option<Uuid>,
    pub created_by: Option<Uuid>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    pub page_size: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct MessagePage {
    pub items: Vec<Message>,
    /// Sempre `null` por agora: só se servem as mais recentes. O campo existe
    /// para o contrato não mudar quando o cursor chegar.
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct SendReq {
    /// Modo admin: número escrito à mão.
    #[serde(default)]
    pub to: Option<String>,
    /// Modo contacto: o servidor resolve o número do membro. O cliente NUNCA
    /// manda o número neste modo.
    #[serde(default)]
    pub user_id: Option<Uuid>,
    pub body: String,
    #[serde(default = "auto_route")]
    pub route: String,
}
fn auto_route() -> String {
    "auto".into()
}

#[facade(version = "v1")]
pub trait SmsSending {
    /// Para qualquer número, ou para um contacto.
    #[requires("org.administer")]
    async fn send_as_administrator(
        &self,
        caller: &Caller,
        req: SendReq,
        idempotency_key: Option<String>,
    ) -> Result<Message, DomainError>;

    /// Só para um contacto, e só se a política da organização o deixar.
    #[requires("org.member")]
    async fn send_as_member(
        &self,
        caller: &Caller,
        req: SendReq,
        idempotency_key: Option<String>,
    ) -> Result<Message, DomainError>;
}

#[facade(version = "v1")]
pub trait SmsMessages {
    #[requires("org.administer")]
    async fn all(&self, caller: &Caller, page: PageQuery) -> Result<MessagePage, DomainError>;

    #[requires("org.administer")]
    async fn any(&self, caller: &Caller, id: Uuid) -> Result<Message, DomainError>;

    /// Só as que quem pede mandou, com o número mascarado.
    #[requires("org.member")]
    async fn mine(&self, caller: &Caller, page: PageQuery) -> Result<MessagePage, DomainError>;

    #[requires("org.member")]
    async fn one_of_mine(&self, caller: &Caller, id: Uuid) -> Result<Message, DomainError>;
}
