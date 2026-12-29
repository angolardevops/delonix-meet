//! Casos de uso do PIN de um ramal e dos bilhetes que configuram um softphone.

use chrono::{Duration, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::{
        extension_access::{
            ensure_chosen_pin, ExtensionAccessRepository, ExtensionSeat, ExtensionSecrets,
            NewTicket, ProvisioningTargets,
        },
        extension_provisioning::TICKET_TTL_SECS,
    },
};
use delonix_meet_facade::{
    extension_access::{
        ExtensionAccess, GeneratedPin, MyExtension, MyExtensionAccess, ProvisioningTicket,
        SetPinReq,
    },
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct ExtensionAccessService<R, S, A> {
    pub extensions: R,
    pub secrets: S,
    pub targets: ProvisioningTargets,
    /// Número curto que o ramal marca para entrar numa reunião.
    pub meeting_access_number: String,
    pub audit: A,
}

impl<R, S, A> ExtensionAccessService<R, S, A>
where
    R: ExtensionAccessRepository,
    S: ExtensionSecrets,
    A: AuditSink,
{
    async fn own(&self, caller: &Caller) -> Result<ExtensionSeat, DomainError> {
        let (org, user) = (caller.org_id(), caller.user_id());
        let seat = self.extensions.of_member(org, user).await?;
        seat.ok_or_else(|| DomainError::not_found("ramais.no_extension"))
    }

    async fn any(&self, caller: &Caller, id: Uuid) -> Result<ExtensionSeat, DomainError> {
        let seat = self.extensions.find(caller.org_id(), id).await?;
        seat.ok_or_else(not_found)
    }

    /// Só o número vai para a trilha; o PIN e o bilhete, nunca.
    async fn record(&self, caller: &Caller, operation: &str, seat: &ExtensionSeat) {
        let org = caller.org_id().to_string();
        let entry = AuditEntry::new(caller.user_id().to_string(), operation, org.clone())
            .in_tenant(Some(org))
            .with_detail("summary", seat.extension.clone())
            .redacted();
        let _ = self.audit.record(&entry).await;
    }

    async fn choose(
        &self,
        caller: &Caller,
        seat: &ExtensionSeat,
        pin: &str,
    ) -> Result<(), DomainError> {
        ensure_chosen_pin(pin, &seat.extension)?;
        let hash = self.secrets.hash_pin(pin)?;
        let org = caller.org_id();
        self.extensions.store_pin(org, seat.id, &hash).await?;
        self.record(caller, "ramal.pin_alterado", seat).await;
        Ok(())
    }

    async fn generate(
        &self,
        caller: &Caller,
        seat: ExtensionSeat,
    ) -> Result<GeneratedPin, DomainError> {
        let pin = self.secrets.new_pin(&seat.extension);
        let hash = self.secrets.hash_pin(&pin)?;
        let org = caller.org_id();
        self.extensions.store_pin(org, seat.id, &hash).await?;
        self.record(caller, "ramal.pin_gerado", &seat).await;
        Ok(GeneratedPin {
            pin,
            extension: seat.extension,
        })
    }

    async fn issue(
        &self,
        caller: &Caller,
        seat: ExtensionSeat,
    ) -> Result<ProvisioningTicket, DomainError> {
        seat.ensure_active()?;
        let redeem_url = self.targets.redeem_url()?;
        let token = self.secrets.new_ticket();
        let expires_at = Utc::now() + Duration::seconds(TICKET_TTL_SECS);
        let ticket = NewTicket {
            org_id: caller.org_id(),
            extension_id: seat.id,
            token_hash: token.hash,
            created_by: caller.user_id(),
            expires_at,
        };
        self.extensions.replace_ticket(&ticket).await?;
        self.record(caller, "ramal.provisionamento_emitido", &seat)
            .await;
        Ok(ProvisioningTicket {
            provisioning_url: format!("{redeem_url}{}", token.plain),
            expires_at,
            extension: seat.extension,
        })
    }
}

impl<R, S, A> MyExtensionAccess for ExtensionAccessService<R, S, A>
where
    R: ExtensionAccessRepository,
    S: ExtensionSecrets,
    A: AuditSink,
{
    async fn mine(&self, caller: &Caller) -> Result<MyExtension, DomainError> {
        let seat = self.own(caller).await?;
        Ok(MyExtension {
            id: seat.id,
            extension: seat.extension,
            label: seat.label,
            active: seat.active,
            pin_state: seat.pin_state,
            meeting_access_number: self.meeting_access_number.clone(),
        })
    }

    async fn set_my_pin(&self, caller: &Caller, req: SetPinReq) -> Result<(), DomainError> {
        let seat = self.own(caller).await?;
        self.choose(caller, &seat, &req.pin).await
    }

    async fn regenerate_my_pin(&self, caller: &Caller) -> Result<GeneratedPin, DomainError> {
        let seat = self.own(caller).await?;
        self.generate(caller, seat).await
    }

    async fn my_ticket(&self, caller: &Caller) -> Result<ProvisioningTicket, DomainError> {
        let seat = self.own(caller).await?;
        self.issue(caller, seat).await
    }
}

impl<R, S, A> ExtensionAccess for ExtensionAccessService<R, S, A>
where
    R: ExtensionAccessRepository,
    S: ExtensionSecrets,
    A: AuditSink,
{
    async fn set_pin(&self, caller: &Caller, id: Uuid, req: SetPinReq) -> Result<(), DomainError> {
        let seat = self.any(caller, id).await?;
        seat.ensure_company_owned()?;
        self.choose(caller, &seat, &req.pin).await
    }

    async fn regenerate_pin(&self, caller: &Caller, id: Uuid) -> Result<GeneratedPin, DomainError> {
        let seat = self.any(caller, id).await?;
        seat.ensure_company_owned()?;
        self.generate(caller, seat).await
    }

    async fn clear_pin(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError> {
        let seat = self.any(caller, id).await?;
        self.extensions.clear_pin(caller.org_id(), seat.id).await?;
        self.record(caller, "ramal.pin_limpo", &seat).await;
        Ok(())
    }

    async fn ticket(&self, caller: &Caller, id: Uuid) -> Result<ProvisioningTicket, DomainError> {
        let seat = self.any(caller, id).await?;
        self.issue(caller, seat).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::telephony::extension_access::TicketToken;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const ANA: Uuid = Uuid::from_u128(0xa);
    const ANAS: Uuid = Uuid::from_u128(0x10);
    const LOBBY: Uuid = Uuid::from_u128(0x11);

    #[derive(Default)]
    struct Seats {
        inactive: bool,
        pins: Mutex<Vec<(Uuid, String)>>,
        tickets: Mutex<Vec<NewTicket>>,
    }

    impl Seats {
        fn seat(&self, id: Uuid) -> ExtensionSeat {
            ExtensionSeat {
                id,
                extension: "1004".into(),
                label: String::new(),
                active: !self.inactive,
                company_owned: id == LOBBY,
                pin_state: "unset".into(),
            }
        }
    }

    #[async_trait::async_trait]
    impl ExtensionAccessRepository for &Seats {
        async fn of_member(
            &self,
            org: Uuid,
            member: Uuid,
        ) -> Result<Option<ExtensionSeat>, DomainError> {
            Ok((org == ORG && member == ANA).then(|| self.seat(ANAS)))
        }
        async fn find(&self, org: Uuid, id: Uuid) -> Result<Option<ExtensionSeat>, DomainError> {
            Ok((org == ORG).then(|| self.seat(id)))
        }
        async fn store_pin(&self, _: Uuid, id: Uuid, hash: &str) -> Result<(), DomainError> {
            self.pins.lock().unwrap().push((id, hash.into()));
            Ok(())
        }
        async fn clear_pin(&self, _: Uuid, id: Uuid) -> Result<(), DomainError> {
            self.pins.lock().unwrap().retain(|(held, _)| *held != id);
            Ok(())
        }
        async fn replace_ticket(&self, ticket: &NewTicket) -> Result<(), DomainError> {
            self.tickets.lock().unwrap().push(ticket.clone());
            Ok(())
        }
    }

    struct Fixed;

    impl ExtensionSecrets for Fixed {
        fn new_pin(&self, _: &str) -> String {
            "590317".into()
        }
        fn hash_pin(&self, _: &str) -> Result<String, DomainError> {
            Ok("argon2".into())
        }
        fn new_ticket(&self) -> TicketToken {
            TicketToken {
                plain: "bilhete-em-claro".into(),
                hash: "resumo".into(),
            }
        }
    }

    fn service(seats: &Seats) -> ExtensionAccessService<&Seats, Fixed, RecordingAuditSink> {
        ExtensionAccessService {
            extensions: seats,
            secrets: Fixed,
            targets: ProvisioningTargets {
                sip_server: true,
                redeem_url: Some("https://meet.exemplo.ao/qr/".into()),
            },
            meeting_access_number: "8000".into(),
            audit: RecordingAuditSink::default(),
        }
    }

    fn pin(pin: &str) -> SetPinReq {
        SetPinReq { pin: pin.into() }
    }

    fn admin(org: Uuid) -> Caller {
        Caller::verified(Uuid::from_u128(7), org)
    }

    #[tokio::test]
    async fn the_admin_never_sets_nor_sees_a_persons_pin_but_can_clear_it() {
        let seats = Seats::default();
        let svc = service(&seats);
        let ana = Caller::verified(ANA, ORG);
        svc.regenerate_my_pin(&ana).await.ok().unwrap();
        let (set, seen) = (
            svc.set_pin(&admin(ORG), ANAS, pin("482913")).await,
            svc.regenerate_pin(&admin(ORG), ANAS).await,
        );
        assert_eq!(set.unwrap_err().code, "ramais.pin_belongs_to_member");
        assert_eq!(seen.err().unwrap().code, "ramais.pin_belongs_to_member");
        svc.clear_pin(&admin(ORG), ANAS).await.unwrap();
        assert!(seats.pins.lock().unwrap().is_empty());
        assert!(svc.regenerate_pin(&admin(ORG), LOBBY).await.is_ok());
    }

    #[tokio::test]
    async fn neither_pin_nor_ticket_reaches_the_trail_or_the_database_in_clear() {
        let seats = Seats::default();
        let svc = service(&seats);
        let ana = Caller::verified(ANA, ORG);
        svc.regenerate_my_pin(&ana).await.ok().unwrap();
        svc.set_my_pin(&ana, pin("482913")).await.unwrap();
        let ticket = svc.my_ticket(&ana).await.ok().unwrap();
        assert!(ticket.provisioning_url.ends_with("/qr/bilhete-em-claro"));
        let kept = format!(
            "{:?}{:?}{:?}",
            svc.audit.entries(),
            seats.pins.lock().unwrap(),
            seats.tickets.lock().unwrap()
        );
        for secret in ["590317", "482913", "bilhete-em-claro"] {
            assert!(!kept.contains(secret));
        }
    }

    #[tokio::test]
    async fn an_inactive_extension_gets_no_ticket_and_a_weak_pin_is_refused() {
        let seats = Seats {
            inactive: true,
            ..Seats::default()
        };
        let svc = service(&seats);
        let refused = svc.ticket(&admin(ORG), LOBBY).await.err().unwrap();
        assert_eq!(refused.code, "ramais.extension_inactive");
        let weak = svc.set_pin(&admin(ORG), LOBBY, pin("111111")).await;
        assert!(weak.is_err());
        assert!(seats.pins.lock().unwrap().is_empty());
        assert!(seats.tickets.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn another_org_reaches_no_extension() {
        let seats = Seats::default();
        let svc = service(&seats);
        let stranger = admin(Uuid::from_u128(66));
        assert!(svc.clear_pin(&stranger, LOBBY).await.is_err());
        assert!(svc.ticket(&stranger, LOBBY).await.is_err());
        let nobody = svc.mine(&admin(ORG)).await.unwrap_err();
        assert_eq!(nobody.code, "ramais.no_extension");
    }
}
