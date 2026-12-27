//! Os portos transversais do Seiva, sobre o que este servidor já tem. Um sítio
//! só: cada contexto migrado usa estes, não os reescreve.

use uuid::Uuid;

/// Ids aleatórios (UUID v4). Vêm por porto para um teste os poder prever.
pub struct RandomIds;

impl seiva_core::ports::IdGenerator for RandomIds {
    fn new_id(&self) -> seiva_core::ports::Id {
        seiva_core::ports::Id(*Uuid::new_v4().as_bytes())
    }
}

/// A trilha imutável que já existe (`audit_logs`). O `summary` é a descrição
/// que o caso de uso escreveu; é ele que vai para a coluna `detail`.
pub struct AuditTrail {
    db: sqlx::PgPool,
}

impl AuditTrail {
    pub fn new(db: sqlx::PgPool) -> Self {
        Self { db }
    }
}

#[async_trait::async_trait]
impl seiva_core::ports::AuditSink for AuditTrail {
    async fn record(
        &self,
        entry: &seiva_core::ports::AuditEntry,
    ) -> seiva_core::ports::PortResult<()> {
        let org = entry.tenant.as_deref().and_then(|t| t.parse().ok());
        let actor: Uuid = entry.actor.parse()?;
        let detail = entry
            .details
            .iter()
            .find(|(k, _)| k == "summary")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        crate::audit::log(&self.db, org, actor, &entry.operation, &detail).await;
        Ok(())
    }
}
