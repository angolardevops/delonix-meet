//! Casos de uso das operadoras de uma organização.

use crate::{call_log::money_dto, telephony_pricing::parse_price};
use chrono::Utc;
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::{
        cost::{asr, price_at, trunk_health, RegistrationState, TrunkState},
        ports::gateway_name,
        pricing::NewPrice,
        trunk as rules,
        trunk_config::{
            Cursor, NewTrunk, TrunkChange, TrunkConfig, TrunkRepository, TrunkSurroundings,
        },
    },
};
use delonix_meet_facade::{
    telephony_trunk::{
        CreateTrunkReq, TelephonyTrunks, Trunk, TrunkPage, TrunkStatus, UpdateTrunkReq,
    },
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink, IdGenerator};
use uuid::Uuid;

const DEFAULT_WINDOW_HOURS: i32 = 24;
/// Um ecrã inteiro: mais do que o tecto de troncos de uma organização.
const ALL: i64 = 100;

pub struct TelephonyTrunkService<R, W, I, A> {
    pub trunks: R,
    pub world: W,
    pub ids: I,
    pub audit: A,
}

fn window(hours: Option<i64>) -> Result<i32, DomainError> {
    let asked = hours.unwrap_or(i64::from(DEFAULT_WINDOW_HOURS));
    let hours = i32::try_from(asked).ok().filter(|h| (1..=720).contains(h));
    hours.ok_or_else(|| {
        DomainError::invalid("telephony.invalid_window", "asr_window_hours entre 1 e 720")
    })
}

fn state_name(state: TrunkState) -> &'static str {
    match state {
        TrunkState::Up => "up",
        TrunkState::Degraded => "degraded",
        TrunkState::Down => "down",
        TrunkState::Unknown => "unknown",
    }
}

fn registration_name(state: RegistrationState) -> &'static str {
    match state {
        RegistrationState::Registered => "registered",
        RegistrationState::Trying => "trying",
        RegistrationState::Failed => "failed",
        RegistrationState::NotRequired => "not_required",
        RegistrationState::Unknown => "unknown",
    }
}

fn joined(ids: &[Uuid]) -> String {
    let ids: Vec<String> = ids.iter().map(Uuid::to_string).collect();
    ids.join(",")
}

impl<R: TrunkRepository, W: TrunkSurroundings, I, A> TelephonyTrunkService<R, W, I, A> {
    async fn measured(
        &self,
        org: Uuid,
        configs: Vec<TrunkConfig>,
        hours: i32,
    ) -> Result<Vec<Trunk>, DomainError> {
        let ids: Vec<Uuid> = configs.iter().map(|c| c.id).collect();
        let sip = self.world.measure(&ids).await;
        let counts = self.trunks.outbound_counts(org, hours).await?;
        let prices = self.trunks.prices(org).await?;
        // O papel deriva da ordem de TODOS os nacionais, e não só da página.
        let national = self.trunks.national_order(org).await?;
        let now = Utc::now();
        let measured_at = sip.snapshot.as_ref().map_or(now, |s| s.measured_at);
        let trunk = |c: TrunkConfig| {
            let gateway = gateway_name(c.id);
            let known = sip.snapshot.as_ref();
            let known = known.filter(|_| sip.unknown_because.is_none());
            let line = known.and_then(|s| s.gateways.iter().find(|g| g.name == gateway));
            let calls = counts.get(&c.id).copied().unwrap_or_default();
            let health = trunk_health(
                c.enabled,
                line.map(|g| g.registration),
                line.and_then(|g| g.up),
                calls.attempts,
                calls.answered,
            );
            // Quando se sabe porque não há medida, essa razão chega.
            let vague = ["sip_status_unavailable", "no_measurement"];
            let because = sip.unknown_because.filter(|_| c.enabled);
            let reasons = health.reasons.into_iter();
            let reasons =
                reasons.filter(|why| sip.unknown_because.is_none() || !vague.contains(why));
            let rank = national.iter().position(|id| *id == c.id).unwrap_or(0);
            let (role, reserve_rank) = rules::role(&c.scope, rank);
            let price = prices.get(&c.id).and_then(|p| price_at(p, now));
            Trunk {
                gateway_name: gateway,
                status: TrunkStatus {
                    state: state_name(health.state).into(),
                    reasons: because.into_iter().chain(reasons).map(Into::into).collect(),
                    registration: line.map(|g| registration_name(g.registration).into()),
                    channels_in_use: line.and_then(|g| g.channels_in_use),
                    channels_max: c.max_channels,
                    asr: asr(calls.attempts, calls.answered),
                    asr_attempts: calls.attempts,
                    asr_answered: calls.answered,
                    asr_window_hours: hours.into(),
                    asr_reason: (calls.attempts == 0).then(|| "no_calls_in_window".into()),
                    measured_at,
                },
                role: role.into(),
                reserve_rank,
                current_price_per_min: price.map(|p| money_dto(p.price_per_min)),
                id: c.id,
                name: c.name,
                short_code: c.short_code,
                scope: c.scope,
                host: c.host,
                port: c.port,
                transport: c.transport,
                srtp: c.srtp,
                register: c.register,
                username: c.username,
                password_configured: c.password_configured,
                prefixes: c.prefixes,
                max_channels: c.max_channels,
                position: c.position,
                enabled: c.enabled,
                created_at: c.created_at,
                updated_at: c.updated_at,
            }
        };
        Ok(configs.into_iter().map(trunk).collect())
    }

    async fn one(&self, org: Uuid, id: Uuid, hours: i32) -> Result<Trunk, DomainError> {
        let found = self.trunks.get(org, id).await?.ok_or_else(not_found)?;
        let mut measured = self.measured(org, vec![found], hours).await?;
        measured.pop().ok_or_else(not_found)
    }

    /// Todos (até [`ALL`]) com estado medido.
    pub async fn all(&self, org: Uuid) -> Result<Vec<Trunk>, DomainError> {
        let configs = self.trunks.page(org, None, ALL).await?;
        self.measured(org, configs, DEFAULT_WINDOW_HOURS).await
    }
}

impl<R, W, I, A: AuditSink> TelephonyTrunkService<R, W, I, A> {
    async fn record(&self, caller: &Caller, operation: &str, object: Uuid, summary: String) {
        let actor = caller.user_id().to_string();
        let entry = AuditEntry::new(actor, operation, object.to_string())
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

/// Um texto opcional, validado se veio.
fn checked<T: Into<String>>(
    value: Option<&String>,
    rule: impl Fn(&str) -> Result<T, DomainError>,
) -> Result<Option<String>, DomainError> {
    let value = value.map(|v| rule(v)).transpose()?;
    Ok(value.map(Into::into))
}

impl<R, W, I, A> TelephonyTrunks for TelephonyTrunkService<R, W, I, A>
where
    R: TrunkRepository,
    W: TrunkSurroundings,
    I: IdGenerator,
    A: AuditSink,
{
    async fn list(
        &self,
        caller: &Caller,
        page: PageRequest,
        window_hours: Option<i64>,
    ) -> Result<TrunkPage, DomainError> {
        let hours = window(window_hours)?;
        let size = page.size();
        let after: Option<Cursor> = page.cursor()?;
        let limit = i64::from(size) + 1;
        let org = caller.org_id();
        let rows = self.trunks.page(org, after.as_ref(), limit).await?;
        let page = Page::from_overfetch(rows, size, |t: &TrunkConfig| Cursor {
            position: t.position,
            id: t.id,
        });
        Ok(TrunkPage {
            items: self.measured(org, page.items, hours).await?,
            next_page_token: page.next_page_token,
        })
    }

    async fn get(
        &self,
        caller: &Caller,
        id: Uuid,
        window_hours: Option<i64>,
    ) -> Result<Trunk, DomainError> {
        let hours = window(window_hours)?;
        self.one(caller.org_id(), id, hours).await
    }

    async fn create(&self, caller: &Caller, req: CreateTrunkReq) -> Result<Trunk, DomainError> {
        let org_id = caller.org_id();
        let transport = rules::validate_transport(&req.transport)?;
        let srtp = rules::validate_srtp(&req.srtp)?;
        let id = Uuid::from_bytes(self.ids.new_id().0);
        let mut new = NewTrunk {
            id,
            org_id,
            name: rules::validate_name(&req.name)?,
            short_code: rules::validate_short_code(&req.short_code)?,
            scope: rules::validate_scope(&req.scope)?.into(),
            host: rules::validate_host(&req.host)?,
            port: rules::validate_port(req.port)?,
            transport: transport.into(),
            srtp: srtp.into(),
            register: req.register,
            username: req.username.trim().into(),
            password_sealed: String::new(),
            prefixes: rules::validate_prefixes(&req.prefixes)?,
            max_channels: rules::validate_max_channels(req.max_channels)?,
            enabled: req.enabled,
            created_by: caller.user_id(),
        };
        rules::validate_security(transport, srtp)?;
        rules::validate_credentials(&req.username, req.password.as_deref())?;
        let price = req.price_per_min.as_ref().map(parse_price).transpose()?;
        self.world.check_host(&new.host, new.port).await?;
        if let Some(password) = req.password.as_deref().filter(|p| !p.is_empty()) {
            new.password_sealed = self.world.seal_password(id, password)?;
        }
        let price = price.map(|price_per_min| NewPrice {
            id: Uuid::from_bytes(self.ids.new_id().0),
            org_id,
            trunk_id: id,
            price_per_min,
            valid_from: Utc::now(),
            created_by: caller.user_id(),
        });
        self.trunks.create(&new, price.as_ref()).await?;
        let summary = format!(
            "{id} name={} host={}:{} transport={transport} srtp={srtp} max_channels={}",
            new.name, new.host, new.port, new.max_channels
        );
        self.record(caller, "telephony.trunk.created", id, summary)
            .await;
        self.world.refresh(id);
        self.one(org_id, id, DEFAULT_WINDOW_HOURS).await
    }

    async fn update(
        &self,
        caller: &Caller,
        id: Uuid,
        req: UpdateTrunkReq,
    ) -> Result<Trunk, DomainError> {
        let org = caller.org_id();
        let now = self.trunks.get(org, id).await?.ok_or_else(not_found)?;
        // Valida TUDO antes de escrever.
        let mut change = TrunkChange {
            name: checked(req.name.as_ref(), rules::validate_name)?,
            short_code: checked(req.short_code.as_ref(), rules::validate_short_code)?,
            scope: checked(req.scope.as_ref(), rules::validate_scope)?,
            host: checked(req.host.as_ref(), rules::validate_host)?,
            port: req.port.map(rules::validate_port).transpose()?,
            transport: checked(req.transport.as_ref(), rules::validate_transport)?,
            srtp: checked(req.srtp.as_ref(), rules::validate_srtp)?,
            register: req.register,
            username: req.username.as_ref().map(|u| u.trim().into()),
            password_sealed: None,
            prefixes: req
                .prefixes
                .as_deref()
                .map(rules::validate_prefixes)
                .transpose()?,
            max_channels: req
                .max_channels
                .map(rules::validate_max_channels)
                .transpose()?,
            enabled: req.enabled,
        };
        rules::validate_security(
            change.transport.as_ref().unwrap_or(&now.transport),
            change.srtp.as_ref().unwrap_or(&now.srtp),
        )?;
        let username = req.username.as_deref().unwrap_or("");
        rules::validate_credentials(username, req.password.as_deref())?;
        if change.host.is_some() || change.port.is_some() {
            let host = change.host.as_ref().unwrap_or(&now.host);
            let port = change.port.unwrap_or(now.port);
            self.world.check_host(host, port).await?;
        }
        change.password_sealed = match req.password.as_deref() {
            None => None,
            Some("") => Some(String::new()),
            Some(password) => Some(self.world.seal_password(id, password)?),
        };
        self.trunks.change(org, id, &change).await?;
        let diff = change.against(&now);
        let summary = format!("{id} {}", diff.in_words());
        self.record(caller, "telephony.trunk.updated", id, summary)
            .await;
        if diff.touches_connection() {
            self.world.refresh(id);
        }
        self.one(org, id, DEFAULT_WINDOW_HOURS).await
    }

    async fn delete(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError> {
        if !self.trunks.delete(caller.org_id(), id).await? {
            return Err(not_found());
        }
        self.record(caller, "telephony.trunk.deleted", id, id.to_string())
            .await;
        self.world.refresh(id);
        Ok(())
    }

    async fn reorder(&self, caller: &Caller, order: Vec<Uuid>) -> Result<TrunkPage, DomainError> {
        let org = caller.org_id();
        let before = self.trunks.reorder(org, &order).await?;
        let summary = format!("antes: {} → depois: {}", joined(&before), joined(&order));
        self.record(caller, "telephony.trunk_order.updated", org, summary)
            .await;
        Ok(TrunkPage {
            items: self.all(org).await?,
            next_page_token: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::telephony::{
        cost::PricePoint,
        trunk_config::{CallCounts, Measured},
    };
    use seiva_core::testing::{RecordingAuditSink, SequenceIdGenerator};
    use std::{collections::HashMap, sync::Mutex};

    const ORG: Uuid = Uuid::from_u128(1);

    #[derive(Default)]
    struct Rack {
        trunks: Mutex<Vec<TrunkConfig>>,
        refreshed: Mutex<Vec<Uuid>>,
    }

    #[async_trait::async_trait]
    impl TrunkRepository for &Rack {
        async fn page(
            &self,
            _: Uuid,
            _: Option<&Cursor>,
            _: i64,
        ) -> Result<Vec<TrunkConfig>, DomainError> {
            Ok(self.trunks.lock().unwrap().clone())
        }
        async fn get(&self, org: Uuid, id: Uuid) -> Result<Option<TrunkConfig>, DomainError> {
            let all = self.trunks.lock().unwrap();
            Ok(all.iter().find(|t| org == ORG && t.id == id).cloned())
        }
        async fn create(&self, new: &NewTrunk, _: Option<&NewPrice>) -> Result<(), DomainError> {
            self.trunks.lock().unwrap().push(TrunkConfig {
                id: new.id,
                name: new.name.clone(),
                short_code: new.short_code.clone(),
                scope: new.scope.clone(),
                host: new.host.clone(),
                port: new.port,
                transport: new.transport.clone(),
                srtp: new.srtp.clone(),
                register: new.register,
                username: new.username.clone(),
                password_configured: !new.password_sealed.is_empty(),
                prefixes: new.prefixes.clone(),
                max_channels: new.max_channels,
                position: 0,
                enabled: new.enabled,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            });
            Ok(())
        }
        async fn change(&self, _: Uuid, _: Uuid, _: &TrunkChange) -> Result<(), DomainError> {
            Ok(())
        }
        async fn delete(&self, org: Uuid, id: Uuid) -> Result<bool, DomainError> {
            let mut all = self.trunks.lock().unwrap();
            let before = all.len();
            all.retain(|t| org != ORG || t.id != id);
            Ok(all.len() < before)
        }
        async fn reorder(&self, _: Uuid, order: &[Uuid]) -> Result<Vec<Uuid>, DomainError> {
            Ok(order.to_vec())
        }
        async fn national_order(&self, _: Uuid) -> Result<Vec<Uuid>, DomainError> {
            Ok(vec![])
        }
        async fn outbound_counts(
            &self,
            _: Uuid,
            _: i32,
        ) -> Result<HashMap<Uuid, CallCounts>, DomainError> {
            Ok(HashMap::new())
        }
        async fn prices(&self, _: Uuid) -> Result<HashMap<Uuid, Vec<PricePoint>>, DomainError> {
            Ok(HashMap::new())
        }
    }

    #[async_trait::async_trait]
    impl TrunkSurroundings for &Rack {
        async fn check_host(&self, host: &str, _: i32) -> Result<(), DomainError> {
            match host {
                "10.0.0.1" => Err(DomainError::invalid("telephony.trunk_host_refused", host)),
                _ => Ok(()),
            }
        }
        fn seal_password(&self, _: Uuid, plain: &str) -> Result<String, DomainError> {
            Ok(format!("sealed:{plain}"))
        }
        async fn measure(&self, _: &[Uuid]) -> Measured {
            Measured {
                snapshot: None,
                unknown_because: Some("sip_not_configured"),
            }
        }
        fn refresh(&self, trunk: Uuid) {
            self.refreshed.lock().unwrap().push(trunk);
        }
    }

    type Tested<'a> =
        TelephonyTrunkService<&'a Rack, &'a Rack, SequenceIdGenerator, RecordingAuditSink>;

    fn service(rack: &Rack) -> Tested<'_> {
        TelephonyTrunkService {
            trunks: rack,
            world: rack,
            ids: SequenceIdGenerator::default(),
            audit: RecordingAuditSink::default(),
        }
    }

    fn admin(org: Uuid) -> Caller {
        Caller::verified(Uuid::from_u128(7), org)
    }

    fn request(host: &str) -> CreateTrunkReq {
        serde_json::from_value(serde_json::json!({
            "name": "Unitel", "short_code": "UNI", "host": host,
            "username": "delonix", "password": "muito-secreta", "max_channels": 10,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_new_trunk_says_why_it_was_not_measured_and_keeps_its_password() {
        let rack = Rack::default();
        let svc = service(&rack);
        let made = svc.create(&admin(ORG), request("sip.example")).await;
        let made = made.unwrap();
        assert!(made.password_configured);
        assert_eq!(made.status.reasons, ["sip_not_configured"]);
        assert_eq!(*rack.refreshed.lock().unwrap(), [made.id]);
        let trail = format!("{:?}", svc.audit.entries());
        assert!(!trail.contains("secreta"));
    }

    #[tokio::test]
    async fn an_internal_host_is_refused_before_anything_is_written() {
        let rack = Rack::default();
        let svc = service(&rack);
        let refused = svc.create(&admin(ORG), request("10.0.0.1")).await;
        assert_eq!(refused.unwrap_err().code, "telephony.trunk_host_refused");
        assert!(rack.trunks.lock().unwrap().is_empty());
        let made = svc.create(&admin(ORG), request("sip.example")).await;
        let move_inside = UpdateTrunkReq {
            host: Some("10.0.0.1".into()),
            ..UpdateTrunkReq::default()
        };
        let id = made.unwrap().id;
        assert!(svc.update(&admin(ORG), id, move_inside).await.is_err());
    }

    #[tokio::test]
    async fn only_connection_changes_restart_the_line() {
        let rack = Rack::default();
        let svc = service(&rack);
        let made = svc.create(&admin(ORG), request("sip.example")).await;
        let id = made.unwrap().id;
        rack.refreshed.lock().unwrap().clear();
        let rename = UpdateTrunkReq {
            name: Some("Unitel SA".into()),
            ..UpdateTrunkReq::default()
        };
        svc.update(&admin(ORG), id, rename).await.unwrap();
        assert!(rack.refreshed.lock().unwrap().is_empty());
        let disable = UpdateTrunkReq {
            enabled: Some(false),
            ..UpdateTrunkReq::default()
        };
        svc.update(&admin(ORG), id, disable).await.unwrap();
        assert_eq!(rack.refreshed.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn another_org_finds_nothing_to_change_or_delete() {
        let rack = Rack::default();
        let svc = service(&rack);
        let made = svc.create(&admin(ORG), request("sip.example")).await;
        let id = made.unwrap().id;
        let stranger = admin(Uuid::from_u128(66));
        assert!(svc.get(&stranger, id, None).await.is_err());
        let change = UpdateTrunkReq::default();
        assert!(svc.update(&stranger, id, change).await.is_err());
        assert!(svc.delete(&stranger, id).await.is_err());
        assert!(svc.get(&admin(ORG), id, None).await.is_ok());
        assert!(svc.get(&admin(ORG), id, Some(721)).await.is_err());
    }
}
