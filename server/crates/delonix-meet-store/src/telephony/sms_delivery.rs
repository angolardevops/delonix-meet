//! Adaptador Postgres da entrega de SMS.
//!
//! A reivindicação do AGENTE não está aqui: fica em `sms::agent_claim`, no
//! servidor, onde o portão `check-filas-reivindicacao.sh` a conta pelo nome.

use async_trait::async_trait;
use delonix_meet_core::{
    jobs::{Queue, Retry},
    DomainError,
};
use delonix_meet_domain::telephony::sms_delivery::{
    Agent, Outcome, Outgoing, SeenDevice, SmsAgentRepository, SmsOperatorQueue,
};
use sqlx::PgPool;
use uuid::Uuid;

/// A fila do envio por operador, declarada uma vez.
///
/// Era um `UPDATE … FOR UPDATE SKIP LOCKED` à mão, o quinto de sete iguais no
/// servidor. Passa pela peça comum (`store::jobs`), e com isso **ganha a
/// justiça entre organizações**: o lote reparte-se pelos inquilinos em vez de
/// ser dado por ordem de chegada. Antes, uma organização com mil mensagens em
/// fila levava todos os lotes de dez e as das outras esperavam que ela
/// esvaziasse.
///
/// `Retry::ONCE` mantém a regra desta fila, que é deliberada e está escrita no
/// `fail_stale`: **não se reenvia para não duplicar**. Uma mensagem entregue ao
/// operador e não confirmada pode ter saído, e mandá-la outra vez custa dinheiro
/// a quem a recebe duas vezes. Dar-lhe tentativas é uma decisão de produto, não
/// uma consequência deste refactor.
const OPERATOR_QUEUE: Queue = Queue {
    name: "sms_operator",
    table: "sms_message",
    id_column: "id",
    ready_when: "route = 'operator' AND status = 'queued'",
    claim_set: "status = 'claimed', claimed_at = now()",
    returning: "id, to_e164, body, operator",
    order_by: "created_at",
    tenant_column: Some("org_id"),
    batch: 10,
};

#[derive(sqlx::FromRow)]
struct OutgoingRow {
    id: Uuid,
    to_e164: String,
    body: String,
    operator: Option<String>,
}

pub struct PgSmsDelivery {
    pub db: PgPool,
}

#[async_trait]
impl SmsOperatorQueue for PgSmsDelivery {
    async fn claim(&self) -> Result<Vec<Outgoing>, DomainError> {
        let rows: Vec<OutgoingRow> =
            crate::jobs::claim(&self.db, &OPERATOR_QUEUE, &Retry::ONCE, None)
                .await
                .map_err(DomainError::internal)?;
        let outgoing = |r: OutgoingRow| Outgoing {
            id: r.id,
            to: r.to_e164,
            body: r.body,
            operator: r.operator,
        };
        Ok(rows.into_iter().map(outgoing).collect())
    }

    async fn finish(&self, message: Uuid, outcome: &Outcome) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE sms_message
             SET status = CASE WHEN $2 THEN 'sent' ELSE 'failed' END,
                 sent_at = CASE WHEN $2 THEN now() END, error = $3, provider_ref = $4
             WHERE id = $1 AND status = 'claimed'",
        )
        .bind(message)
        .bind(outcome.sent)
        .bind(&outcome.error)
        .bind(&outcome.provider_ref)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn fail_stale(&self, minutes: i32) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE sms_message SET status = 'failed',
                 error = CASE status
                     WHEN 'queued' THEN 'nenhum gateway reclamou a mensagem a tempo'
                     ELSE 'o envio não foi confirmado; não se reenvia para não duplicar' END
             WHERE status IN ('queued', 'claimed')
               AND COALESCE(claimed_at, created_at) < now() - make_interval(mins => $1)",
        )
        .bind(minutes)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }
}

#[async_trait]
impl SmsAgentRepository for PgSmsDelivery {
    async fn agent(&self, token_hash: &str) -> Result<Option<Agent>, DomainError> {
        let row: Option<(Uuid, Uuid)> = sqlx::query_as(
            "UPDATE sms_gateway SET last_seen_at = now()
             WHERE token_hash = $1 AND revoked_at IS NULL
             RETURNING id, org_id",
        )
        .bind(token_hash)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(gateway_id, org_id)| Agent { gateway_id, org_id }))
    }

    async fn report(&self, agent: Agent, seen: &[SeenDevice]) -> Result<(), DomainError> {
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        for d in seen {
            sqlx::query(
            "INSERT INTO sms_device
                 (gateway_id, org_id, device_key, vendor_id, product_id, manufacturer, product,
                  serial, kind, transport, port, capable, reason, operator_name, signal_percent, last_seen_at,
                  battery_percent, balance_e4, balance_currency, balance_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, now(),
                     $16, $17, $18, CASE WHEN $17::bigint IS NULL THEN NULL ELSE now() END)
             ON CONFLICT (gateway_id, device_key) DO UPDATE SET
                 vendor_id = EXCLUDED.vendor_id, product_id = EXCLUDED.product_id,
                 manufacturer = EXCLUDED.manufacturer, product = EXCLUDED.product,
                 serial = EXCLUDED.serial, kind = EXCLUDED.kind, transport = EXCLUDED.transport,
                 port = EXCLUDED.port, capable = EXCLUDED.capable, reason = EXCLUDED.reason,
                 operator_name = EXCLUDED.operator_name, signal_percent = EXCLUDED.signal_percent,
                 last_seen_at = now(), battery_percent = EXCLUDED.battery_percent,
                 balance_e4 = COALESCE(EXCLUDED.balance_e4, sms_device.balance_e4),
                 balance_currency = COALESCE(EXCLUDED.balance_currency, sms_device.balance_currency),
                 balance_at = COALESCE(EXCLUDED.balance_at, sms_device.balance_at)",
        )
        .bind(agent.gateway_id)
        .bind(agent.org_id)
        .bind(&d.device_key)
        .bind(&d.vendor_id)
        .bind(&d.product_id)
        .bind(&d.manufacturer)
        .bind(&d.product)
        .bind(&d.serial)
        .bind(&d.kind)
        .bind(&d.transport)
        .bind(&d.port)
        .bind(d.capable)
        .bind(&d.reason)
        .bind(&d.operator_name)
        .bind(d.signal_percent)
        .bind(d.battery_percent)
        .bind(d.balance.map(|b| b.amount_e4))
        .bind(d.balance.map(|b| b.currency.as_str()))
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        }
        // Os que não se vêem há uma semana saem do inventário.
        sqlx::query(
            "DELETE FROM sms_device
             WHERE gateway_id = $1 AND last_seen_at < now() - interval '7 days'",
        )
        .bind(agent.gateway_id)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)
    }

    async fn finish_claimed(
        &self,
        agent: Agent,
        message: Uuid,
        outcome: &Outcome,
    ) -> Result<bool, DomainError> {
        let done = sqlx::query(
            "UPDATE sms_message
             SET status = CASE WHEN $4 THEN 'sent' ELSE 'failed' END,
                 sent_at = CASE WHEN $4 THEN now() END,
                 error = $5, provider_ref = $6
             WHERE id = $1 AND org_id = $2 AND claimed_by = $3 AND status = 'claimed'",
        )
        .bind(message)
        .bind(agent.org_id)
        .bind(agent.gateway_id)
        .bind(outcome.sent)
        .bind(&outcome.error)
        .bind(&outcome.provider_ref)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(done.rows_affected() > 0)
    }
}
