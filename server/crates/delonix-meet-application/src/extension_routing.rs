//! Casos de uso do encaminhamento: números públicos de ramais, e o que um
//! ramal marca.

use crate::dial_in_access::DialInAccessService;
use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::{
        dial_in_access::{AuthenticatedExtension, DialInAccess, DialInGate},
        extension::is_meeting_access_number,
        extension_routing::{
            number_forms, Destination, DirectExtension, ExtensionRouting, OutboundPlan,
        },
    },
};
use delonix_meet_facade::{
    extension_numbers::{AssignExtensionDidReq, ExtensionDidInfo, ExtensionNumbers},
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct ExtensionNumberService<R, A> {
    pub routing: R,
    pub audit: A,
}

impl<R: ExtensionRouting, A: AuditSink> ExtensionNumberService<R, A> {
    async fn ensure_exists(&self, caller: &Caller, extension: Uuid) -> Result<(), DomainError> {
        let org = caller.org_id();
        match self.routing.extension_exists(org, extension).await? {
            true => Ok(()),
            false => Err(not_found()),
        }
    }

    async fn record(&self, caller: &Caller, operation: &str, id: Uuid, summary: String) {
        let org = Some(caller.org_id().to_string());
        let entry = AuditEntry::new(caller.user_id().to_string(), operation, id.to_string())
            .in_tenant(org)
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R: ExtensionRouting, A: AuditSink> ExtensionNumbers for ExtensionNumberService<R, A> {
    async fn assign(
        &self,
        caller: &Caller,
        extension: Uuid,
        req: AssignExtensionDidReq,
    ) -> Result<ExtensionDidInfo, DomainError> {
        self.ensure_exists(caller, extension).await?;
        let number = self.routing.number(req.did_id).await?;
        let number =
            number.ok_or_else(|| DomainError::invalid("invalid_argument", "DID não encontrado"))?;
        number.ensure_assignable(caller.org_id())?;
        let conflict = |message| Err(DomainError::conflict("conflict", message));
        if self.routing.number_in_a_room(req.did_id).await? {
            return conflict("este número está em uso por uma sala de voz activa");
        }
        if !self.routing.assign(extension, req.did_id).await? {
            return conflict("este ramal já tem outro número atribuído (pedido concorrente)");
        }
        let summary = format!("{} → ramal {extension}", number.e164);
        self.record(caller, "ramal.did_atribuido", extension, summary)
            .await;
        Ok(ExtensionDidInfo {
            did_id: req.did_id,
            e164: number.e164,
        })
    }

    async fn release(&self, caller: &Caller, extension: Uuid) -> Result<(), DomainError> {
        self.ensure_exists(caller, extension).await?;
        self.routing.release(extension).await?;
        let summary = extension.to_string();
        self.record(caller, "ramal.did_desatribuido", extension, summary)
            .await;
        Ok(())
    }
}

/// O ramal por trás de um número público, na forma em que ele estiver guardado.
pub async fn behind_number(
    routing: &impl ExtensionRouting,
    dialed: &str,
) -> Result<Option<DirectExtension>, DomainError> {
    for form in number_forms(dialed) {
        if let Some(found) = routing.behind(&form).await? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// O que um ramal marcou, e com que identidade.
pub struct Dialed<'a> {
    pub number: &'a str,
    /// A organização do domínio em que marcou, se existir.
    pub org: Option<Uuid>,
    /// O que o digest SIP autenticou — nunca o `From`.
    pub auth_user: &'a str,
    pub auth_realm: &'a str,
}

pub struct CallRoutingService<'a, R, D, G, P> {
    pub routing: R,
    pub access: DialInAccessService<D, G>,
    pub plan: P,
    pub meeting_access_number: &'a str,
    pub emergency_numbers: &'a [String],
}

fn outbound(caller: AuthenticatedExtension) -> Destination {
    Destination::Outbound {
        org_id: caller.org_id,
        extension: caller.extension,
    }
}

impl<R, D, G, P> CallRoutingService<'_, R, D, G, P>
where
    R: ExtensionRouting,
    D: DialInAccess,
    G: DialInGate,
    P: OutboundPlan,
{
    /// Uma só recusa para tudo: um número que não existe.
    pub async fn resolve(&self, call: &Dialed<'_>) -> Result<Destination, DomainError> {
        // O número de acesso às reuniões ganha a qualquer ramal (R273) e é igual
        // em todas as organizações. Não autoriza nada: quem decide se o ramal
        // entra numa sala é o atendimento.
        if is_meeting_access_number(call.number, self.meeting_access_number) {
            return Ok(Destination::MeetingAccess);
        }
        let caller = self
            .access
            .authenticated_extension(call.auth_user, call.auth_realm)
            .await?;
        // A EMERGÊNCIA vem antes de procurar um ramal (R210): o 112 nunca toca
        // num colega. Basta o ramal estar activo — nem a pessoa arquivada fica
        // sem o 112.
        if self.emergency_numbers.iter().any(|n| n == call.number) {
            return caller.map(outbound).ok_or_else(not_found);
        }
        let org = call.org.ok_or_else(not_found)?;
        if let Some(username) = self.routing.sip_username(org, call.number).await? {
            return Ok(Destination::Extension(username));
        }
        // Não é um ramal: sai para a rede pública SE o plano de marcação da
        // organização de quem marca o mandar por um tronco, e a pessoa ainda
        // for dela. O plano é uma lista do que se PODE marcar.
        let caller = caller.ok_or_else(not_found)?;
        if !self.access.owner_is_active(&caller).await? {
            return Err(not_found());
        }
        match self.plan.leaves(caller.org_id, call.number).await {
            Ok(true) => Ok(outbound(caller)),
            Ok(false) | Err(_) => Err(not_found()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_core::ErrorKind;
    use delonix_meet_domain::telephony::{
        dial_in_access::{Conference, VoiceDoor},
        extension_routing::PublicNumber,
    };
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ALFA: Uuid = Uuid::from_u128(1);
    const BETA: Uuid = Uuid::from_u128(2);
    const ANA: Uuid = Uuid::from_u128(7);
    const GONE: Uuid = Uuid::from_u128(8);
    const EXT: Uuid = Uuid::from_u128(5);
    const FREE: Uuid = Uuid::from_u128(20);
    const IN_ROOM: Uuid = Uuid::from_u128(21);

    /// Ramais 1001 (Ana) e 1002 (quem saiu) na Alfa; 1001 também na Beta.
    #[derive(Default)]
    struct Exchange {
        held: Mutex<Vec<(Uuid, Uuid)>>,
    }

    #[async_trait::async_trait]
    impl ExtensionRouting for &Exchange {
        async fn extension_exists(&self, org: Uuid, id: Uuid) -> Result<bool, DomainError> {
            Ok((org, id) == (ALFA, EXT))
        }
        async fn number(&self, id: Uuid) -> Result<Option<PublicNumber>, DomainError> {
            Ok([FREE, IN_ROOM].contains(&id).then(|| PublicNumber {
                org_id: Some(ALFA),
                active: true,
                extension_id: None,
                e164: "+244222000111".into(),
            }))
        }
        async fn number_in_a_room(&self, id: Uuid) -> Result<bool, DomainError> {
            Ok(id == IN_ROOM)
        }
        async fn assign(&self, extension: Uuid, number: Uuid) -> Result<bool, DomainError> {
            let mut held = self.held.lock().unwrap();
            if held.iter().any(|(e, _)| *e == extension) {
                return Ok(false);
            }
            held.push((extension, number));
            Ok(true)
        }
        async fn release(&self, extension: Uuid) -> Result<(), DomainError> {
            self.held.lock().unwrap().retain(|(e, _)| *e != extension);
            Ok(())
        }
        async fn sip_username(&self, org: Uuid, ext: &str) -> Result<Option<String>, DomainError> {
            Ok(match (org, ext) {
                (ALFA, "1001" | "112") => Some(format!("alfa-{ext}")),
                (BETA, "1001") => Some("beta-1001".into()),
                _ => None,
            })
        }
        async fn behind(&self, e164: &str) -> Result<Option<DirectExtension>, DomainError> {
            Ok((e164 == "244222000999").then(|| DirectExtension {
                sip_username: "alfa-1001".into(),
                org_id: ALFA,
            }))
        }
        async fn sealed_credential(
            &self,
            _: Uuid,
            _: &str,
        ) -> Result<Option<(Uuid, String)>, DomainError> {
            Ok(None)
        }
        async fn holders_of(&self, _: &str) -> Result<i64, DomainError> {
            Ok(0)
        }
        async fn org_slug(&self, _: Uuid) -> Result<Option<String>, DomainError> {
            Ok(None)
        }
        async fn org_by_slug(&self, _: &str) -> Result<Option<Uuid>, DomainError> {
            Ok(None)
        }
    }

    #[async_trait::async_trait]
    impl DialInAccess for &Exchange {
        async fn by_number(&self, _: &str, _: &str) -> Result<Option<VoiceDoor>, DomainError> {
            Ok(None)
        }
        async fn in_org(&self, _: Uuid, _: &str) -> Result<Vec<VoiceDoor>, DomainError> {
            Ok(vec![])
        }
        async fn room_code(&self, _: Uuid, _: Uuid) -> Result<Option<String>, DomainError> {
            Ok(None)
        }
        async fn extension(
            &self,
            user: &str,
        ) -> Result<Option<AuthenticatedExtension>, DomainError> {
            let (member, extension) = match user {
                "alfa-1001" => (ANA, "1001"),
                "alfa-1002" => (GONE, "1002"),
                _ => return Ok(None),
            };
            Ok(Some(AuthenticatedExtension {
                org_id: ALFA,
                org_slug: "alfa".into(),
                member_id: Some(member),
                extension_id: EXT,
                extension: extension.into(),
                label: String::new(),
                person: None,
            }))
        }
        async fn conference(&self, _: &str) -> Result<Option<Conference>, DomainError> {
            Ok(None)
        }
    }

    #[async_trait::async_trait]
    impl DialInGate for &Exchange {
        async fn is_member(&self, _: Uuid, user: Uuid) -> Result<bool, DomainError> {
            Ok(user == ANA)
        }
        async fn org_of_central(&self, _: &str) -> Result<Option<Uuid>, DomainError> {
            Ok(None)
        }
        fn count_failure(&self, _: &str) -> bool {
            true
        }
    }

    #[async_trait::async_trait]
    impl OutboundPlan for &Exchange {
        async fn leaves(&self, org: Uuid, number: &str) -> Result<bool, DomainError> {
            match (org, number) {
                (ALFA, "923000111") => Ok(true),
                (ALFA, "900900900") => Ok(false),
                _ => Err(DomainError::invalid("dial", "sem regra")),
            }
        }
    }

    async fn dial(number: &str, org: Option<Uuid>, user: &str) -> Result<Destination, DomainError> {
        let desk = Exchange::default();
        let routing = CallRoutingService {
            routing: &desk,
            access: DialInAccessService {
                doors: &desk,
                gate: &desk,
                domain_suffix: "voz.ao".into(),
            },
            plan: &desk,
            meeting_access_number: "8000",
            emergency_numbers: &["112".into()],
        };
        let call = Dialed {
            number,
            org,
            auth_user: user,
            auth_realm: "alfa.voz.ao",
        };
        routing.resolve(&call).await
    }

    fn out(extension: &str) -> Destination {
        Destination::Outbound {
            org_id: ALFA,
            extension: extension.into(),
        }
    }

    #[tokio::test]
    async fn emergency_never_rings_a_colleague_and_reaches_even_who_left() {
        assert_eq!(
            dial("112", Some(ALFA), "alfa-1001").await.unwrap(),
            out("1001")
        );
        assert_eq!(dial("112", None, "alfa-1002").await.unwrap(), out("1002"));
        assert!(dial("112", Some(ALFA), "ninguem").await.is_err());
    }

    #[tokio::test]
    async fn a_short_number_stays_in_the_house_it_was_dialed_in() {
        let alfa = dial("1001", Some(ALFA), "alfa-1001").await;
        assert_eq!(alfa.unwrap(), Destination::Extension("alfa-1001".into()));
        let beta = dial("1001", Some(BETA), "alfa-1001").await;
        assert_eq!(beta.unwrap(), Destination::Extension("beta-1001".into()));
        assert!(dial("1001", None, "alfa-1001").await.is_err());
        let meetings = dial("8000", None, "ninguem").await;
        assert_eq!(meetings.unwrap(), Destination::MeetingAccess);
    }

    #[tokio::test]
    async fn only_who_proved_who_they_are_calls_out_and_their_house_pays() {
        // Mesmo marcado no domínio da Beta, paga a organização do ramal.
        let paid = dial("923000111", Some(BETA), "alfa-1001").await;
        assert_eq!(paid.unwrap(), out("1001"));
        for (number, user) in [
            ("923000111", "ninguem"),
            ("923000111", "alfa-1002"),
            ("900900900", "alfa-1001"),
            ("999", "alfa-1001"),
        ] {
            let refused = dial(number, Some(ALFA), user).await.unwrap_err();
            assert_eq!(refused.kind, ErrorKind::NotFound, "{number} {user}");
        }
    }

    #[tokio::test]
    async fn a_public_number_is_found_in_either_form() {
        let desk = Exchange::default();
        let found = behind_number(&&desk, "+244222000999").await.unwrap();
        assert_eq!(found.unwrap().sip_username, "alfa-1001");
        let nobody = behind_number(&&desk, "+244222000111").await;
        assert_eq!(nobody.unwrap(), None);
    }

    #[tokio::test]
    async fn a_number_goes_to_one_extension_and_comes_back() {
        let desk = Exchange::default();
        let svc = ExtensionNumberService {
            routing: &desk,
            audit: RecordingAuditSink::default(),
        };
        let (alfa, beta) = (Caller::verified(ANA, ALFA), Caller::verified(ANA, BETA));
        let want = |did_id| AssignExtensionDidReq { did_id };
        let foreign = svc.assign(&beta, EXT, want(FREE)).await.unwrap_err();
        assert_eq!(foreign.kind, ErrorKind::NotFound);
        let unknown = svc.assign(&alfa, EXT, want(EXT)).await.unwrap_err();
        assert_eq!(unknown.message, "DID não encontrado");
        let busy = svc.assign(&alfa, EXT, want(IN_ROOM)).await.unwrap_err();
        assert!(busy.message.contains("sala de voz activa"));
        let given = svc.assign(&alfa, EXT, want(FREE)).await.unwrap();
        assert_eq!(given.e164, "+244222000111");
        let second = svc.assign(&alfa, EXT, want(FREE)).await.unwrap_err();
        assert_eq!(second.kind, ErrorKind::Conflict);
        svc.release(&alfa, EXT).await.unwrap();
        svc.release(&alfa, EXT).await.unwrap();
        assert!(desk.held.lock().unwrap().is_empty());
        assert_eq!(svc.audit.entries().len(), 3);
    }
}
