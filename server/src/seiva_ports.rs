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

/// A mesma trilha, a contar nas métricas as linhas que não se conseguiram
/// gravar.
pub(crate) struct CountedAuditTrail<'a>(pub(crate) &'a crate::AppState);

#[async_trait::async_trait]
impl seiva_core::ports::AuditSink for CountedAuditTrail<'_> {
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
        crate::audit::log_com_metricas(
            &self.0.db,
            Some(&self.0.metrics),
            org,
            actor,
            &entry.operation,
            &detail,
        )
        .await;
        Ok(())
    }
}

/// O DLP da plataforma, sobre o texto que as pessoas escrevem.
pub struct Dlp;

impl delonix_meet_domain::scheduling::minutes::Redactor for Dlp {
    fn redact(&self, text: &str) -> String {
        crate::dlp::censor(text)
    }
}

/// O correio da plataforma para uma conta: sem organização e sem dedupe, porque
/// quem pede outra vez QUER outra mensagem.
pub struct AccountMail {
    state: std::sync::Arc<crate::AppState>,
    purpose: crate::mail::Purpose,
}

impl AccountMail {
    pub fn new(state: std::sync::Arc<crate::AppState>, purpose: crate::mail::Purpose) -> Self {
        Self { state, purpose }
    }
}

#[async_trait::async_trait]
impl delonix_meet_domain::identity::email_proof::AccountMailer for AccountMail {
    fn enabled(&self) -> bool {
        crate::mail::enabled(&self.state)
    }

    async fn enqueue(
        &self,
        to: &str,
        subject: &str,
        body: &str,
    ) -> Result<(), delonix_meet_domain::identity::email_proof::RepositoryError> {
        crate::mail::enqueue(
            &self.state,
            crate::mail::Outgoing {
                org_id: None,
                purpose: self.purpose,
                to,
                subject,
                body,
                dedupe_key: None,
                calendar: None,
            },
        )
        .await
        .map(|_| ())
        .map_err(|e| {
            delonix_meet_domain::identity::email_proof::RepositoryError::new(format!("{e:?}"))
        })
    }
}
