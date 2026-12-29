//! Webhooks de saída por organização (Slack / Teams / Mattermost / genérico).
//!
//! Eventos disparados: ver `KNOWN_EVENTS` (`meeting.created`,
//! `meeting.started`, `meeting.ended`, `meeting.mom_ready`, `recording.ready`,
//! `stream.published`, `stream.ended`).
//! Os alvos Slack/Mattermost recebem `{ "text": "..." }`; Teams recebe um
//! MessageCard; o alvo `generic` recebe o JSON estruturado com a assinatura
//! `X-Delonix-Signature: sha256=<hmac>` (chave = `secret`) para verificação.
//!
//! **O segredo em repouso (S5).** `org_webhooks.secret` guarda-se cifrado
//! (`secrets_at_rest`, aad `org_webhooks.secret:<id>`) e abre-se só no envio.
//! Criar um webhook COM segredo sem `DATA_ENCRYPTION_KEYS` é `422`; SEM segredo
//! continua a funcionar sem chaves (não há nada a proteger, e Slack/Teams/
//! Mattermost nunca o usam). Um segredo que não abre não envia a entrega sem
//! assinatura: a entrega fica `failed`.
//!
//! O envio é best-effort e assíncrono (não bloqueia o pedido do utilizador).
//!
//! **Registo de entregas (G7).** Cada envio a um webhook fica numa linha de
//! `webhook_deliveries` (migração 0043): inserida `pending` com o corpo exacto
//! ANTES do envio e fechada `succeeded`/`failed` com o código HTTP, o tempo e
//! um erro curto e limpo DEPOIS. Nem o segredo nem a assinatura se guardam.
//! As regras puras (estados, limpeza do erro, ritmo de reenvio, retenção) estão
//! em `delonix_meet_domain::integration::webhook_delivery`.
//!
//! **Cabeçalhos do alvo `generic`.** `X-Delonix-Delivery` é o id da TENTATIVA
//! (novo em cada repetição e reenvio) e `X-Delonix-Event-Id` o do EVENTO (igual
//! em todas as tentativas): é por este que um receptor deduplica uma entrega
//! «pelo menos uma vez». Nenhum dos dois está coberto pela assinatura HMAC, que
//! assina só o corpo. Se o registo da entrega falhar na base, o envio segue SEM
//! os dois (ver `fire`): o receptor não pode contar com eles.
//!
//! Rotas novas (contrato do ADR-0004 §4, só administradores da org):
//! - `GET  /api/orgs/{org_id}/webhooks/{hook_id}`                               um webhook
//! - `GET  /api/orgs/{org_id}/webhooks/{hook_id}/deliveries`                    lista paginada, mais recentes primeiro, `?status=`
//! - `GET  /api/orgs/{org_id}/webhooks/{hook_id}/deliveries/{delivery_id}`      uma entrega, com o payload
//! - `POST /api/orgs/{org_id}/webhooks/{hook_id}/deliveries/{delivery_id}/redeliver`  método personalizado: `202` + `Location`
//!
//! Um id de outra org e um id inexistente dão a MESMA resposta (`404`).

use axum::{
    extract::{Path, Query, State},
    http::{header::LOCATION, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use delonix_meet_application::webhooks::{DeliverySender, WebhookService};
use delonix_meet_core::DomainError;
pub use delonix_meet_domain::integration::webhooks::{Attempt, Event};
use delonix_meet_domain::integration::webhooks::{
    DeliveryDispatcher, Destination, DestinationGuard, Outcome, SecretSealer,
};
use delonix_meet_facade::{
    webhooks::{
        DeliveryListQuery, Webhook as WebhookView, WebhookDelivery, WebhookDeliveryDetail,
        WebhookDeliveryPage, WebhookReq, Webhooks,
    },
    Caller,
};
use delonix_meet_store::integration::webhooks::PgWebhooks;
pub use delonix_meet_store::integration::webhooks::{enqueue, sweep_deliveries};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::sync::Arc;
use uuid::Uuid;

use crate::{auth::AuthUser, error::ApiError, secrets_at_rest, seiva_ports::AuditTrail, AppState};

type HmacSha256 = Hmac<Sha256>;

/// `aad` do segredo de um webhook.
fn secret_aad(id: Uuid) -> String {
    secrets_at_rest::aad("org_webhooks", "secret", id)
}

/// O destino, por HTTP, com a guarda anti-SSRF e a assinatura do `generic`.
struct Http<'a>(&'a AppState);

#[async_trait::async_trait]
impl Destination for Http<'_> {
    async fn post(&self, a: &Attempt) -> Outcome {
        let outcome = self.try_post(a).await;
        let hook = a.webhook.id;
        match &outcome {
            Outcome::Http(200..=299) => {}
            Outcome::Http(code) => tracing::warn!(%hook, code, "webhook delivery failed (HTTP)"),
            Outcome::Transport(error) | Outcome::Permanent(error) => {
                tracing::warn!(%hook, error, "webhook delivery failed")
            }
        }
        outcome
    }
}

impl Http<'_> {
    async fn try_post(&self, a: &Attempt) -> Outcome {
        let (state, hook) = (self.0, &a.webhook);
        if let Err(e) = state.outbound.check_tenant_url(&hook.url).await {
            return Outcome::Permanent(format!("destino bloqueado: {e}"));
        }
        // Um segredo que não abre não se troca por um envio sem assinatura:
        // o receptor aceitaria (ou recusaria) sem saber porquê.
        let aad = secret_aad(hook.id);
        let Ok(secret) = secrets_at_rest::open(&state.config, &hook.stored_secret, &aad) else {
            return Outcome::Permanent("o segredo do webhook não abre neste servidor".into());
        };
        match request(state.outbound.tenant(), a, &secret).send().await {
            Ok(answer) => Outcome::Http(answer.status().as_u16()),
            // `without_url`: o URL de um webhook do Slack/Teams é a credencial.
            Err(e) => Outcome::Transport(e.without_url().to_string()),
        }
    }
}

/// O pedido tal como sai. Os cabeçalhos são contrato com quem recebe.
fn request(client: &reqwest::Client, a: &Attempt, secret: &str) -> reqwest::RequestBuilder {
    let raw = serde_json::to_vec(&a.payload).unwrap_or_default();
    let mut rb = client
        .post(&a.webhook.url)
        .header(reqwest::header::CONTENT_TYPE, "application/json");
    if !matches!(a.webhook.kind.as_str(), "slack" | "mattermost" | "teams") {
        rb = rb
            .header("X-Delonix-Event", &a.event)
            .header("X-Delonix-Delivery", a.delivery_id.to_string())
            .header("X-Delonix-Event-Id", a.event_id.to_string());
        // Assinatura HMAC opcional, sempre sobre os bytes que seguem — com o
        // segredo ACTUAL do webhook, já decifrado (nunca guardada no registo).
        if !secret.is_empty() {
            if let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) {
                mac.update(&raw);
                let sig = hex::encode(mac.finalize().into_bytes());
                rb = rb.header("X-Delonix-Signature", format!("sha256={sig}"));
            }
        }
    }
    rb.body(raw)
}

fn sender(state: &AppState) -> DeliverySender<PgWebhooks, Http<'_>> {
    DeliverySender {
        log: PgWebhooks {
            db: state.db.clone(),
        },
        destination: Http(state),
    }
}

fn warn_unrecorded(error: &DomainError) {
    tracing::warn!(?error, "fecho do registo da entrega falhou");
}

/// Envia o que [`enqueue`] gravou. Chama-se DEPOIS do commit.
///
/// Best-effort de propósito: o que falhar aqui fica `pending` na base e o
/// `sweep_deliveries` reagenda-o. Nada se perde por este envio falhar.
pub async fn envia(state: &AppState, fila: Vec<Attempt>) {
    for attempt in fila {
        if let Err(e) = sender(state).send(&attempt).await {
            warn_unrecorded(&e);
        }
    }
}

/// Um passo do worker: repete as entregas que já venceram. Devolve quantas.
pub async fn retry_due(state: &Arc<AppState>) -> Result<usize, DomainError> {
    let (sent, errors) = sender(state).retry_due().await?;
    errors.iter().for_each(warn_unrecorded);
    Ok(sent)
}

// ---------- CRUD (admin da organização) ----------

struct Destinations(Arc<AppState>);

#[async_trait::async_trait]
impl DestinationGuard for Destinations {
    async fn check(&self, url: &str) -> Result<(), DomainError> {
        let checked = self.0.outbound.check_tenant_url(url).await;
        checked.map(|_| ()).map_err(crate::sessions::to_domain)
    }
}

struct Secrets(Arc<AppState>);

impl SecretSealer for Secrets {
    fn seal(&self, webhook_id: Uuid, secret: &str) -> Result<String, DomainError> {
        secrets_at_rest::seal(&self.0.config, secret, &secret_aad(webhook_id))
            .map_err(crate::sessions::to_domain)
    }
}

struct Background(Arc<AppState>);

impl DeliveryDispatcher for Background {
    fn dispatch(&self, attempt: Attempt) {
        let state = self.0.clone();
        tokio::spawn(async move { envia(&state, vec![attempt]).await });
    }
}

fn service(
    state: &Arc<AppState>,
) -> WebhookService<PgWebhooks, Destinations, Secrets, Background, AuditTrail> {
    WebhookService {
        webhooks: PgWebhooks {
            db: state.db.clone(),
        },
        guard: Destinations(state.clone()),
        secrets: Secrets(state.clone()),
        sender: Background(state.clone()),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Só um administrador da organização passa daqui (`org.administer`).
async fn admin(state: &AppState, org_id: Uuid, user_id: Uuid) -> Result<Caller, ApiError> {
    crate::org::require_admin_pub(state, org_id, user_id).await?;
    Ok(Caller::verified(user_id, org_id))
}

/// Documentação OpenAPI das rotas deste módulo.
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        list,
        create,
        get_one,
        delete,
        list_deliveries,
        get_delivery,
        redeliver
    ),
    components(schemas(
        WebhookView,
        WebhookReq,
        WebhookDelivery,
        WebhookDeliveryDetail,
        WebhookDeliveryPage
    ))
)]
pub struct ApiDoc;

/// Webhooks da organização. Só administradores.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/webhooks", operation_id = "list_webhooks", tag = "webhooks",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    responses(
        (status = 200, body = Vec<WebhookView>),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    auth: crate::auth::AuthUser,
    axum::extract::Path(org_id): axum::extract::Path<Uuid>,
) -> Result<axum::Json<Vec<WebhookView>>, crate::error::ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(axum::Json(service(&state).list(&caller).await?))
}

/// Cria um webhook. O URL passa pela guarda anti-SSRF.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/webhooks", operation_id = "create_webhook", tag = "webhooks",
    security(("session" = [])),
    params(("org_id" = Uuid, Path)),
    request_body = WebhookReq,
    responses(
        (status = 200, body = WebhookView),
        (status = 400, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "`secret` não vazio sem DATA_ENCRYPTION_KEYS (`secrets.encryption_unconfigured`)"),
    )
)]
pub async fn create(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    auth: crate::auth::AuthUser,
    axum::extract::Path(org_id): axum::extract::Path<Uuid>,
    axum::Json(req): axum::Json<WebhookReq>,
) -> Result<axum::Json<WebhookView>, crate::error::ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(axum::Json(service(&state).create(&caller, req).await?))
}

/// Um webhook (sem o segredo).
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/webhooks/{hook_id}", operation_id = "get_webhook", tag = "webhooks",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("hook_id" = Uuid, Path)),
    responses(
        (status = 200, body = WebhookView),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, hook_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<WebhookView>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).one(&caller, hook_id).await?))
}

// ---------- Registo de entregas e reenvio (G7) ----------

/// Entregas de um webhook, mais recentes primeiro.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/webhooks/{hook_id}/deliveries", tag = "webhooks",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("hook_id" = Uuid, Path), DeliveryListQuery),
    responses(
        (status = 200, body = WebhookDeliveryPage),
        (status = 400, body = crate::openapi::ErrorBody, description = "page_token ou status inválido"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list_deliveries(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, hook_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<DeliveryListQuery>,
) -> Result<Json<WebhookDeliveryPage>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let page = service(&state).deliveries(&caller, hook_id, q).await?;
    Ok(Json(page))
}

/// Uma entrega, com o payload enviado.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/webhooks/{hook_id}/deliveries/{delivery_id}", tag = "webhooks",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("hook_id" = Uuid, Path), ("delivery_id" = Uuid, Path)),
    responses(
        (status = 200, body = WebhookDeliveryDetail),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_delivery(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, hook_id, delivery_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<WebhookDeliveryDetail>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let service = service(&state);
    let found = service.delivery(&caller, hook_id, delivery_id).await?;
    Ok(Json(found))
}

/// Método personalizado: volta a enviar o MESMO payload ao URL ACTUAL do
/// webhook (guarda anti-SSRF reaplicada), numa entrega nova com
/// `redelivery_of`. Responde `202` com a entrega nova em `pending`; o
/// resultado lê-se no `Location`.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/webhooks/{hook_id}/deliveries/{delivery_id}/redeliver", tag = "webhooks",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("hook_id" = Uuid, Path), ("delivery_id" = Uuid, Path)),
    responses(
        (status = 202, body = WebhookDelivery, headers(("Location" = String)), description = "Reenvio aceite; a entrega nova está `pending`."),
        (status = 400, body = crate::openapi::ErrorBody, description = "o URL actual do webhook é recusado pela guarda anti-SSRF"),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
        (status = 422, body = crate::openapi::ErrorBody, description = "webhook inactivo"),
        (status = 429, body = crate::openapi::ErrorBody, description = "demasiados reenvios para este webhook (máx. 10/min)"),
    )
)]
pub async fn redeliver(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, hook_id, delivery_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    let service = service(&state);
    let delivery = service.redeliver(&caller, hook_id, delivery_id).await?;
    let new_id = delivery.id;
    let location = format!("/api/orgs/{org_id}/webhooks/{hook_id}/deliveries/{new_id}");
    Ok((StatusCode::ACCEPTED, [(LOCATION, location)], Json(delivery)).into_response())
}

#[cfg(test)]
mod tests {
    /// O varredor (G7) contra Postgres real: a `pending` abandonada fecha-se
    /// `failed`, a que passou da retenção sai, e a recente fica intacta.
    #[sqlx::test(migrations = "./migrations")]
    async fn sweep_closes_abandoned_and_drops_expired(db: sqlx::PgPool) {
        let hook: uuid::Uuid = sqlx::query_scalar(
            "WITH u AS (INSERT INTO users (email, username, password_hash)
                        VALUES ('a@x.test', 'a', 'x') RETURNING id),
                  o AS (INSERT INTO organizations (name, slug, created_by)
                        SELECT 'X', 'x', id FROM u RETURNING id, created_by)
             INSERT INTO org_webhooks (org_id, kind, url, created_by)
             SELECT id, 'generic', 'https://hooks.test/x', created_by FROM o RETURNING id",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let insert = |age: &'static str, status: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, uuid::Uuid>(&format!(
                    "INSERT INTO webhook_deliveries (org_id, webhook_id, event, payload, status, created_at)
                     SELECT org_id, id, 'meeting.created', '{{}}'::jsonb, '{status}', now() - interval '{age}'
                       FROM org_webhooks WHERE id = $1 RETURNING id"
                ))
                .bind(hook)
                .fetch_one(&db)
                .await
                .unwrap()
            }
        };
        let expired = insert("31 days", "succeeded").await;
        let abandoned = insert("10 minutes", "pending").await;
        let in_flight = insert("5 seconds", "pending").await;
        let recent = insert("29 days", "failed").await;

        let (a, d) = super::sweep_deliveries(&db).await.unwrap();
        assert_eq!((a, d), (1, 1));
        let rows: Vec<(uuid::Uuid, String, Option<String>)> =
            sqlx::query_as("SELECT id, status, error FROM webhook_deliveries")
                .fetch_all(&db)
                .await
                .unwrap();
        let by_id = |id| rows.iter().find(|r| r.0 == id);
        assert!(by_id(expired).is_none(), "passou da retenção");
        let ab = by_id(abandoned).unwrap();
        assert_eq!(ab.1, "failed");
        assert_eq!(
            ab.2.as_deref(),
            Some(delonix_meet_domain::integration::webhook_delivery::ABANDONED_ERROR)
        );
        assert_eq!(by_id(in_flight).unwrap().1, "pending", "ainda em curso");
        assert_eq!(by_id(recent).unwrap().1, "failed");
    }
}

/// Apaga um webhook.
#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/webhooks/{hook_id}", operation_id = "delete_webhook", tag = "webhooks",
    security(("session" = [])),
    params(("org_id" = Uuid, Path), ("hook_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Webhook apagado."),
        (status = 403, body = crate::openapi::ErrorBody),
    )
)]
pub async fn delete(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    auth: crate::auth::AuthUser,
    axum::extract::Path((org_id, hook_id)): axum::extract::Path<(Uuid, Uuid)>,
) -> Result<axum::http::StatusCode, crate::error::ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    service(&state).delete(&caller, hook_id).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
