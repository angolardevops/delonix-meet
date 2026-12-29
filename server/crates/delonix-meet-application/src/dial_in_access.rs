//! Casos de uso do atendimento: um PIN abre uma sala, ou não abre nenhuma.
//!
//! Todas as recusas são iguais para quem liga (não encontrado), e só as FALHAS
//! contam para o travão: quem marca o PIN certo nunca é penalizado.

use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::dial_in_access::{AuthenticatedExtension, DialInAccess, DialInGate, VoiceDoor},
};
use uuid::Uuid;

pub struct DialInAccessService<R, G> {
    pub doors: R,
    pub gate: G,
    /// O domínio SIP de uma organização é `<slug>.<sufixo>`.
    pub domain_suffix: String,
}

impl<R: DialInAccess, G: DialInGate> DialInAccessService<R, G> {
    fn refuse(&self, origin: &str) -> DomainError {
        if self.gate.count_failure(origin) {
            return not_found();
        }
        tracing::warn!(origem = %origin, "possível brute-force de PIN no atendimento — a bloquear");
        let kind = ErrorKind::ResourceExhausted;
        DomainError::new(kind, "rate_limited", "too many requests")
    }

    /// De fora, por um número: só salas ligadas a ESSE número.
    pub async fn by_number(&self, number: &str, pin: &str) -> Result<VoiceDoor, DomainError> {
        let number = number.trim();
        let door = self.doors.by_number(number, pin.trim()).await?;
        door.ok_or_else(|| self.refuse(number))
    }

    /// O ramal ACTIVO com este utilizador SIP, se o realm com que o FreeSWITCH
    /// o autenticou for o domínio da organização dele. Um par que não existe
    /// não veio de um INVITE autenticado. Nunca o `From`.
    pub async fn authenticated_extension(
        &self,
        sip_username: &str,
        realm: &str,
    ) -> Result<Option<AuthenticatedExtension>, DomainError> {
        let found = self.doors.extension(sip_username.trim()).await?;
        Ok(found.filter(|ext| ext.answers_for(realm, &self.domain_suffix)))
    }

    /// O ramal de uma pessoa arquivada deixa de valer; um ramal da empresa
    /// (R276) não tem pessoa — vale enquanto estiver activo.
    pub async fn owner_is_active(&self, ext: &AuthenticatedExtension) -> Result<bool, DomainError> {
        match ext.member_id {
            Some(member) => self.gate.is_member(ext.org_id, member).await,
            None => Ok(true),
        }
    }

    /// O PIN é único por (número, sala activa), não por organização: com dois
    /// números, duas salas podem ter o mesmo. Sem número não há como
    /// desempatar, e recusa-se em vez de escolher uma.
    async fn only_door(&self, org: Uuid, pin: &str) -> Result<Option<VoiceDoor>, DomainError> {
        let mut doors = self.doors.in_org(org, pin.trim()).await?;
        if doors.len() > 1 {
            tracing::warn!(org_id = %org, "PIN em duas salas de voz activas da mesma org — recusado a quem liga sem DID");
            return Ok(None);
        }
        Ok(doors.pop())
    }

    /// Um ramal autenticado: só salas da SUA organização. O aparelho já se
    /// identificou, não se pede PIN pessoal.
    pub async fn by_extension(
        &self,
        sip_username: &str,
        realm: &str,
        pin: &str,
    ) -> Result<(VoiceDoor, AuthenticatedExtension), DomainError> {
        let origin = format!("ramal:{}", sip_username.trim());
        let ext = self.authenticated_extension(sip_username, realm).await?;
        let ext = ext.ok_or_else(|| self.refuse(&origin))?;
        if !self.owner_is_active(&ext).await? {
            return Err(self.refuse(&origin));
        }
        let door = self.only_door(ext.org_id, pin).await?;
        Ok((door.ok_or_else(|| self.refuse(&origin))?, ext))
    }

    /// A central de uma organização, autenticada no bordo (ADR-0016): só salas
    /// da organização dona do domínio, nunca de uma que o pedido escolha.
    pub async fn by_central(&self, domain: &str, pin: &str) -> Result<VoiceDoor, DomainError> {
        let domain = domain.trim().to_ascii_lowercase();
        let origin = format!("central:{domain}");
        let org = self.gate.org_of_central(&domain).await?;
        let org = org.ok_or_else(|| self.refuse(&origin))?;
        let door = self.only_door(org, pin).await?;
        door.ok_or_else(|| self.refuse(&origin))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::telephony::dial_in_access::Conference;
    use std::sync::Mutex;

    const ALFA: Uuid = Uuid::from_u128(1);
    const BETA: Uuid = Uuid::from_u128(2);
    const ANA: Uuid = Uuid::from_u128(7);
    const GONE: Uuid = Uuid::from_u128(8);

    /// Duas organizações; a Alfa tem um PIN repetido em dois números.
    #[derive(Default)]
    struct Desk {
        failures: Mutex<Vec<String>>,
    }

    fn door(org: Uuid, code: &str) -> VoiceDoor {
        VoiceDoor {
            voice_room_id: Uuid::nil(),
            org_id: org,
            room_code: code.into(),
            media_backend: "freeswitch".into(),
        }
    }

    #[async_trait::async_trait]
    impl DialInAccess for &Desk {
        async fn by_number(&self, n: &str, pin: &str) -> Result<Option<VoiceDoor>, DomainError> {
            Ok(((n, pin) == ("+244222000111", "482913")).then(|| door(ALFA, "alfa-1")))
        }
        async fn in_org(&self, org: Uuid, pin: &str) -> Result<Vec<VoiceDoor>, DomainError> {
            Ok(match (org, pin) {
                (ALFA, "482913") => vec![door(ALFA, "alfa-1")],
                (ALFA, "777888") => vec![door(ALFA, "alfa-1"), door(ALFA, "alfa-2")],
                (BETA, "123987") => vec![door(BETA, "beta-1")],
                _ => vec![],
            })
        }
        async fn room_code(&self, _: Uuid, _: Uuid) -> Result<Option<String>, DomainError> {
            Ok(None)
        }
        async fn extension(
            &self,
            user: &str,
        ) -> Result<Option<AuthenticatedExtension>, DomainError> {
            let member_id = match user {
                "alfa-1001" => Some(ANA),
                "alfa-1002" => Some(GONE),
                "alfa-1003" => None,
                _ => return Ok(None),
            };
            Ok(Some(AuthenticatedExtension {
                org_id: ALFA,
                org_slug: "alfa".into(),
                member_id,
                extension_id: Uuid::nil(),
                extension: "1001".into(),
                label: String::new(),
                person: None,
            }))
        }
        async fn conference(&self, _: &str) -> Result<Option<Conference>, DomainError> {
            Ok(None)
        }
    }

    #[async_trait::async_trait]
    impl DialInGate for &Desk {
        async fn is_member(&self, _: Uuid, user: Uuid) -> Result<bool, DomainError> {
            Ok(user == ANA)
        }
        async fn org_of_central(&self, domain: &str) -> Result<Option<Uuid>, DomainError> {
            Ok((domain == "beta.voz.ao").then_some(BETA))
        }
        fn count_failure(&self, origin: &str) -> bool {
            let mut failures = self.failures.lock().unwrap();
            failures.push(origin.into());
            failures.iter().filter(|f| *f == origin).count() <= 2
        }
    }

    fn service(desk: &Desk) -> DialInAccessService<&Desk, &Desk> {
        DialInAccessService {
            doors: desk,
            gate: desk,
            domain_suffix: "voz.ao".into(),
        }
    }

    #[tokio::test]
    async fn only_wrong_pins_count_and_then_the_number_is_held() {
        let desk = Desk::default();
        let svc = service(&desk);
        for _ in 0..5 {
            let open = svc.by_number(" +244222000111 ", " 482913 ").await;
            assert_eq!(open.unwrap().room_code, "alfa-1");
        }
        assert!(desk.failures.lock().unwrap().is_empty());
        let mut kinds = vec![];
        for _ in 0..3 {
            let refused = svc.by_number("+244222000111", "000000").await;
            kinds.push(refused.unwrap_err().kind);
        }
        let (missing, held) = (ErrorKind::NotFound, ErrorKind::ResourceExhausted);
        assert_eq!(kinds, [missing, missing, held]);
    }

    #[tokio::test]
    async fn an_extension_opens_only_rooms_of_its_house() {
        let desk = Desk::default();
        let svc = service(&desk);
        for user in ["alfa-1001", "alfa-1003"] {
            let open = svc.by_extension(user, "alfa.voz.ao", "482913").await;
            assert_eq!(open.unwrap().0.org_id, ALFA, "{user}");
        }
        for (user, realm, pin) in [
            ("alfa-1001", "alfa.voz.ao", "123987"),
            ("alfa-1001", "beta.voz.ao", "482913"),
            ("alfa-1002", "alfa.voz.ao", "482913"),
            ("ninguem", "alfa.voz.ao", "482913"),
            ("alfa-1003", "alfa.voz.ao", "777888"),
        ] {
            let refused = svc.by_extension(user, realm, pin).await;
            assert_eq!(
                refused.unwrap_err().kind,
                ErrorKind::NotFound,
                "{user} {pin}"
            );
        }
        assert_eq!(desk.failures.lock().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn a_pbx_opens_only_rooms_of_the_domain_it_proved() {
        let desk = Desk::default();
        let svc = service(&desk);
        let open = svc.by_central(" BETA.voz.ao ", "123987").await.unwrap();
        assert_eq!(open.org_id, BETA);
        for (domain, pin) in [("beta.voz.ao", "482913"), ("outra.voz.ao", "123987")] {
            assert!(svc.by_central(domain, pin).await.is_err(), "{domain}");
        }
        let failures = desk.failures.lock().unwrap();
        assert_eq!(*failures, ["central:beta.voz.ao", "central:outra.voz.ao"]);
    }
}
