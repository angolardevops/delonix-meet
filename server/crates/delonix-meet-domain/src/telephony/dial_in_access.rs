//! Que sala abre um PIN marcado ao telefone, consoante quem liga: de fora (por
//! um número), um ramal, ou a central de uma organização.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Uma sala de voz ACTIVA que um PIN abriu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceDoor {
    pub voice_room_id: Uuid,
    pub org_id: Uuid,
    pub room_code: String,
    pub media_backend: String,
}

/// O ramal que o FreeSWITCH autenticou por digest — a única identidade em que
/// uma chamada de ramal se pode apoiar para decidir alguma coisa (em que
/// organização se procura uma sala, por que troncos sai uma chamada).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedExtension {
    pub org_id: Uuid,
    pub org_slug: String,
    pub member_id: Option<Uuid>,
    pub extension_id: Uuid,
    /// O número curto do ramal dentro da organização.
    pub extension: String,
    pub label: String,
    pub person: Option<String>,
}

impl AuthenticatedExtension {
    /// O realm com que o digest foi feito é o domínio da organização do ramal:
    /// o HA1 só bate com esse.
    #[must_use]
    pub fn answers_for(&self, realm: &str, domain_suffix: &str) -> bool {
        let expected = format!("{}.{domain_suffix}", self.org_slug);
        realm.trim().eq_ignore_ascii_case(&expected)
    }

    /// O nome com que entra na sala: a pessoa, senão a etiqueta do ramal.
    #[must_use]
    pub fn spoken_name(&self, sip_username: &str) -> String {
        let person = self.person.clone().filter(|n| !n.trim().is_empty());
        let label = || Some(self.label.clone()).filter(|l| !l.trim().is_empty());
        person
            .or_else(label)
            .unwrap_or_else(|| format!("Ramal {sip_username}"))
    }
}

/// A sala de conferência por trás de um código.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conference {
    pub id: Uuid,
    /// Cifrada de ponta a ponta: a ponte não decifra, um telefone não entra.
    pub e2ee: bool,
}

#[async_trait]
pub trait DialInAccess: Send + Sync {
    /// A sala activa ligada a ESTE número com este PIN.
    async fn by_number(&self, number: &str, pin: &str) -> Result<Option<VoiceDoor>, DomainError>;
    /// As salas activas da organização com este PIN — duas chegam para saber
    /// que é ambíguo.
    async fn in_org(&self, org: Uuid, pin: &str) -> Result<Vec<VoiceDoor>, DomainError>;
    /// O código de uma sala de voz activa desta organização.
    async fn room_code(&self, org: Uuid, voice_room: Uuid) -> Result<Option<String>, DomainError>;
    /// O ramal ACTIVO com este utilizador SIP.
    async fn extension(
        &self,
        sip_username: &str,
    ) -> Result<Option<AuthenticatedExtension>, DomainError>;
    async fn conference(&self, code: &str) -> Result<Option<Conference>, DomainError>;
}

/// O que o atendimento pergunta ao resto da plataforma.
#[async_trait]
pub trait DialInGate: Send + Sync {
    async fn is_member(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError>;
    /// A organização de uma central que o bordo autenticou.
    async fn org_of_central(&self, domain: &str) -> Result<Option<Uuid>, DomainError>;
    /// Conta uma FALHA desta origem; `false` quando já são demais.
    fn count_failure(&self, origin: &str) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_extension_speaks_for_its_own_organization_only() {
        let mut ext = AuthenticatedExtension {
            org_id: Uuid::nil(),
            org_slug: "alfa".into(),
            member_id: None,
            extension_id: Uuid::nil(),
            extension: "1001".into(),
            label: "Recepção".into(),
            person: Some(" ".into()),
        };
        assert!(ext.answers_for(" ALFA.voz.ao ", "voz.ao"));
        assert!(!ext.answers_for("beta.voz.ao", "voz.ao"));
        assert_eq!(ext.spoken_name("alfa-1001"), "Recepção");
        ext.label.clear();
        assert_eq!(ext.spoken_name("alfa-1001"), "Ramal alfa-1001");
        ext.person = Some("Ana".into());
        assert_eq!(ext.spoken_name("alfa-1001"), "Ana");
    }
}
