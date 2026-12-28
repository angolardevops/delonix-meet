//! Os webhooks de uma organização: para onde avisar, de quê, e o registo das
//! entregas. As regras de uma entrega (estados, ritmo) vivem em
//! `webhook_delivery`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::webhook_delivery::DeliveryStatus;

/// Eventos que um webhook pode subscrever. Um nome fora desta lista é um typo
/// que silenciaria o hook sem erro nenhum — recusa-se na criação.
pub const KNOWN_EVENTS: &[&str] = &[
    "meeting.created",
    "meeting.started",
    // Fim de REUNIÃO (sala vazia, com reunião associada) — não confundir com
    // `stream.ended`, que é de transmissão directa. É best-effort como os
    // outros: dispara-se quando a última pessoa sai, e uma sala ad-hoc sem
    // reunião formal nunca o produz (ver `meetings::on_room_emptied`).
    "meeting.ended",
    "meeting.mom_ready",
    "recording.ready",
    // Directo (`broadcast.rs`): `published` quando o PRIMEIRO destino fica no
    // ar — não quando o pedido chega, que ainda pode falhar em todos —, e
    // `ended` quando uma emissão que chegou a estar no ar termina.
    "stream.published",
    "stream.ended",
];

/// Subscrição por omissão. `meeting.mom_ready` TEM de estar aqui: é o evento
/// que diz a um ERP integrado (Odoo) que a ata AI ficou pronta, e um webhook
/// criado sem `events` explícitos nunca o receberia.
pub const DEFAULT_EVENTS: &str =
    "meeting.created,meeting.started,meeting.mom_ready,recording.ready";

const KINDS: [&str; 4] = ["slack", "teams", "mattermost", "generic"];

/// Sem `Debug` de propósito: traz o segredo guardado e o URL, que no Slack e no
/// Teams é a própria credencial.
#[derive(Clone)]
pub struct Webhook {
    pub id: Uuid,
    pub org_id: Uuid,
    pub kind: String,
    pub url: String,
    /// Como está GUARDADO (cifrado, ou herdado em claro). Vazio = sem assinatura.
    pub stored_secret: String,
    /// Eventos subscritos, separados por vírgula.
    pub events: String,
    pub active: bool,
}

impl Webhook {
    pub fn listens_to(&self, event: &str) -> bool {
        self.events.split(',').any(|e| e.trim() == event)
    }

    /// Não se reenvia para um destino desligado.
    pub fn ensure_active(&self) -> Result<(), DomainError> {
        match self.active {
            true => Ok(()),
            false => Err(DomainError::precondition(
                "webhook.inactive",
                "o webhook está inactivo — não se reenvia para um destino desligado",
            )),
        }
    }
}

pub fn ensure_kind(kind: &str) -> Result<(), DomainError> {
    match KINDS.contains(&kind) {
        true => Ok(()),
        false => Err(DomainError::invalid(
            "invalid_argument",
            "tipo de webhook inválido",
        )),
    }
}

/// Um nome desconhecido nunca dispara — recusa-se em vez de deixar o
/// administrador com um webhook silenciosamente morto.
pub fn ensure_events(events: &str) -> Result<(), DomainError> {
    let mut names = events.split(',').map(str::trim).filter(|e| !e.is_empty());
    match names.find(|e| !KNOWN_EVENTS.contains(e)) {
        None => Ok(()),
        Some(bad) => Err(DomainError::invalid(
            "invalid_argument",
            format!(
                "evento desconhecido «{bad}» — válidos: {}",
                KNOWN_EVENTS.join(", ")
            ),
        )),
    }
}

/// Uma tentativa de entrega, como ficou registada.
#[derive(Debug, Clone)]
pub struct Delivery {
    pub id: Uuid,
    pub org_id: Uuid,
    pub webhook_id: Uuid,
    pub event: String,
    /// Do EVENTO, igual em todas as tentativas.
    pub event_id: Uuid,
    pub attempt: i32,
    pub status: String,
    pub response_status: Option<i32>,
    pub response_ms: Option<i32>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub delivered_at: Option<DateTime<Utc>>,
    pub redelivery_of: Option<Uuid>,
    pub next_retry_at: Option<DateTime<Utc>>,
}

/// Que entregas se pedem: as `limit` mais recentes, a seguir a `after`.
#[derive(Debug, Clone, Default)]
pub struct DeliveryFilter {
    pub status: Option<DeliveryStatus>,
    pub after: Option<(DateTime<Utc>, Uuid)>,
    pub limit: i64,
}

/// Tudo leva a organização: um webhook de outra não existe para quem pergunta.
#[async_trait]
pub trait WebhookRepository: Send + Sync {
    /// Por ordem de criação.
    async fn list(&self, org_id: Uuid) -> Result<Vec<Webhook>, DomainError>;
    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<Webhook>, DomainError>;
    async fn add(&self, webhook: Webhook, author: Uuid) -> Result<Webhook, DomainError>;
    /// `false` se não havia nada para apagar.
    async fn delete(&self, org_id: Uuid, id: Uuid) -> Result<bool, DomainError>;

    /// Mais recentes primeiro.
    async fn deliveries(
        &self,
        org_id: Uuid,
        webhook_id: Uuid,
        filter: &DeliveryFilter,
    ) -> Result<Vec<Delivery>, DomainError>;
    /// Uma entrega e o corpo exacto que foi enviado.
    async fn delivery(
        &self,
        org_id: Uuid,
        webhook_id: Uuid,
        id: Uuid,
    ) -> Result<Option<(Delivery, serde_json::Value)>, DomainError>;
    /// Regista a tentativa seguinte de `original`, `pending`, com o mesmo corpo
    /// e o mesmo evento, e desmarca a repetição automática que ela substitui.
    /// Conta o ritmo e insere sob um só lock: dois reenvios em simultâneo não
    /// passam ambos pelo último lugar.
    async fn requeue(&self, original: &Delivery) -> Result<Delivery, DomainError>;
}

/// A guarda anti-SSRF, sobre um URL escrito por um cliente.
#[async_trait]
pub trait DestinationGuard: Send + Sync {
    async fn check(&self, url: &str) -> Result<(), DomainError>;
}

/// Cifra o segredo ligado a ESTE webhook. Sem chaves configuradas, recusa:
/// nunca se guarda um segredo novo em claro.
pub trait SecretSealer: Send + Sync {
    fn seal(&self, webhook_id: Uuid, secret: &str) -> Result<String, DomainError>;
}

/// Envia uma entrega já registada, sem fazer esperar quem pediu.
pub trait DeliveryDispatcher: Send + Sync {
    fn dispatch(&self, webhook: Webhook, delivery: &Delivery, payload: serde_json::Value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mom_ready_is_subscribed_by_default() {
        // Sem isto, um Odoo que crie o webhook sem `events` nunca soube que a
        // ata AI ficou pronta — o evento existia e não chegava a ninguém.
        assert!(DEFAULT_EVENTS.contains("meeting.mom_ready"));
        assert!(ensure_events(DEFAULT_EVENTS).is_ok());
    }

    #[test]
    fn a_typo_in_an_event_is_refused_by_name() {
        let e = ensure_events("meeting.created, meeting.stated").unwrap_err();
        assert_eq!(e.code, "invalid_argument");
        assert!(e.message.contains("meeting.stated"));
        assert!(ensure_events(" , ").is_ok());
    }

    #[test]
    fn only_known_destinations_are_accepted() {
        assert!(KINDS.iter().all(|k| ensure_kind(k).is_ok()));
        assert!(ensure_kind("discord").is_err());
    }
}
