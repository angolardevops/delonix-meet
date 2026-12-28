//! O contexto de tenant das tabelas com Row-Level Security (ADR-0002).

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Abre uma transacção em nome de `user_id`: as políticas só mostram as linhas
/// das organizações dele. Fail-closed: uma tabela com RLS lida fora daqui
/// devolve ZERO linhas. No fim, `commit()`.
pub async fn tenant_tx(
    db: &PgPool,
    user_id: Uuid,
) -> Result<Transaction<'_, Postgres>, sqlx::Error> {
    let mut tx = db.begin().await?;
    // `is_local = true`: o valor morre com a transacção.
    sqlx::query("SELECT set_config('app.user_id', $1, true)")
        .bind(user_id.to_string())
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
