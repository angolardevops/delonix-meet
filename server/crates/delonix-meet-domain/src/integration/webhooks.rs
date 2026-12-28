//! Os webhooks de uma organização: para onde avisar, de quê, e o registo das
//! entregas. As regras de uma entrega (estados, ritmo) vivem em
//! `webhook_delivery`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::webhook_delivery::{
    http_status_error, is_retryable_http, retry_delay_secs, sanitize_error, status_for_http,
    DeliveryStatus,
};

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

    /// O corpo JSON a enviar, conforme o tipo do destino.
    pub fn body_for(&self, event: &Event) -> serde_json::Value {
        match self.kind.as_str() {
            "slack" | "mattermost" => serde_json::json!({
                "text": format!("*{}*\n{}", event.title, event.text)
            }),
            "teams" => serde_json::json!({
                "@type": "MessageCard",
                "@context": "http://schema.org/extensions",
                "summary": event.title,
                "themeColor": "C8201D",
                "title": event.title,
                "text": event.text,
            }),
            // Genérico: JSON estruturado (assinado no envio).
            _ => serde_json::json!({
                "event": event.name,
                "title": event.title,
                "text": event.text,
                "data": event.payload,
            }),
        }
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

/// Um evento a anunciar: nome + payload estruturado (o corpo do `generic`).
pub struct Event {
    pub name: &'static str,
    pub title: String,
    pub text: String,
    pub payload: serde_json::Value,
}

/// Uma tentativa já GRAVADA, à espera de sair.
pub struct Attempt {
    pub webhook: Webhook,
    pub event: String,
    /// O corpo tal como ficou guardado: é ele que se assina e envia, para que o
    /// primeiro envio e qualquer reenvio mandem os mesmos bytes.
    pub payload: serde_json::Value,
    /// Novo em cada tentativa.
    pub delivery_id: Uuid,
    /// O mesmo em todas as tentativas do evento: é por ele que quem recebe
    /// «pelo menos uma vez» deduplica.
    pub event_id: Uuid,
    /// 1 = o primeiro envio.
    pub number: i32,
}

/// Como acabou o envio, para decidir se se repete.
#[derive(Debug)]
pub enum Outcome {
    /// O destino respondeu (qualquer código).
    Http(u16),
    /// Não chegou lá: ligação, DNS, tempo-limite. Pode passar sozinho.
    Transport(String),
    /// Falha NOSSA e estável (destino bloqueado pela guarda SSRF, segredo que
    /// não abre): repetir daria o mesmo resultado e gastaria as tentativas.
    Permanent(String),
}

/// O que fica escrito de uma tentativa que acabou.
#[derive(Debug, PartialEq, Eq)]
pub struct Closing {
    pub status: DeliveryStatus,
    pub response_status: Option<i32>,
    pub response_ms: Option<i32>,
    pub error: Option<String>,
    /// Daqui a quantos segundos se repete. Só uma falha repetível, e só
    /// enquanto houver tentativas.
    pub retry_in_secs: Option<i64>,
}

impl Closing {
    pub fn of(outcome: &Outcome, elapsed_ms: i32, attempt: i32) -> Self {
        let failed = |error: &str, retryable: bool| Self {
            status: DeliveryStatus::Failed,
            response_status: None,
            response_ms: None,
            error: Some(sanitize_error(error)),
            retry_in_secs: retryable.then(|| retry_delay_secs(attempt)).flatten(),
        };
        let closing = match outcome {
            Outcome::Transport(e) => return failed(e, true),
            Outcome::Permanent(e) => return failed(e, false),
            Outcome::Http(code) if status_for_http(*code) == DeliveryStatus::Failed => {
                failed(&http_status_error(*code), is_retryable_http(*code))
            }
            Outcome::Http(_) => Self {
                status: DeliveryStatus::Succeeded,
                response_status: None,
                response_ms: None,
                error: None,
                retry_in_secs: None,
            },
        };
        let Outcome::Http(code) = outcome else {
            return closing;
        };
        Self {
            response_status: Some(i32::from(*code)),
            response_ms: Some(elapsed_ms),
            ..closing
        }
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

/// O registo do que falta enviar e de como correu.
#[async_trait]
pub trait DeliveryLog: Send + Sync {
    /// Fecha a tentativa com o resultado. Só uma vez: se já foi dada por
    /// abandonada, um resultado tardio não a reescreve.
    async fn close(&self, delivery_id: Uuid, closing: &Closing) -> Result<(), DomainError>;
    /// Reclama as repetições que já venceram e grava a tentativa seguinte de
    /// cada uma, tudo ou nada. Dois nós nunca levam a mesma, e uma organização
    /// com muitas não atrasa as outras.
    async fn claim_due(&self) -> Result<Vec<Attempt>, DomainError>;
}

/// O destino, do outro lado da rede. Valida o URL ANTES de ligar, em cada
/// envio (DNS-rebinding), e nunca envia sem assinatura o que a devia levar.
#[async_trait]
pub trait Destination: Send + Sync {
    async fn post(&self, attempt: &Attempt) -> Outcome;
}

/// Envia uma entrega já registada, sem fazer esperar quem pediu.
pub trait DeliveryDispatcher: Send + Sync {
    fn dispatch(&self, attempt: Attempt);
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

    #[test]
    fn only_a_failure_that_may_pass_is_scheduled_again() {
        let retry = |o: &Outcome, n| Closing::of(o, 12, n).retry_in_secs;
        assert_eq!(retry(&Outcome::Http(503), 1), Some(30));
        assert_eq!(retry(&Outcome::Transport("recusada".into()), 4), Some(3600));
        assert_eq!(retry(&Outcome::Http(503), 5), None);
        assert_eq!(retry(&Outcome::Http(404), 1), None);
        assert_eq!(retry(&Outcome::Http(200), 1), None);
        assert_eq!(retry(&Outcome::Permanent("bloqueado".into()), 1), None);
    }

    #[test]
    fn what_is_written_says_what_the_destination_answered() {
        let ok = Closing::of(&Outcome::Http(204), 12, 1);
        assert_eq!(ok.status, DeliveryStatus::Succeeded);
        assert_eq!((ok.response_status, ok.response_ms), (Some(204), Some(12)));
        assert!(ok.error.is_none());
        let bad = Closing::of(&Outcome::Http(500), 12, 1);
        assert_eq!(
            (bad.response_status, bad.response_ms),
            (Some(500), Some(12))
        );
        let lost = Closing::of(&Outcome::Transport("em https://x.ao/token".into()), 12, 1);
        assert_eq!((lost.response_status, lost.response_ms), (None, None));
        assert!(!lost.error.unwrap().contains("token"));
    }

    #[test]
    fn each_kind_of_destination_gets_its_own_body() {
        let event = Event {
            name: "meeting.created",
            title: "T".into(),
            text: "x".into(),
            payload: serde_json::json!({"id": 1}),
        };
        let body = |kind: &str| {
            let hook = Webhook {
                id: Uuid::nil(),
                org_id: Uuid::nil(),
                kind: kind.into(),
                url: String::new(),
                stored_secret: String::new(),
                events: "meeting.created, recording.ready".into(),
                active: true,
            };
            assert!(hook.listens_to("recording.ready") && !hook.listens_to("recording"));
            hook.body_for(&event)
        };
        assert_eq!(body("slack"), serde_json::json!({"text": "*T*\nx"}));
        assert_eq!(body("teams")["@type"], "MessageCard");
        assert_eq!(body("generic")["data"]["id"], 1);
    }
}
