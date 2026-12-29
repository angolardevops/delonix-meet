//! Adaptador Postgres dos SMS de reunião.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{
    jobs::{Queue, Retry},
    DomainError,
};
use delonix_meet_domain::telephony::sms_meetings::{MeetingToTell, SmsMeetingRepository};
use sqlx::PgPool;
use uuid::Uuid;

/// Reivindicações por passo do varrimento.
const REMINDER_BATCH: i64 = 20;

/// A fila dos lembretes, declarada uma vez.
///
/// `Retry::ONCE` não é omissão: a marca escreve-se ANTES de enviar e o módulo
/// diz porquê — «no máximo uma vez». Um lembrete repetido é ruído pago.
///
/// `tenant_column: Some("owner_id")` e não `org_id`: as `meetings` não têm
/// coluna de organização (só dono — ver migração 0031), e o dono serve bem a
/// justiça aqui, porque é por pessoa que os lembretes se acumulam. Uma pessoa
/// com cem reuniões na mesma janela deixa de empurrar as outras para trás.
const REMINDER_QUEUE: Queue = Queue {
    name: "sms_reminder",
    table: "meetings",
    id_column: "id",
    ready_when: "sms_reminder_min IS NOT NULL AND sms_reminder_done_at IS NULL \
                 AND starts_at - make_interval(mins => sms_reminder_min) <= now()",
    claim_set: "sms_reminder_done_at = now()",
    returning: "id, owner_id, title, starts_at",
    order_by: "starts_at",
    tenant_column: Some("owner_id"),
    batch: REMINDER_BATCH,
};

#[derive(sqlx::FromRow)]
struct DueRow {
    id: Uuid,
    owner_id: Uuid,
    title: String,
    starts_at: DateTime<Utc>,
}

pub struct PgSmsMeetings {
    pub db: PgPool,
}

#[async_trait]
impl SmsMeetingRepository for PgSmsMeetings {
    async fn org_domain(&self, org: Uuid) -> Result<String, DomainError> {
        let domain: Option<String> =
            sqlx::query_scalar("SELECT domain FROM organizations WHERE id = $1")
                .bind(org)
                .fetch_optional(&self.db)
                .await
                .map_err(DomainError::internal)?;
        Ok(domain.unwrap_or_default())
    }

    async fn claim_due(&self) -> Result<Vec<MeetingToTell>, DomainError> {
        let rows: Vec<DueRow> = crate::jobs::claim(&self.db, &REMINDER_QUEUE, &Retry::ONCE, None)
            .await
            .map_err(DomainError::internal)?;
        let due = |r: DueRow| MeetingToTell {
            id: r.id,
            owner_id: r.owner_id,
            title: r.title,
            starts_at: r.starts_at,
        };
        Ok(rows.into_iter().map(due).collect())
    }

    async fn expected(&self, meeting: Uuid) -> Result<Vec<Uuid>, DomainError> {
        sqlx::query_scalar(
            "SELECT user_id FROM meeting_invitees WHERE meeting_id = $1 AND status <> 'declined'",
        )
        .bind(meeting)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}
