//! Adaptador Postgres da verificação do PIN: os dois contadores (origem e
//! ramal), sempre com a linha presa enquanto se decide.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::extension_pin::{
    Counter, OriginCharge, OriginLock, PinAttempt, PinCheckRepository, PinMatcher,
    EXTENSION_THROTTLE, ORIGIN_THROTTLE,
};
use sqlx::PgPool;
use uuid::Uuid;

/// Um contador, com as idades calculadas pela base (um só relógio).
#[derive(sqlx::FromRow)]
struct CounterRow {
    failures: i32,
    window_age: Option<i64>,
    lock_level: i32,
    lock_ended_ago: Option<i64>,
}

impl From<CounterRow> for Counter {
    fn from(r: CounterRow) -> Self {
        Counter {
            failures: r.failures,
            window_age_secs: r.window_age,
            lock_level: r.lock_level,
            lock_ended_secs_ago: r.lock_ended_ago,
        }
    }
}

pub struct PgPinCheck {
    pub db: PgPool,
}

#[async_trait]
impl PinCheckRepository for PgPinCheck {
    /// As origens não se guardam para sempre (o número de quem liga é um dado
    /// pessoal, e a tabela crescia com cada número que alguma vez falhou): sai a
    /// linha que não mexe há mais do que o maior bloqueio mais o esquecimento do
    /// nível, e cujo último bloqueio — se houve — já foi esquecido. Uma linha
    /// assim é igual a não ter linha. Oportunista, a cada verificação: o volume
    /// é o das chamadas, e há índice em `updated_at`.
    async fn forget_stale_origins(&self) -> Result<(), DomainError> {
        let t = ORIGIN_THROTTLE;
        sqlx::query(
            "DELETE FROM voice_pin_origins
          WHERE updated_at < now() - make_interval(secs => $1)
            AND (locked_until IS NULL OR locked_until < now() - make_interval(secs => $2))",
        )
        .bind((t.max_lock_secs + t.level_decay_secs) as f64)
        .bind(t.level_decay_secs as f64)
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }

    async fn charge_origin(&self, key: &str) -> Result<OriginCharge, DomainError> {
        #[derive(sqlx::FromRow)]
        struct Row {
            #[sqlx(flatten)]
            counter: CounterRow,
            window_started_at: Option<DateTime<Utc>>,
            locked_until: Option<DateTime<Utc>>,
        }
        let t = ORIGIN_THROTTLE;
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        sqlx::query(
            "INSERT INTO voice_pin_origins (origin) VALUES ($1) ON CONFLICT (origin) DO NOTHING",
        )
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        let row: Row = sqlx::query_as(
            "SELECT failures,
                FLOOR(EXTRACT(EPOCH FROM (now() - window_started_at)))::BIGINT AS window_age,
                lock_level,
                FLOOR(EXTRACT(EPOCH FROM (now() - locked_until)))::BIGINT AS lock_ended_ago,
                window_started_at, locked_until
           FROM voice_pin_origins WHERE origin = $1 FOR UPDATE",
        )
        .bind(key)
        .fetch_one(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        let (prev_window_started_at, prev_locked_until) = (row.window_started_at, row.locked_until);
        let c: Counter = row.counter.into();
        if let Some(secs) = t.locked_for(&c) {
            tx.commit().await.map_err(DomainError::internal)?;
            return Ok(OriginCharge::Locked(secs));
        }
        let a = t.after_failure(&c);
        sqlx::query(
            "UPDATE voice_pin_origins
            SET failures = $2,
                window_started_at = CASE WHEN $5::float8 IS NOT NULL THEN NULL
                                         WHEN $3 THEN now() ELSE window_started_at END,
                lock_level = $4,
                locked_until = CASE WHEN $5::float8 IS NULL THEN locked_until
                                    ELSE now() + make_interval(secs => $5::float8) END,
                updated_at = now()
          WHERE origin = $1",
        )
        .bind(key)
        .bind(a.failures)
        .bind(a.restart_window)
        .bind(a.lock_level)
        .bind(a.lock_secs.map(|s| s as f64))
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)?;
        Ok(OriginCharge::Charged {
            lock: a.lock_secs.map(|secs| OriginLock {
                secs,
                level: a.lock_level,
                prev_window_started_at,
                prev_locked_until,
            }),
        })
    }

    async fn refund_origin(&self, key: &str, lock: Option<&OriginLock>) -> Result<(), DomainError> {
        match lock {
            None => {
                sqlx::query(
                    "UPDATE voice_pin_origins
                    SET failures = GREATEST(failures - 1, 0), updated_at = now()
                  WHERE origin = $1",
                )
                .bind(key)
                .execute(&self.db)
                .await
                .map_err(DomainError::internal)?;
            }
            Some(l) => {
                sqlx::query(
                    "UPDATE voice_pin_origins
                    SET failures = $2, window_started_at = $3, lock_level = $4,
                        locked_until = $5, updated_at = now()
                  WHERE origin = $1 AND lock_level = $6 AND failures = 0
                    AND window_started_at IS NULL",
                )
                .bind(key)
                .bind(ORIGIN_THROTTLE.max_failures - 1)
                .bind(l.prev_window_started_at)
                .bind(l.level - 1)
                .bind(l.prev_locked_until)
                .bind(l.level)
                .execute(&self.db)
                .await
                .map_err(DomainError::internal)?;
            }
        }
        Ok(())
    }

    async fn owner(&self, org: Uuid, extension: &str) -> Result<Option<Option<Uuid>>, DomainError> {
        sqlx::query_scalar(
            "SELECT member_id FROM voice_extensions
              WHERE org_id = $1 AND extension = $2 AND active",
        )
        .bind(org)
        .bind(extension)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn attempt(
        &self,
        org: Uuid,
        extension: &str,
        matches: PinMatcher<'_>,
    ) -> Result<PinAttempt, DomainError> {
        let t = EXTENSION_THROTTLE;
        #[derive(sqlx::FromRow)]
        struct Row {
            id: Uuid,
            member_id: Option<Uuid>,
            label: String,
            name: Option<String>,
            pin_hash: Option<String>,
            #[sqlx(flatten)]
            counter: CounterRow,
        }
        let mut tx = self.db.begin().await.map_err(DomainError::internal)?;
        let row: Option<Row> = sqlx::query_as(
            "SELECT e.id, e.member_id, e.label, COALESCE(u.display_name, u.username) AS name,
                e.pin_hash, e.pin_failed_attempts AS failures,
                FLOOR(EXTRACT(EPOCH FROM (now() - e.pin_failure_window_at)))::BIGINT AS window_age,
                e.pin_lock_level AS lock_level,
                FLOOR(EXTRACT(EPOCH FROM (now() - e.pin_locked_until)))::BIGINT AS lock_ended_ago
           FROM voice_extensions e LEFT JOIN users u ON u.id = e.member_id
          WHERE e.org_id = $1 AND e.extension = $2 AND e.active
            FOR UPDATE OF e",
        )
        .bind(org)
        .bind(extension)
        .fetch_optional(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        let Some(row) = row else {
            return Ok(PinAttempt::Gone);
        };
        let counter: Counter = row.counter.into();
        if let Some(secs) = t.locked_for(&counter) {
            return Ok(PinAttempt::Locked(secs));
        }
        let Some(hash) = row.pin_hash else {
            return Ok(PinAttempt::NotSet);
        };

        if matches(&hash) {
            // Um acerto zera tudo, incluindo o nível: quem sabe o PIN é o dono.
            sqlx::query(
                "UPDATE voice_extensions
                SET pin_failed_attempts = 0, pin_failure_window_at = NULL,
                    pin_lock_level = 0, pin_locked_until = NULL
              WHERE id = $1",
            )
            .bind(row.id)
            .execute(&mut *tx)
            .await
            .map_err(DomainError::internal)?;
            tx.commit().await.map_err(DomainError::internal)?;
            return Ok(PinAttempt::Valid {
                extension_id: row.id,
                member_id: row.member_id,
                display_name: row.name.unwrap_or(row.label),
            });
        }

        let a = t.after_failure(&counter);
        // Ao bloquear, a janela fecha: passado o bloqueio, são outra vez cinco
        // tentativas numa janela nova. O `pin_locked_until` de um bloqueio antigo
        // fica: é por ele que o nível se esquece (`level_decay_secs`).
        sqlx::query(
            "UPDATE voice_extensions
            SET pin_failed_attempts = $2,
                pin_failure_window_at = CASE WHEN $5::float8 IS NOT NULL THEN NULL
                                             WHEN $3 THEN now() ELSE pin_failure_window_at END,
                pin_lock_level = $4,
                pin_locked_until = CASE WHEN $5::float8 IS NULL THEN pin_locked_until
                                        ELSE now() + make_interval(secs => $5::float8) END
          WHERE id = $1",
        )
        .bind(row.id)
        .bind(a.failures)
        .bind(a.restart_window)
        .bind(a.lock_level)
        .bind(a.lock_secs.map(|s| s as f64))
        .execute(&mut *tx)
        .await
        .map_err(DomainError::internal)?;
        tx.commit().await.map_err(DomainError::internal)?;

        Ok(PinAttempt::Failed(a))
    }
}
