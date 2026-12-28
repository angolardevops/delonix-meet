//! Contrato dos webhooks de uma organização e do registo das suas entregas.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

// O segredo nunca sai: nem aqui, nem no registo das entregas.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Webhook {
    pub id: Uuid,
    pub org_id: Uuid,
    /// `slack` | `teams` | `mattermost` | `generic`.
    pub kind: String,
    pub url: String,
    /// Eventos subscritos, separados por vírgula (ver `KNOWN_EVENTS`).
    pub events: String,
    pub active: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct WebhookReq {
    pub kind: String,
    pub url: String,
    /// Segredo HMAC do alvo `generic`. Guarda-se cifrado e nunca é devolvido.
    /// Vazio = sem assinatura. Não vazio sem `DATA_ENCRYPTION_KEYS` → `422`.
    #[serde(default)]
    pub secret: String,
    #[serde(default)]
    pub events: Option<String>,
}

/// Uma entrega (sem o payload — esse vem no `GET` da entrega).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct WebhookDelivery {
    pub id: Uuid,
    pub org_id: Uuid,
    pub webhook_id: Uuid,
    /// Evento entregue (ver `KNOWN_EVENTS`).
    pub event: String,
    /// Identifica o EVENTO, não a tentativa: igual em todas as repetições e
    /// reenvios do mesmo evento, e enviado no cabeçalho `X-Delonix-Event-Id`.
    /// É o que um receptor usa para deduplicar (a entrega é «pelo menos uma vez»).
    pub event_id: Uuid,
    /// 1 no disparo original; um reenvio é a tentativa seguinte à reenviada.
    pub attempt: i32,
    /// `pending` | `succeeded` | `failed`.
    pub status: String,
    /// Código HTTP devolvido pelo destino, se houve resposta.
    pub response_status: Option<i32>,
    /// Tempo até à resposta, em milissegundos, se houve resposta.
    pub response_ms: Option<i32>,
    /// Razão da falha, curta e sem URLs.
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Quando a tentativa terminou (com sucesso ou não). Nulo enquanto `pending`.
    pub delivered_at: Option<DateTime<Utc>>,
    /// A entrega de que esta é um reenvio.
    pub redelivery_of: Option<Uuid>,
    /// Quando o servidor vai repetir esta entrega, se falhou de forma repetível
    /// e ainda tem tentativas. Nulo se não há repetição agendada.
    pub next_retry_at: Option<DateTime<Utc>>,
}

/// Uma entrega com o corpo JSON exacto que foi enviado.
#[derive(Serialize, utoipa::ToSchema)]
pub struct WebhookDeliveryDetail {
    #[serde(flatten)]
    pub delivery: WebhookDelivery,
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct WebhookDeliveryPage {
    pub items: Vec<WebhookDelivery>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DeliveryListQuery {
    /// 1-100, omissão 50.
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
    /// Só entregas neste estado: `pending` | `succeeded` | `failed`.
    pub status: Option<String>,
}

/// Só administradores da organização. Um webhook ou uma entrega de outra
/// respondem como se não existissem.
#[facade(version = "v1")]
pub trait Webhooks {
    #[requires("org.administer")]
    async fn list(&self, caller: &Caller) -> Result<Vec<Webhook>, DomainError>;

    /// O URL passa pela guarda anti-SSRF.
    #[requires("org.administer")]
    async fn create(&self, caller: &Caller, req: WebhookReq) -> Result<Webhook, DomainError>;

    #[requires("org.administer")]
    async fn one(&self, caller: &Caller, id: Uuid) -> Result<Webhook, DomainError>;

    #[requires("org.administer")]
    async fn delete(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError>;

    /// Mais recentes primeiro.
    #[requires("org.administer")]
    async fn deliveries(
        &self,
        caller: &Caller,
        id: Uuid,
        query: DeliveryListQuery,
    ) -> Result<WebhookDeliveryPage, DomainError>;

    #[requires("org.administer")]
    async fn delivery(
        &self,
        caller: &Caller,
        id: Uuid,
        delivery_id: Uuid,
    ) -> Result<WebhookDeliveryDetail, DomainError>;

    /// Volta a enviar o mesmo corpo ao URL ACTUAL. Devolve a entrega nova,
    /// ainda `pending`: não espera pela resposta do destino.
    #[requires("org.administer")]
    async fn redeliver(
        &self,
        caller: &Caller,
        id: Uuid,
        delivery_id: Uuid,
    ) -> Result<WebhookDelivery, DomainError>;
}
