//! Adaptador Postgres das sessões (`user_sessions` e os refresh tokens delas).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_domain::identity::session as rules;
use sqlx::PgPool;
use uuid::Uuid;

/// `(user_id, revoked_at, last_seen_at, reauthenticated_at)`.
type StateRow = (
    Uuid,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
);

#[derive(sqlx::FromRow)]
struct LiveRow {
    session_id: Uuid,
    user_agent: Option<String>,
    ip_address: Option<String>,
    session_started_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    token_hash: Option<String>,
}

fn boom(e: sqlx::Error) -> rules::RepositoryError {
    rules::RepositoryError::new(e)
}

pub struct PgSessions {
    db: PgPool,
}

impl PgSessions {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

/// Varredor: sessões sem refresh token vivo passam a `expired`; sessões
/// terminadas há mais de 90 dias, cerimónias WebAuthn vencidas e estados SSO
/// pendentes vencidos (A2) saem.
pub async fn sweep(db: &PgPool) -> Result<(u64, u64), sqlx::Error> {
    let expired = sqlx::query(
        "UPDATE user_sessions s SET revoked_at = now(), revoked_reason = 'expired'
          WHERE s.revoked_at IS NULL
            AND s.created_at < now() - interval '1 hour'
            AND NOT EXISTS (SELECT 1 FROM refresh_tokens t
                             WHERE t.session_id = s.id AND NOT t.revoked AND t.expires_at > now())",
    )
    .execute(db)
    .await?
    .rows_affected();
    let deleted =
        sqlx::query("DELETE FROM user_sessions WHERE revoked_at < now() - interval '90 days'")
            .execute(db)
            .await?
            .rows_affected();
    sqlx::query("DELETE FROM webauthn_ceremonies WHERE expires_at < now()")
        .execute(db)
        .await?;
    // O consumo em `sso_callback` já é atómico e já filtra os vencidos (A2):
    // isto é só limpeza, para a tabela não crescer com `authorize` que nunca
    // chegou ao `callback` (link copiado mas não aberto, aba fechada, etc).
    sqlx::query("DELETE FROM sso_pending_states WHERE created_at < now() - interval '10 minutes'")
        .execute(db)
        .await?;
    Ok((expired, deleted))
}

#[async_trait]
impl rules::SessionRepository for PgSessions {
    async fn upsert(&self, session: &rules::SessionRecord) -> Result<(), rules::RepositoryError> {
        sqlx::query(
            "INSERT INTO user_sessions
                (id, user_id, auth_method, user_agent, ip, created_at, reauthenticated_at)
             VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $3 = 'legacy' THEN NULL ELSE now() END)
             ON CONFLICT (id) DO UPDATE
                SET last_seen_at = now(), user_agent = EXCLUDED.user_agent, ip = EXCLUDED.ip
              WHERE user_sessions.user_id = EXCLUDED.user_id",
        )
        .bind(session.id)
        .bind(session.user_id)
        .bind(session.method.as_str())
        .bind(&session.user_agent)
        .bind(&session.ip)
        .bind(session.started_at)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(())
    }

    async fn state(&self, id: Uuid) -> Result<Option<rules::SessionState>, rules::RepositoryError> {
        let row: Option<StateRow> = sqlx::query_as(
            "SELECT user_id, revoked_at, last_seen_at, reauthenticated_at
               FROM user_sessions WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)?;
        Ok(row.map(
            |(user_id, revoked_at, last_seen_at, reauthenticated_at)| rules::SessionState {
                user_id,
                revoked: revoked_at.is_some(),
                last_seen_at,
                reauthenticated_at,
            },
        ))
    }

    async fn touch(&self, id: Uuid) -> Result<(), rules::RepositoryError> {
        sqlx::query(
            "UPDATE user_sessions SET last_seen_at = now() WHERE id = $1 AND revoked_at IS NULL",
        )
        .bind(id)
        .execute(&self.db)
        .await
        .map_err(boom)?;
        Ok(())
    }

    // Lê-se de `user_sessions` e não de `refresh_tokens`: uma autorização OAuth
    // (ADR-0028) abre sessão aqui mas guarda o refresh noutra tabela. O `EXISTS`
    // sobre as DUAS deixa de fora a sessão cujo refresh já expirou.
    async fn live(&self, user_id: Uuid) -> Result<Vec<rules::LiveSession>, rules::RepositoryError> {
        let rows: Vec<LiveRow> = sqlx::query_as(
            "SELECT s.id AS session_id,
                NULLIF(s.user_agent, '') AS user_agent,
                NULLIF(s.ip, '')         AS ip_address,
                s.created_at             AS session_started_at,
                s.last_seen_at           AS created_at,
                (SELECT r.token_hash FROM refresh_tokens r
                   WHERE r.session_id = s.id AND r.user_id = s.user_id
                     AND NOT r.revoked AND r.expires_at > now()
                   ORDER BY r.created_at DESC LIMIT 1) AS token_hash
           FROM user_sessions s
          WHERE s.user_id = $1 AND s.revoked_at IS NULL
            AND (EXISTS (SELECT 1 FROM refresh_tokens r
                          WHERE r.session_id = s.id AND r.user_id = s.user_id
                            AND NOT r.revoked AND r.expires_at > now())
                 OR EXISTS (SELECT 1 FROM oauth_refresh_tokens o
                             WHERE o.session_id = s.id AND o.user_id = s.user_id
                               AND o.revoked_at IS NULL AND o.expires_at > now()))
          ORDER BY s.last_seen_at DESC",
        )
        .bind(user_id)
        .fetch_all(&self.db)
        .await
        .map_err(boom)?;
        Ok(rows
            .into_iter()
            .map(|r| rules::LiveSession {
                id: r.session_id,
                user_agent: r.user_agent,
                ip: r.ip_address,
                started_at: r.session_started_at,
                last_seen_at: r.created_at,
                token_hash: r.token_hash,
            })
            .collect())
    }

    async fn active_ids(
        &self,
        user_id: Uuid,
        keep: Option<Uuid>,
    ) -> Result<Vec<Uuid>, rules::RepositoryError> {
        sqlx::query_scalar(
            "SELECT id FROM user_sessions
              WHERE user_id = $1 AND revoked_at IS NULL AND ($2::uuid IS NULL OR id <> $2)",
        )
        .bind(user_id)
        .bind(keep)
        .fetch_all(&self.db)
        .await
        .map_err(boom)
    }

    async fn revoke(
        &self,
        user_id: Uuid,
        id: Uuid,
        reason: &str,
    ) -> Result<bool, rules::RepositoryError> {
        let mut tx = self.db.begin().await.map_err(boom)?;
        let sessions = sqlx::query(
            "UPDATE user_sessions SET revoked_at = now(), revoked_reason = $3
              WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
        )
        .bind(id)
        .bind(user_id)
        .bind(reason)
        .execute(&mut *tx)
        .await
        .map_err(boom)?
        .rows_affected();
        // Filtrado pelo dono também aqui: `refresh_tokens.session_id` não tem
        // chave estrangeira (0065), e o id de uma sessão alheia não revoga nada.
        let tokens = sqlx::query(
            "UPDATE refresh_tokens SET revoked = TRUE
              WHERE session_id = $1 AND user_id = $2 AND NOT revoked",
        )
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(boom)?
        .rows_affected();
        tx.commit().await.map_err(boom)?;
        Ok(sessions > 0 || tokens > 0)
    }

    async fn mark_reauthenticated(
        &self,
        user_id: Uuid,
        id: Uuid,
    ) -> Result<Option<DateTime<Utc>>, rules::RepositoryError> {
        sqlx::query_scalar(
            "UPDATE user_sessions SET reauthenticated_at = now()
              WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL
              RETURNING reauthenticated_at",
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(boom)
    }
}
