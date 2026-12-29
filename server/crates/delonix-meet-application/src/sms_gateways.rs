//! Casos de uso dos gateways de SMS de uma organização.

use crate::call_log::money_dto;
use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::sms_gateways::{
        gateway_name, token_prefix, DeviceActivity, Gateway, GatewayTokens, NewGateway,
        OperatorActivity, OperatorLink, SmsActivityRepository, SmsDevice, SmsGatewayRepository,
    },
};
use delonix_meet_facade::{
    sms_gateways::{
        CreateGatewayReq, CreatedGateway, DeviceInfo, GatewayInfo, OperatorInfo, PutRouteReq,
        RouteInfo, SmsChannel, SmsGateways, SmsOverview, SmsTotals,
    },
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct SmsGatewayService<R, T, A> {
    pub gateways: R,
    pub tokens: T,
    /// As operadoras, com o que esta instalação tem configurado.
    pub operators: Vec<OperatorLink>,
    pub audit: A,
}

fn gateway_dto(g: Gateway) -> GatewayInfo {
    GatewayInfo {
        id: g.id,
        name: g.name,
        prefix: g.prefix,
        created_at: g.created_at,
        last_seen_at: g.last_seen_at,
        online: g.online,
    }
}

fn device_dto(d: SmsDevice) -> DeviceInfo {
    DeviceInfo {
        id: d.id,
        gateway_id: d.gateway_id,
        gateway_name: d.gateway_name,
        device_key: d.device_key,
        vendor_id: d.vendor_id,
        product_id: d.product_id,
        manufacturer: d.manufacturer,
        product: d.product,
        serial: d.serial,
        kind: d.kind,
        transport: d.transport,
        port: d.port,
        capable: d.capable,
        reason: d.reason,
        operator_name: d.operator_name,
        signal_percent: d.signal_percent,
        last_seen_at: d.last_seen_at,
        online: d.online,
        selected: d.selected,
    }
}

fn device_channel(d: DeviceActivity) -> SmsChannel {
    let missing = |absent: bool| absent.then_some("not_reported_by_gateway");
    SmsChannel {
        kind: d.kind(),
        device_id: Some(d.id),
        name: d.name(),
        state: d.state(),
        gateway_name: Some(d.gateway_name),
        operator_name: d.operator_name,
        reason: d.reason,
        selected: d.selected,
        sent_today: d.sent_today,
        failed_today: d.failed_today,
        battery_percent: d.battery_percent,
        battery_reason: missing(d.battery_percent.is_none()),
        balance: d.balance.map(money_dto),
        balance_at: d.balance_at,
        balance_reason: missing(d.balance.is_none()),
    }
}

fn operator_channel(link: &OperatorLink, today: &[OperatorActivity]) -> SmsChannel {
    let mine = today.iter().find(|a| a.operator == link.operator);
    let (sent_today, failed_today) = mine.map_or((0, 0), |a| (a.sent, a.failed));
    let unlinked = "sem contrato SMPP configurado na plataforma";
    SmsChannel {
        kind: "operator_api",
        device_id: None,
        name: link.label.into(),
        gateway_name: None,
        operator_name: Some(link.label.into()),
        state: if link.configured {
            "active"
        } else {
            "not_configured"
        },
        reason: (!link.configured).then(|| unlinked.into()),
        selected: false,
        sent_today,
        failed_today,
        battery_percent: None,
        battery_reason: None,
        balance: None,
        balance_at: None,
        balance_reason: Some("not_reported_by_operator"),
    }
}

impl<R: SmsGatewayRepository, T, A: AuditSink> SmsGatewayService<R, T, A> {
    async fn record(&self, caller: &Caller, operation: &str, summary: String) {
        let org = caller.org_id().to_string();
        let entry = AuditEntry::new(caller.user_id().to_string(), operation, org.clone())
            .in_tenant(Some(org))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }

    async fn route_of(&self, org: Uuid) -> Result<RouteInfo, DomainError> {
        let operator = |o: &OperatorLink| OperatorInfo {
            operator: o.operator,
            label: o.label,
            prefixes: o.prefixes.clone(),
            configured: o.configured,
        };
        Ok(RouteInfo {
            device_id: self.gateways.route(org).await?,
            operators: self.operators.iter().map(operator).collect(),
        })
    }
}

impl<R, T, A> SmsGateways for SmsGatewayService<R, T, A>
where
    R: SmsGatewayRepository + SmsActivityRepository,
    T: GatewayTokens,
    A: AuditSink,
{
    async fn gateways(&self, caller: &Caller) -> Result<Vec<GatewayInfo>, DomainError> {
        let all = self.gateways.gateways(caller.org_id()).await?;
        Ok(all.into_iter().map(gateway_dto).collect())
    }

    async fn create(
        &self,
        caller: &Caller,
        req: CreateGatewayReq,
    ) -> Result<CreatedGateway, DomainError> {
        let token = self.tokens.new_token();
        let new = NewGateway {
            org_id: caller.org_id(),
            name: gateway_name(&req.name),
            prefix: token_prefix(&token.plain),
            token_hash: token.hash,
            created_by: caller.user_id(),
        };
        let id = self.gateways.create(&new).await?;
        self.record(caller, "sms.gateway.created", id.to_string())
            .await;
        Ok(CreatedGateway {
            id,
            name: new.name,
            prefix: new.prefix,
            token: token.plain,
        })
    }

    async fn revoke(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError> {
        if !self.gateways.revoke(caller.org_id(), id).await? {
            return Err(not_found());
        }
        self.record(caller, "sms.gateway.revoked", id.to_string())
            .await;
        Ok(())
    }

    async fn devices(&self, caller: &Caller) -> Result<Vec<DeviceInfo>, DomainError> {
        let all = self.gateways.devices(caller.org_id()).await?;
        Ok(all.into_iter().map(device_dto).collect())
    }

    async fn route(&self, caller: &Caller) -> Result<RouteInfo, DomainError> {
        self.route_of(caller.org_id()).await
    }

    async fn set_route(&self, caller: &Caller, req: PutRouteReq) -> Result<RouteInfo, DomainError> {
        let org = caller.org_id();
        if let Some(device) = req.device_id {
            // De outra organização é «não existe»: não se confirma que há.
            let candidate = self.gateways.candidate(org, device).await?;
            candidate.ok_or_else(not_found)?.ensure_capable()?;
        }
        let by = caller.user_id();
        self.gateways.set_route(org, req.device_id, by).await?;
        let target = req.device_id.map(|d| d.to_string());
        let target = target.unwrap_or_else(|| "nenhum".into());
        self.record(caller, "sms.route.updated", target).await;
        self.route_of(org).await
    }

    async fn overview(&self, caller: &Caller) -> Result<SmsOverview, DomainError> {
        let org = caller.org_id();
        let day_start = self.gateways.day_start().await?;
        let devices = self.gateways.by_device(org, day_start).await?;
        let today = self.gateways.by_operator(org, day_start).await?;
        let totals = self.gateways.totals(org, day_start).await?;
        let operators = self.operators.iter();
        let operators = operators.map(|link| operator_channel(link, &today));
        let channels = devices.into_iter().map(device_channel).chain(operators);
        Ok(SmsOverview {
            day_start,
            channels: channels.collect(),
            totals: SmsTotals {
                sent_today: totals.sent_today,
                failed_today: totals.failed_today,
                queued: totals.queued,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use delonix_meet_domain::telephony::{
        money::{Currency, Money},
        sms_gateways::{Candidate, GatewayToken, Totals},
    };
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const PHONE: Uuid = Uuid::from_u128(0x10);
    const DEAF: Uuid = Uuid::from_u128(0x11);

    #[derive(Default)]
    struct Desk {
        created: Mutex<Vec<NewGateway>>,
        route: Mutex<Option<Uuid>>,
    }

    #[async_trait::async_trait]
    impl SmsGatewayRepository for &Desk {
        async fn gateways(&self, _: Uuid) -> Result<Vec<Gateway>, DomainError> {
            Ok(Vec::new())
        }
        async fn create(&self, new: &NewGateway) -> Result<Uuid, DomainError> {
            self.created.lock().unwrap().push(NewGateway {
                name: new.name.clone(),
                prefix: new.prefix.clone(),
                token_hash: new.token_hash.clone(),
                ..*new
            });
            Ok(Uuid::from_u128(0x99))
        }
        async fn revoke(&self, org: Uuid, _: Uuid) -> Result<bool, DomainError> {
            Ok(org == ORG)
        }
        async fn devices(&self, _: Uuid) -> Result<Vec<SmsDevice>, DomainError> {
            Ok(Vec::new())
        }
        async fn route(&self, _: Uuid) -> Result<Option<Uuid>, DomainError> {
            Ok(*self.route.lock().unwrap())
        }
        async fn candidate(
            &self,
            org: Uuid,
            device: Uuid,
        ) -> Result<Option<Candidate>, DomainError> {
            Ok((org == ORG).then(|| Candidate {
                capable: device == PHONE,
                reason: None,
            }))
        }
        async fn set_route(
            &self,
            _: Uuid,
            device: Option<Uuid>,
            _: Uuid,
        ) -> Result<(), DomainError> {
            *self.route.lock().unwrap() = device;
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl SmsActivityRepository for &Desk {
        async fn day_start(&self) -> Result<DateTime<Utc>, DomainError> {
            Ok(DateTime::UNIX_EPOCH)
        }
        async fn by_device(
            &self,
            _: Uuid,
            _: DateTime<Utc>,
        ) -> Result<Vec<DeviceActivity>, DomainError> {
            let device = |kind: &str, balance| DeviceActivity {
                id: PHONE,
                gateway_name: "Balcão".into(),
                manufacturer: None,
                product: None,
                kind: kind.into(),
                capable: true,
                reason: None,
                operator_name: None,
                online: false,
                selected: true,
                battery_percent: None,
                balance_at: None,
                sent_today: 2,
                failed_today: 0,
                balance,
            };
            let kwanzas = Money::new(21_400_000, Currency::parse("AOA").unwrap());
            Ok(vec![
                device("android_adb", Some(kwanzas)),
                device("modem", None),
            ])
        }
        async fn by_operator(
            &self,
            _: Uuid,
            _: DateTime<Utc>,
        ) -> Result<Vec<OperatorActivity>, DomainError> {
            Ok(vec![OperatorActivity {
                operator: "unitel".into(),
                sent: 7,
                failed: 1,
            }])
        }
        async fn totals(&self, _: Uuid, _: DateTime<Utc>) -> Result<Totals, DomainError> {
            Ok(Totals {
                sent_today: 9,
                failed_today: 1,
                queued: 3,
            })
        }
    }

    struct Fixed;

    impl GatewayTokens for Fixed {
        fn new_token(&self) -> GatewayToken {
            GatewayToken {
                plain: "dlxg_0123456789abcdef".into(),
                hash: "resumo".into(),
            }
        }
    }

    fn service(desk: &Desk) -> SmsGatewayService<&Desk, Fixed, RecordingAuditSink> {
        let link = |operator, label, configured| OperatorLink {
            operator,
            label,
            prefixes: vec!["92"],
            configured,
        };
        SmsGatewayService {
            gateways: desk,
            tokens: Fixed,
            operators: vec![
                link("unitel", "Unitel", true),
                link("africell", "Africell", false),
            ],
            audit: RecordingAuditSink::default(),
        }
    }

    fn admin(org: Uuid) -> Caller {
        Caller::verified(Uuid::from_u128(7), org)
    }

    #[tokio::test]
    async fn the_token_is_shown_once_and_only_its_hash_is_kept() {
        let desk = Desk::default();
        let svc = service(&desk);
        let name = String::new();
        let made = svc.create(&admin(ORG), CreateGatewayReq { name }).await;
        assert_eq!(made.ok().unwrap().token, "dlxg_0123456789abcdef");
        let created = desk.created.lock().unwrap();
        let kept = format!("{created:?}{:?}", svc.audit.entries());
        assert!(!kept.contains("dlxg_0123456789abcdef"));
        assert!(kept.contains("Gateway USB") && kept.contains("resumo"));
    }

    #[tokio::test]
    async fn only_a_capable_device_of_this_org_becomes_the_route() {
        let desk = Desk::default();
        let svc = service(&desk);
        let pick = |device_id| PutRouteReq { device_id };
        assert!(svc.set_route(&admin(ORG), pick(Some(DEAF))).await.is_err());
        let stranger = admin(Uuid::from_u128(66));
        assert!(svc.set_route(&stranger, pick(Some(PHONE))).await.is_err());
        assert_eq!(*desk.route.lock().unwrap(), None);
        let chosen = svc.set_route(&admin(ORG), pick(Some(PHONE))).await;
        assert_eq!(chosen.ok().unwrap().device_id, Some(PHONE));
        let none = svc.set_route(&admin(ORG), pick(None)).await;
        assert_eq!(none.ok().unwrap().device_id, None);
    }

    #[tokio::test]
    async fn another_orgs_gateway_is_not_revoked() {
        let desk = Desk::default();
        let svc = service(&desk);
        let id = Uuid::from_u128(0x99);
        assert!(svc.revoke(&admin(Uuid::from_u128(66)), id).await.is_err());
        assert!(svc.audit.entries().is_empty());
        assert!(svc.revoke(&admin(ORG), id).await.is_ok());
    }

    #[tokio::test]
    async fn the_overview_estimates_nothing() {
        let desk = Desk::default();
        let seen = service(&desk).overview(&admin(ORG)).await;
        let channels = seen.ok().unwrap().channels;
        let states: Vec<_> = channels.iter().map(|c| (c.kind, c.state)).collect();
        assert_eq!(
            states,
            [
                ("phone_gateway", "offline"),
                ("usb_modem", "offline"),
                ("operator_api", "active"),
                ("operator_api", "not_configured"),
            ]
        );
        assert_eq!(channels[0].balance.as_ref().unwrap().amount, "2140.0000");
        assert_eq!(channels[1].balance_reason, Some("not_reported_by_gateway"));
        assert_eq!((channels[2].sent_today, channels[2].failed_today), (7, 1));
        assert_eq!(channels[3].sent_today, 0);
    }
}
