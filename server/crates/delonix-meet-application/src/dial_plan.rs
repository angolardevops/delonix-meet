//! Casos de uso do plano de marcação, e a resolução de um número que o
//! servidor de media e os ramais também usam.

use crate::call_log::money_dto;
use chrono::Utc;
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    cost::price_at,
    dial_plan::{
        resolve, validate_plan, DialRule, DialRuleInput, Resolution, ResolutionOutcome, TrunkRef,
    },
    money::Money,
    number::{parse_dialed, DialedNumber},
    routing::{readable, Numbering, RoutingRepository, SavedPlan, Trunk},
};
use delonix_meet_facade::{
    dial_plan::{
        DialPlan, DialPlans, DialRuleDto, MatchedRule, PutDialPlanReq, TestNumberResp, TrunkSummary,
    },
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct ResolvedNumber {
    pub dialed: DialedNumber,
    pub resolution: Resolution,
    /// A regra que decidiu.
    pub rule: Option<DialRule>,
    /// Os troncos de `resolution.legs`, pela mesma ordem.
    pub trunks: Vec<Trunk>,
    /// Em vigor agora no primeiro tronco.
    pub price_per_min: Option<Money>,
}

/// O que aconteceria a `number`, sem ligar.
pub async fn resolve_number(
    routing: &impl RoutingRepository,
    numbering: &Numbering,
    org: Uuid,
    number: &str,
) -> Result<ResolvedNumber, DomainError> {
    let dialed = parse_dialed(number, &numbering.country_code, numbering.national_len)?;
    let trunks = routing.trunks(org).await?;
    let saved = routing.plan(org).await?;
    let mut rules = Vec::with_capacity(saved.rules.len());
    for rule in &saved.rules {
        match readable(rule) {
            Some(rule) => rules.push(rule),
            // As restantes continuam a valer, e a emergência não depende dela.
            None => {
                tracing::error!(%org, pattern = %rule.pattern, "regra do plano ilegível — saltada")
            }
        }
    }
    let order: Vec<TrunkRef> = trunks.iter().map(Into::into).collect();
    let resolution = resolve(&rules, &dialed.digits, &numbering.emergency_numbers, &order);
    let price_per_min = match resolution.legs.first() {
        Some(first) => {
            let prices = routing.trunk_prices(*first).await?;
            price_at(&prices, Utc::now()).map(|p| p.price_per_min)
        }
        None => None,
    };
    let legs = resolution.legs.iter();
    let trunks = legs.filter_map(|id| trunks.iter().find(|t| t.id == *id).cloned());
    Ok(ResolvedNumber {
        dialed,
        trunks: trunks.collect(),
        rule: resolution.rule_position.and_then(|p| rules.get(p).cloned()),
        resolution,
        price_per_min,
    })
}

pub struct DialPlanService<R, A> {
    pub routing: R,
    pub numbering: Numbering,
    pub audit: A,
}

fn rule_dto(r: DialRuleInput) -> DialRuleDto {
    DialRuleDto {
        pattern: r.pattern,
        description: r.description,
        action: r.action,
        trunk_id: r.trunk_id,
        fallback_trunk_id: r.fallback_trunk_id,
        record: r.record,
        emergency: r.emergency,
    }
}

fn rule_input(r: DialRuleDto) -> DialRuleInput {
    DialRuleInput {
        pattern: r.pattern,
        description: r.description,
        action: r.action,
        trunk_id: r.trunk_id,
        fallback_trunk_id: r.fallback_trunk_id,
        record: r.record,
        emergency: r.emergency,
    }
}

fn trunk_summary(t: Trunk) -> TrunkSummary {
    TrunkSummary {
        id: t.id,
        name: t.name,
        short_code: t.short_code,
    }
}

/// O plano numa linha, para a auditoria.
fn in_one_line(rules: &[DialRuleInput]) -> String {
    let rule = |r: &DialRuleInput| {
        let recorded = if r.record { "+rec" } else { "" };
        let emergency = if r.emergency { "+emerg" } else { "" };
        format!("{}→{}{recorded}{emergency}", r.pattern, r.action)
    };
    rules.iter().map(rule).collect::<Vec<_>>().join(" | ")
}

fn outcome_name(outcome: ResolutionOutcome) -> &'static str {
    match outcome {
        ResolutionOutcome::Route => "route",
        ResolutionOutcome::Internal => "internal",
        ResolutionOutcome::Blocked => "blocked",
        ResolutionOutcome::NoMatch => "no_match",
        ResolutionOutcome::NoAvailableTrunk => "no_available_trunk",
    }
}

impl<R, A> DialPlanService<R, A> {
    fn plan_dto(&self, plan: SavedPlan) -> DialPlan {
        DialPlan {
            rules: plan.rules.into_iter().map(rule_dto).collect(),
            emergency_numbers: self.numbering.emergency_numbers.clone(),
            version: plan.version,
            updated_at: plan.updated_at,
        }
    }
}

impl<R: RoutingRepository, A: AuditSink> DialPlans for DialPlanService<R, A> {
    async fn get(&self, caller: &Caller) -> Result<DialPlan, DomainError> {
        let plan = self.routing.plan(caller.org_id()).await?;
        Ok(self.plan_dto(plan))
    }

    async fn put(&self, caller: &Caller, req: PutDialPlanReq) -> Result<DialPlan, DomainError> {
        let org = caller.org_id();
        let trunks = self.routing.trunks(org).await?;
        let trunks: Vec<Uuid> = trunks.iter().map(|t| t.id).collect();
        let wanted: Vec<DialRuleInput> = req.rules.into_iter().map(rule_input).collect();
        let valid = validate_plan(&wanted, &trunks, &self.numbering.emergency_numbers)?;
        let before = self.routing.plan(org).await?;
        let replaced = self.routing.replace_plan(org, caller.user_id(), &valid);
        replaced.await?;
        let after = self.routing.plan(org).await?;
        let summary = format!(
            "v{}→v{} antes: [{}] depois: [{}]",
            before.version,
            after.version,
            in_one_line(&before.rules),
            in_one_line(&after.rules)
        );
        let actor = caller.user_id().to_string();
        let entry = AuditEntry::new(actor, "telephony.dial_plan.updated", org.to_string())
            .in_tenant(Some(org.to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
        Ok(self.plan_dto(after))
    }

    async fn test(&self, caller: &Caller, number: String) -> Result<TestNumberResp, DomainError> {
        let org = caller.org_id();
        let found = resolve_number(&self.routing, &self.numbering, org, &number).await?;
        let price_reason = match (found.resolution.outcome, found.price_per_min) {
            (ResolutionOutcome::Route, Some(_)) => None,
            (ResolutionOutcome::Route, None) => Some("no_price_in_force".into()),
            _ => Some("not_external".into()),
        };
        let matched = found.resolution.rule_position.zip(found.rule);
        let mut trunks = found.trunks.into_iter().map(trunk_summary);
        Ok(TestNumberResp {
            dialed: found.dialed.digits,
            e164: found.dialed.e164,
            outcome: outcome_name(found.resolution.outcome).into(),
            matched_rule: matched.map(|(position, rule)| MatchedRule {
                position,
                pattern: rule.pattern.as_str().into(),
                description: rule.description,
            }),
            action: found.resolution.action.map(|a| a.as_str().into()),
            trunk: trunks.next(),
            fallbacks: trunks.collect(),
            recorded: found.resolution.record,
            emergency: found.resolution.emergency,
            overridden_rule_position: found.resolution.overridden_rule_position,
            estimated_price_per_min: found.price_per_min.map(money_dto),
            price_reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::telephony::cost::PricePoint;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const MAIN: Uuid = Uuid::from_u128(1);
    const SPARE: Uuid = Uuid::from_u128(2);

    #[derive(Default)]
    struct Switchboard(Mutex<SavedPlan>);

    #[async_trait::async_trait]
    impl RoutingRepository for &Switchboard {
        async fn trunks(&self, _: Uuid) -> Result<Vec<Trunk>, DomainError> {
            let trunk = |id, name: &str| Trunk {
                id,
                name: name.into(),
                short_code: name.into(),
                max_channels: 2,
                enabled: true,
            };
            Ok(vec![trunk(MAIN, "UNI"), trunk(SPARE, "AFR")])
        }
        async fn plan(&self, _: Uuid) -> Result<SavedPlan, DomainError> {
            Ok(self.0.lock().unwrap().clone())
        }
        async fn replace_plan(
            &self,
            _: Uuid,
            _: Uuid,
            rules: &[DialRule],
        ) -> Result<(), DomainError> {
            let mut plan = self.0.lock().unwrap();
            plan.version += 1;
            let saved = rules.iter().map(|r| DialRuleInput {
                pattern: r.pattern.as_str().into(),
                description: r.description.clone(),
                action: r.action.as_str().into(),
                trunk_id: r.trunk_id,
                fallback_trunk_id: r.fallback_trunk_id,
                record: r.record,
                emergency: r.emergency,
            });
            plan.rules = saved.collect();
            Ok(())
        }
        async fn trunk_prices(&self, _: Uuid) -> Result<Vec<PricePoint>, DomainError> {
            Ok(vec![])
        }
    }

    fn service(board: &Switchboard) -> DialPlanService<&Switchboard, RecordingAuditSink> {
        DialPlanService {
            routing: board,
            numbering: Numbering {
                country_code: "244".into(),
                national_len: 9,
                emergency_numbers: vec!["112".into()],
            },
            audit: RecordingAuditSink::default(),
        }
    }

    fn admin() -> Caller {
        Caller::verified(Uuid::from_u128(7), Uuid::from_u128(8))
    }

    fn mobile() -> DialRuleDto {
        DialRuleDto {
            pattern: "9XXXXXXXX".into(),
            description: "Móvel".into(),
            action: "external".into(),
            trunk_id: Some(MAIN),
            fallback_trunk_id: Some(SPARE),
            record: true,
            emergency: false,
        }
    }

    #[tokio::test]
    async fn a_saved_plan_decides_the_trunk_and_leaves_a_trail() {
        let board = Switchboard::default();
        let svc = service(&board);
        let req = PutDialPlanReq {
            rules: vec![mobile()],
        };
        assert_eq!(svc.put(&admin(), req).await.unwrap().version, 1);
        let trail = svc.audit.entries();
        assert_eq!(trail.len(), 1);
        assert_eq!(trail[0].operation, "telephony.dial_plan.updated");

        let found = svc.test(&admin(), "923447108".into()).await.unwrap();
        assert_eq!(found.outcome, "route");
        assert_eq!(found.trunk.unwrap().id, MAIN);
        assert_eq!(found.fallbacks[0].id, SPARE);
        assert_eq!(found.matched_rule.unwrap().position, 0);
        assert_eq!(found.price_reason.as_deref(), Some("no_price_in_force"));
    }

    #[tokio::test]
    async fn a_plan_with_a_foreign_trunk_changes_nothing() {
        let board = Switchboard::default();
        let svc = service(&board);
        let mut rule = mobile();
        rule.trunk_id = Some(Uuid::from_u128(99));
        let req = PutDialPlanReq { rules: vec![rule] };
        let refused = svc.put(&admin(), req).await.err().unwrap();
        assert_eq!(refused.code, "telephony.unknown_trunk");
        assert_eq!(board.0.lock().unwrap().version, 0);
        assert!(svc.audit.entries().is_empty());
    }

    #[tokio::test]
    async fn an_unreadable_rule_does_not_stop_the_others_nor_emergencies() {
        let board = Switchboard::default();
        let mut old = rule_input(mobile());
        old.pattern = "?!".into();
        board.0.lock().unwrap().rules = vec![old, rule_input(mobile())];
        let svc = service(&board);
        let mobile = svc.test(&admin(), "923447108".into()).await.unwrap();
        assert_eq!(mobile.outcome, "route");
        let emergency = svc.test(&admin(), "112".into()).await.unwrap();
        assert!(emergency.emergency && !emergency.recorded);
        assert_eq!(emergency.outcome, "route");
    }

    #[test]
    fn outcome_names_are_the_domain_ones() {
        use ResolutionOutcome::{Blocked, Internal, NoAvailableTrunk, NoMatch, Route};
        for outcome in [Route, Internal, Blocked, NoMatch, NoAvailableTrunk] {
            let name = serde_json::to_value(outcome).unwrap();
            assert_eq!(name, outcome_name(outcome));
        }
    }
}
