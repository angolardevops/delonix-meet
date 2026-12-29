//! Casos de uso dos aparelhos de um ramal: registar, desligar e acordar.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::{
        extension_access::{ExtensionAccessRepository, ExtensionSeat},
        extension_device::{clean_caller, Provider, MAX_WAKES_PER_MINUTE},
        extension_devices::{
            ensure_device, Device, DeviceRegistration, DeviceRepository, IncomingCall, MintedPush,
            PushGateway, PushTokenVault, Registered, SealedPush, WakeRepository,
        },
    },
};
use delonix_meet_facade::{
    extension_devices::{
        DelonixPushGrant, DeviceCreated, DeviceInfo, DeviceRegistered, ExtensionDevices,
        MyExtensionDevices, PutDeviceReq,
    },
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct DeviceService<R, X, V, P, A> {
    pub devices: R,
    pub extensions: X,
    pub vault: V,
    pub push: P,
    pub audit: A,
}

/// Quantos aparelhos vão tocar (ou já o tinham sido por esta chamada).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Awaited(pub i64);

fn dto(d: Device) -> DeviceInfo {
    DeviceInfo {
        id: d.id,
        platform: d.platform,
        provider: d.provider,
        app_version: d.app_version,
        created_at: d.created_at,
        last_seen_at: d.last_seen_at,
    }
}

fn grant(minted: MintedPush) -> DelonixPushGrant {
    DelonixPushGrant {
        url: minted.url,
        device_id: minted.device_id,
        device_secret: minted.device_secret,
    }
}

impl<R, X, V, P, A> DeviceService<R, X, V, P, A>
where
    R: DeviceRepository + WakeRepository,
    X: ExtensionAccessRepository,
    V: PushTokenVault,
    P: PushGateway,
    A: AuditSink,
{
    async fn record(&self, actor: Uuid, org: Uuid, operation: &str, summary: String) {
        let org = org.to_string();
        let entry = AuditEntry::new(actor.to_string(), operation, org.clone())
            .in_tenant(Some(org))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }

    async fn own(&self, caller: &Caller) -> Result<ExtensionSeat, DomainError> {
        let (org, user) = (caller.org_id(), caller.user_id());
        let seat = self.extensions.of_member(org, user).await?;
        seat.ok_or_else(|| DomainError::not_found("ramais.no_extension"))
    }

    async fn any(&self, caller: &Caller, id: Uuid) -> Result<ExtensionSeat, DomainError> {
        let seat = self.extensions.find(caller.org_id(), id).await?;
        seat.ok_or_else(not_found)
    }

    async fn active(&self, org: Uuid, extension: Uuid) -> Result<Vec<DeviceInfo>, DomainError> {
        let all = self.devices.active(org, extension).await?;
        Ok(all.into_iter().map(dto).collect())
    }

    /// O identificador do aparelho no delonix-push. `None` se o serviço não
    /// estava configurado quando ele se registou: não há nada a revogar lá.
    fn upstream_id(&self, push: &SealedPush) -> Option<Uuid> {
        let token = self.vault.open(push.device_id, &push.token_sealed).ok()?;
        token.parse().ok()
    }

    async fn turn_off(
        &self,
        caller: &Caller,
        extension: Uuid,
        device: Uuid,
    ) -> Result<(), DomainError> {
        let org = caller.org_id();
        let revoked = self.devices.revoke(org, extension, device).await?;
        let push = revoked.ok_or_else(not_found)?;
        if push.provider == Provider::Delonix.as_str() {
            // Se o serviço não responder, o varredor repete.
            if let Some(id) = self.upstream_id(&push) {
                if self.push.revoke(id).await {
                    let _ = self.devices.revoked_upstream(device).await;
                }
            }
        }
        let (actor, summary) = (caller.user_id(), device.to_string());
        self.record(actor, org, "ramal.aparelho_revogado", summary)
            .await;
        Ok(())
    }

    /// Varredor: revoga no delonix-push os aparelhos que aqui já não valem — a
    /// app ainda se ligaria ao serviço com o segredo antigo. Idempotente e
    /// seguro com várias réplicas. Devolve quantos revogou.
    pub async fn revoke_upstream(&self) -> usize {
        if !self.push.mints() {
            return 0;
        }
        let pending = self.devices.to_revoke_upstream().await.unwrap_or_default();
        let mut done = 0;
        for push in pending {
            let gone = match self.upstream_id(&push) {
                Some(id) => self.push.revoke(id).await,
                None => true,
            };
            if gone {
                let _ = self.devices.revoked_upstream(push.device_id).await;
                done += 1;
            }
        }
        done
    }

    /// O que o telemóvel mostra de quem liga: o número curto do ramal chamador
    /// NESTA organização. Um tronco, outra organização ou um desconhecido vai
    /// vazio: o push nunca leva o utilizador SIP de ninguém.
    async fn caller_label(&self, org: Uuid, account: &str) -> Result<String, DomainError> {
        if account.is_empty() {
            return Ok(String::new());
        }
        let caller = self.devices.by_account(org, account).await?;
        Ok(caller.map(|c| clean_caller(&c.number)).unwrap_or_default())
    }

    /// Uma chamada para uma conta SIP sem registo. Quem não existe, está
    /// inactivo ou não tem aparelhos responde igual: ninguém a acordar.
    pub async fn wake_account(
        &self,
        org: Uuid,
        account: &str,
        call: &str,
        caller_account: &str,
    ) -> Result<Awaited, DomainError> {
        let called = self.devices.by_account(org, account).await?;
        let Some(called) = called.filter(|c| c.active) else {
            return Ok(Awaited::default());
        };
        let caller = self.caller_label(org, caller_account).await?;
        let caller = caller.as_str();
        let incoming = IncomingCall { call, caller };
        self.wake(org, called.id, &called.number, incoming).await
    }

    /// O núcleo do *wake*: limite por ramal e por minuto, aparelhos de sessões
    /// vivas, e um push por (chamada, aparelho).
    pub async fn wake(
        &self,
        org: Uuid,
        extension: Uuid,
        number: &str,
        call: IncomingCall<'_>,
    ) -> Result<Awaited, DomainError> {
        let recent = self.devices.recent_calls(extension, call.call).await?;
        if recent >= MAX_WAKES_PER_MINUTE {
            tracing::warn!(%extension, "wake recusado: limite por minuto do ramal");
            return Ok(Awaited::default());
        }
        let mut fresh = Vec::new();
        let mut already = 0;
        for target in self.devices.targets(org, extension).await? {
            let device = target.push.device_id;
            if self.devices.claim(call.call, device, extension).await? {
                fresh.push(target);
            } else {
                already += 1;
            }
        }
        let done = self.push.wake(&fresh, call).await;
        if done.not_configured > 0 || done.failed > 0 {
            tracing::info!(%extension, ?done, "wake com aparelhos por acordar");
        }
        if done.sent > 0 {
            // O alvo é o número do ramal: nunca o token, nem o do aparelho.
            let operation = "ramal.acordado_por_push";
            self.record(Uuid::nil(), org, operation, number.to_string())
                .await;
        }
        Ok(Awaited(done.sent + already))
    }
}

impl<R, X, V, P, A> MyExtensionDevices for DeviceService<R, X, V, P, A>
where
    R: DeviceRepository + WakeRepository,
    X: ExtensionAccessRepository,
    V: PushTokenVault,
    P: PushGateway,
    A: AuditSink,
{
    async fn mine(&self, caller: &Caller) -> Result<Vec<DeviceInfo>, DomainError> {
        let seat = self.own(caller).await?;
        self.active(caller.org_id(), seat.id).await
    }

    async fn register(
        &self,
        caller: &Caller,
        session: Option<Uuid>,
        id: Uuid,
        req: PutDeviceReq,
    ) -> Result<DeviceRegistered, DomainError> {
        let seat = self.own(caller).await?;
        if !seat.active {
            return Err(DomainError::precondition(
                "ramais.extension_inactive",
                "o ramal está inactivo",
            ));
        }
        let session_id = session.ok_or_else(|| {
            DomainError::precondition(
                "devices.needs_session",
                "inicie sessão de novo: este token é anterior às sessões e não liga o \
                 aparelho a nenhuma",
            )
        })?;
        let (platform, provider) = ensure_device(
            &req.platform,
            &req.provider,
            &req.push_token,
            &req.app_version,
        )?;
        // Um aparelho NOVO é cunhado no delonix-push, e o token passa a ser o
        // identificador de lá. Uma renovação não volta a cunhar.
        let mints = self.push.mints();
        let new = provider == Provider::Delonix && mints && !self.devices.is_known(id).await?;
        let minted = match new {
            true => Some(self.push.mint(platform).await?),
            false => None,
        };
        let token = match &minted {
            Some(minted) => minted.device_id.to_string(),
            None => req.push_token,
        };
        let registration = DeviceRegistration {
            id,
            org_id: caller.org_id(),
            extension_id: seat.id,
            user_id: caller.user_id(),
            session_id,
            platform,
            provider,
            token_sealed: self.vault.seal(id, &token)?,
            token_hash: self.vault.hash(&token),
            app_version: req.app_version,
            keeps_minted_token: mints,
        };
        let device = match self.devices.register(&registration).await? {
            Registered::Created(device) => device,
            Registered::Renewed(device) => return Ok(DeviceRegistered::Renewed(dto(device))),
            Registered::NotYours => return Err(not_found()),
            Registered::Revoked => {
                return Err(DomainError::conflict(
                    "devices.revoked",
                    "este aparelho foi revogado: registe-o com um identificador novo",
                ))
            }
            Registered::TooMany => {
                return Err(DomainError::conflict(
                    "devices.too_many",
                    "o ramal já tem o máximo de aparelhos: revogue um",
                ))
            }
        };
        let (actor, org) = (caller.user_id(), caller.org_id());
        let summary = platform.as_str().to_string();
        self.record(actor, org, "ramal.aparelho_registado", summary)
            .await;
        Ok(DeviceRegistered::Created(DeviceCreated {
            device: dto(device),
            delonix_push: minted.map(grant),
        }))
    }

    async fn revoke_mine(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError> {
        let seat = self.own(caller).await?;
        self.turn_off(caller, seat.id, id).await
    }
}

impl<R, X, V, P, A> ExtensionDevices for DeviceService<R, X, V, P, A>
where
    R: DeviceRepository + WakeRepository,
    X: ExtensionAccessRepository,
    V: PushTokenVault,
    P: PushGateway,
    A: AuditSink,
{
    async fn list(&self, caller: &Caller, extension: Uuid) -> Result<Vec<DeviceInfo>, DomainError> {
        let seat = self.any(caller, extension).await?;
        self.active(caller.org_id(), seat.id).await
    }

    async fn revoke(&self, caller: &Caller, extension: Uuid, id: Uuid) -> Result<(), DomainError> {
        let seat = self.any(caller, extension).await?;
        self.turn_off(caller, seat.id, id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::telephony::{
        extension_access::NewTicket,
        extension_device::Platform,
        extension_devices::{CalledExtension, WakeOutcome, WakeTarget},
    };
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const ANA: Uuid = Uuid::from_u128(0xa);
    const SEAT: Uuid = Uuid::from_u128(0x10);
    const PHONE: Uuid = Uuid::from_u128(0x20);
    const PUSH_ID: Uuid = Uuid::from_u128(0x99);

    #[derive(Default)]
    struct World {
        mints: bool,
        push_down: bool,
        recent: i64,
        known: Mutex<Vec<(Uuid, String)>>,
        claimed: Mutex<Vec<String>>,
        upstream_gone: Mutex<Vec<Uuid>>,
        shown: Mutex<Vec<String>>,
    }

    fn sealed(device_id: Uuid) -> SealedPush {
        SealedPush {
            device_id,
            provider: "delonix".into(),
            token_sealed: PUSH_ID.to_string(),
        }
    }

    #[async_trait::async_trait]
    impl ExtensionAccessRepository for &World {
        async fn of_member(
            &self,
            org: Uuid,
            member: Uuid,
        ) -> Result<Option<ExtensionSeat>, DomainError> {
            match member == ANA {
                true => self.find(org, SEAT).await,
                false => Ok(None),
            }
        }
        async fn find(&self, org: Uuid, id: Uuid) -> Result<Option<ExtensionSeat>, DomainError> {
            Ok((org == ORG).then(|| ExtensionSeat {
                id,
                extension: "1004".into(),
                label: String::new(),
                active: true,
                company_owned: false,
                pin_state: "unset".into(),
            }))
        }
        async fn store_pin(&self, _: Uuid, _: Uuid, _: &str) -> Result<(), DomainError> {
            Ok(())
        }
        async fn clear_pin(&self, _: Uuid, _: Uuid) -> Result<(), DomainError> {
            Ok(())
        }
        async fn replace_ticket(&self, _: &NewTicket) -> Result<(), DomainError> {
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl DeviceRepository for &World {
        async fn is_known(&self, device: Uuid) -> Result<bool, DomainError> {
            Ok(self.known.lock().unwrap().iter().any(|(d, _)| *d == device))
        }
        async fn register(&self, d: &DeviceRegistration) -> Result<Registered, DomainError> {
            let known = self.is_known(d.id).await?;
            let kept = (d.id, d.token_sealed.clone());
            self.known.lock().unwrap().push(kept);
            let device = Device {
                id: d.id,
                platform: d.platform.as_str().into(),
                provider: d.provider.as_str().into(),
                app_version: d.app_version.clone(),
                created_at: Utc::now(),
                last_seen_at: Utc::now(),
            };
            Ok(match known {
                true => Registered::Renewed(device),
                false => Registered::Created(device),
            })
        }
        async fn active(&self, _: Uuid, _: Uuid) -> Result<Vec<Device>, DomainError> {
            Ok(Vec::new())
        }
        async fn revoke(
            &self,
            org: Uuid,
            extension: Uuid,
            device: Uuid,
        ) -> Result<Option<SealedPush>, DomainError> {
            let mine = org == ORG && extension == SEAT && device == PHONE;
            Ok(mine.then(|| sealed(device)))
        }
        async fn to_revoke_upstream(&self) -> Result<Vec<SealedPush>, DomainError> {
            Ok(vec![sealed(PHONE)])
        }
        async fn revoked_upstream(&self, device: Uuid) -> Result<(), DomainError> {
            self.upstream_gone.lock().unwrap().push(device);
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl WakeRepository for &World {
        async fn by_account(
            &self,
            org: Uuid,
            account: &str,
        ) -> Result<Option<CalledExtension>, DomainError> {
            let number = match account {
                "ramal_ana" => "1004",
                "ramal_rui" => "1005",
                _ => return Ok(None),
            };
            Ok((org == ORG).then(|| CalledExtension {
                id: SEAT,
                number: number.into(),
                active: true,
            }))
        }
        async fn recent_calls(&self, _: Uuid, _: &str) -> Result<i64, DomainError> {
            Ok(self.recent)
        }
        async fn targets(&self, _: Uuid, _: Uuid) -> Result<Vec<WakeTarget>, DomainError> {
            Ok(vec![WakeTarget {
                push: sealed(PHONE),
                platform: "android".into(),
            }])
        }
        async fn claim(&self, call: &str, _: Uuid, _: Uuid) -> Result<bool, DomainError> {
            let mut claimed = self.claimed.lock().unwrap();
            let fresh = !claimed.iter().any(|c| c == call);
            claimed.push(call.into());
            Ok(fresh)
        }
    }

    impl PushTokenVault for &World {
        fn seal(&self, _: Uuid, token: &str) -> Result<String, DomainError> {
            Ok(token.into())
        }
        fn open(&self, _: Uuid, sealed: &str) -> Result<String, DomainError> {
            Ok(sealed.into())
        }
        fn hash(&self, token: &str) -> String {
            token.into()
        }
    }

    #[async_trait::async_trait]
    impl PushGateway for &World {
        fn mints(&self) -> bool {
            self.mints
        }
        async fn mint(&self, _: Platform) -> Result<MintedPush, DomainError> {
            Ok(MintedPush {
                url: "https://push.exemplo.ao".into(),
                device_id: PUSH_ID,
                device_secret: "so-uma-vez".into(),
            })
        }
        async fn revoke(&self, _: Uuid) -> bool {
            !self.push_down
        }
        async fn wake(&self, targets: &[WakeTarget], call: IncomingCall<'_>) -> WakeOutcome {
            self.shown.lock().unwrap().push(call.caller.into());
            WakeOutcome {
                sent: i64::try_from(targets.len()).unwrap(),
                ..WakeOutcome::default()
            }
        }
    }

    type W<'a> = &'a World;

    fn service(w: &World) -> DeviceService<W<'_>, W<'_>, W<'_>, W<'_>, RecordingAuditSink> {
        DeviceService {
            devices: w,
            extensions: w,
            vault: w,
            push: w,
            audit: RecordingAuditSink::default(),
        }
    }

    fn request() -> PutDeviceReq {
        PutDeviceReq {
            platform: "android".into(),
            provider: "delonix".into(),
            push_token: "da-app".into(),
            app_version: String::new(),
        }
    }

    #[tokio::test]
    async fn a_new_device_is_minted_once_and_its_secret_leaves_no_trace() {
        let world = World {
            mints: true,
            ..World::default()
        };
        let svc = service(&world);
        let ana = Caller::verified(ANA, ORG);
        let session = Some(Uuid::from_u128(5));
        let first = svc.register(&ana, session, PHONE, request()).await;
        let Ok(DeviceRegistered::Created(created)) = first else {
            panic!("um aparelho novo é criado");
        };
        assert_eq!(created.delonix_push.unwrap().device_secret, "so-uma-vez");
        let kept = world.known.lock().unwrap()[0].1.clone();
        assert_eq!(kept, PUSH_ID.to_string());
        assert!(!format!("{:?}", svc.audit.entries()).contains("so-uma-vez"));
        let again = svc.register(&ana, session, PHONE, request()).await;
        assert!(matches!(again, Ok(DeviceRegistered::Renewed(_))));
    }

    #[tokio::test]
    async fn no_session_no_device() {
        let world = World::default();
        let svc = service(&world);
        let ana = Caller::verified(ANA, ORG);
        let refused = svc.register(&ana, None, PHONE, request()).await;
        assert_eq!(refused.err().unwrap().code, "devices.needs_session");
    }

    #[tokio::test]
    async fn turning_off_survives_a_push_outage_and_the_sweep_finishes_it() {
        let mut world = World {
            mints: true,
            push_down: true,
            ..World::default()
        };
        let admin = Caller::verified(Uuid::from_u128(7), ORG);
        let svc = service(&world);
        svc.revoke(&admin, SEAT, PHONE).await.unwrap();
        assert_eq!(svc.revoke_upstream().await, 0);
        let stranger = Caller::verified(Uuid::from_u128(7), Uuid::from_u128(66));
        assert!(svc.revoke(&stranger, SEAT, PHONE).await.is_err());
        assert!(world.upstream_gone.lock().unwrap().is_empty());
        world.push_down = false;
        assert_eq!(service(&world).revoke_upstream().await, 1);
    }

    #[tokio::test]
    async fn the_phone_shows_a_short_number_and_never_a_sip_account() {
        let world = World::default();
        let svc = service(&world);
        for (call, caller) in [("c1", "ramal_rui"), ("c2", "tronco_x"), ("c3", "")] {
            let woke = svc.wake_account(ORG, "ramal_ana", call, caller).await;
            assert_eq!(woke.unwrap(), Awaited(1));
        }
        assert_eq!(*world.shown.lock().unwrap(), ["1005", "", ""]);
        // O mesmo canal não acorda duas vezes, mas a chamada continua à espera.
        let again = svc.wake_account(ORG, "ramal_ana", "c1", "").await;
        assert_eq!(again.unwrap(), Awaited(1));
        assert_eq!(svc.audit.entries().len(), 3);
    }

    #[tokio::test]
    async fn a_flooded_or_unknown_extension_wakes_nobody() {
        let world = World {
            recent: MAX_WAKES_PER_MINUTE,
            ..World::default()
        };
        let svc = service(&world);
        for account in ["ramal_ana", "ninguem"] {
            let woke = svc.wake_account(ORG, account, "c1", "").await;
            assert_eq!(woke.unwrap(), Awaited(0));
        }
        assert!(world.shown.lock().unwrap().is_empty());
    }
}
