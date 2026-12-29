//! O que uma organização configurou para encaminhar as suas chamadas.

use super::{
    cost::PricePoint,
    dial_plan::{DialRule, DialRuleInput, Pattern, RuleAction, TrunkRef},
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct Trunk {
    pub id: Uuid,
    pub name: String,
    pub short_code: String,
    pub max_channels: i32,
    pub enabled: bool,
}

impl From<&Trunk> for TrunkRef {
    fn from(t: &Trunk) -> Self {
        Self {
            id: t.id,
            enabled: t.enabled,
        }
    }
}

/// Como se lê um número nesta instalação.
#[derive(Debug, Clone)]
pub struct Numbering {
    pub country_code: String,
    pub national_len: usize,
    /// Resolvidos antes de qualquer regra.
    pub emergency_numbers: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SavedPlan {
    /// Por ordem: a primeira que casar vale.
    pub rules: Vec<DialRuleInput>,
    /// `0` = nunca gravado.
    pub version: i64,
    pub updated_at: Option<DateTime<Utc>>,
}

/// Uma regra gravada foi validada ao escrever; aqui só se volta a construir.
/// `None` quando já não se lê (um padrão antigo).
#[must_use]
pub fn readable(rule: &DialRuleInput) -> Option<DialRule> {
    Some(DialRule {
        pattern: Pattern::parse(&rule.pattern).ok()?,
        description: rule.description.clone(),
        action: RuleAction::parse(&rule.action).ok()?,
        trunk_id: rule.trunk_id,
        fallback_trunk_id: rule.fallback_trunk_id,
        record: rule.record && !rule.emergency,
        emergency: rule.emergency,
    })
}

/// Um tronco activo, como o servidor de media o precisa para se registar.
/// Sem `Debug`: leva um segredo (cifrado).
#[derive(Clone)]
pub struct GatewayRecord {
    pub id: Uuid,
    pub org_id: Uuid,
    pub host: String,
    pub port: i32,
    pub transport: String,
    pub srtp: String,
    pub register: bool,
    pub username: String,
    pub password_sealed: String,
}

/// Os troncos activos de TODAS as organizações, por organização e ordem.
#[async_trait]
pub trait GatewayDirectory: Send + Sync {
    async fn gateways(&self) -> Result<Vec<GatewayRecord>, DomainError>;
}

#[async_trait]
pub trait RoutingRepository: Send + Sync {
    /// Pela ordem de encaminhamento.
    async fn trunks(&self, org: Uuid) -> Result<Vec<Trunk>, DomainError>;
    async fn plan(&self, org: Uuid) -> Result<SavedPlan, DomainError>;
    /// Troca o plano inteiro, ou nada.
    async fn replace_plan(
        &self,
        org: Uuid,
        by: Uuid,
        rules: &[DialRule],
    ) -> Result<(), DomainError>;
    /// Todos os preços que o tronco já teve.
    async fn trunk_prices(&self, trunk: Uuid) -> Result<Vec<PricePoint>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_emergency_rule_is_never_recorded_and_an_old_pattern_is_not_read() {
        let mut rule = DialRuleInput {
            pattern: "112".into(),
            description: "Emergência".into(),
            action: "external".into(),
            trunk_id: None,
            fallback_trunk_id: None,
            record: true,
            emergency: true,
        };
        assert!(!readable(&rule).unwrap().record);
        rule.pattern = "?!".into();
        assert!(readable(&rule).is_none());
    }
}
