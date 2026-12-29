//! Adaptador Postgres do dial-in de uma sala.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::personal_room::{DialIn, DialIns};
use sqlx::PgPool;
use uuid::Uuid;

/// Quantos PINs se sorteiam: um pode já estar em uso no mesmo número.
const PIN_ATTEMPTS: usize = 8;

pub struct PgDialIns {
    pub db: PgPool,
    pub new_pin: fn() -> String,
}

#[derive(sqlx::FromRow)]
struct ActiveRow {
    id: Uuid,
    org_id: Uuid,
    number: String,
    pin: String,
}

impl PgDialIns {
    /// Com vários, o mais recente.
    async fn active(&self, orgs: &[Uuid], code: &str) -> Result<Option<ActiveRow>, DomainError> {
        sqlx::query_as(
            "SELECT vr.id, vr.org_id, d.e164 AS number, vr.pin
               FROM voice_room vr JOIN voice_did d ON d.id = vr.did_id
              WHERE vr.room_code = $1 AND vr.org_id = ANY($2)
                AND vr.status = 'active' AND d.active
              ORDER BY vr.created_at DESC LIMIT 1",
        )
        .bind(code)
        .bind(orgs)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)
    }
}

#[async_trait]
impl DialIns for PgDialIns {
    async fn of_room(&self, orgs: &[Uuid], code: &str) -> Result<Option<DialIn>, DomainError> {
        let active = self.active(orgs, code).await?;
        Ok(active.map(|a| DialIn {
            number: a.number,
            pin: a.pin,
        }))
    }

    async fn rotate_pin(&self, orgs: &[Uuid], code: &str) -> Result<Option<Uuid>, DomainError> {
        let Some(active) = self.active(orgs, code).await? else {
            return Ok(None);
        };
        for _ in 0..PIN_ATTEMPTS {
            let pin = (self.new_pin)();
            if pin == active.pin {
                continue;
            }
            let written =
                sqlx::query("UPDATE voice_room SET pin = $1 WHERE id = $2 AND status = 'active'")
                    .bind(&pin)
                    .bind(active.id)
                    .execute(&self.db)
                    .await;
            match written {
                Ok(done) => return Ok((done.rows_affected() == 1).then_some(active.org_id)),
                Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {}
                Err(e) => return Err(DomainError::internal(e)),
            }
        }
        Err(DomainError::internal("não foi possível gerar um PIN livre"))
    }
}
