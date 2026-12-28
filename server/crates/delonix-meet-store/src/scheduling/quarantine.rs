//! Adaptador Postgres da quarentena.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::quarantine::{QuarantineRepository, Unanswered};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct UnansweredRow {
    user_id: Uuid,
    username: String,
    count: i64,
}

/// O predicado «esta pessoa é, ou foi, da organização», a partir das expressões
/// SQL da organização e da pessoa. É de `org.rs`, onde vive a regra de
/// pertença; aqui só se usa. Nunca recebe texto do cliente.
pub type SubjectInOrg = fn(&str, &str) -> String;

pub struct PgQuarantine {
    db: PgPool,
    subject_in_org: SubjectInOrg,
}

impl PgQuarantine {
    #[must_use]
    pub fn new(db: PgPool, subject_in_org: SubjectInOrg) -> Self {
        Self { db, subject_in_org }
    }
}

#[async_trait]
impl QuarantineRepository for PgQuarantine {
    /// Só membros da organização e reuniões começadas no período: o custo
    /// depende da organização e não da base inteira (5-26 ms nas maiores da
    /// base semeada).
    async fn sweep_org(&self, org_id: Uuid, days: i32) -> Result<(), DomainError> {
        let in_org = (self.subject_in_org)("$1", "i.user_id");
        sqlx::query(&format!(
            "INSERT INTO meet_quarantine (user_id, meeting_id)
         SELECT i.user_id, i.meeting_id FROM meeting_invitees i
         JOIN meetings m ON m.id = i.meeting_id
         WHERE i.status = 'pending'
           AND m.starts_at >= now() - make_interval(days => $2)
           AND m.starts_at < now()
           AND {in_org}
           AND NOT EXISTS (
                 SELECT 1 FROM meet_quarantine q
                 WHERE q.user_id = i.user_id AND q.meeting_id = i.meeting_id)
         ON CONFLICT DO NOTHING"
        ))
        .bind(org_id)
        .bind(days)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn ranking(&self, org_id: Uuid, days: i32) -> Result<Vec<Unanswered>, DomainError> {
        let in_org = (self.subject_in_org)("$2", "u.id");
        let rows: Vec<UnansweredRow> = sqlx::query_as(&format!(
            "SELECT u.id AS user_id, u.username, COUNT(*) AS count
         FROM meet_quarantine mq
         JOIN users u ON u.id = mq.user_id
         JOIN meetings m ON m.id = mq.meeting_id
         WHERE m.starts_at >= now() - make_interval(days => $1::int)
           AND {in_org}
         GROUP BY u.id, u.username
         ORDER BY count DESC, u.username
         LIMIT 100"
        ))
        .bind(days)
        .bind(org_id)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        let unanswered = |r: UnansweredRow| Unanswered {
            user_id: r.user_id,
            username: r.username,
            count: r.count,
        };
        Ok(rows.into_iter().map(unanswered).collect())
    }
}
