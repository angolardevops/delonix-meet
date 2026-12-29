//! Para onde vai uma chamada: o número público de um ramal, e o que um ramal
//! marca.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Um número público, visto por quem o quer dar a um ramal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicNumber {
    /// `None`: do conjunto partilhado.
    pub org_id: Option<Uuid>,
    pub active: bool,
    pub extension_id: Option<Uuid>,
    pub e164: String,
}

impl PublicNumber {
    /// Um número partilhado está disponível para todas as organizações por
    /// definição; prendê-lo a UM ramal de UMA quebrava essa promessa.
    pub fn ensure_assignable(&self, org: Uuid) -> Result<(), DomainError> {
        let invalid = |message| Err(DomainError::invalid("invalid_argument", message));
        if !self.active {
            return invalid("DID inactivo");
        }
        if self.org_id != Some(org) {
            return invalid(
                "só um DID dedicado a esta organização pode ser atribuído a um ramal dela \
                 — números do pool partilhado ficam disponíveis para todas as orgs",
            );
        }
        if self.extension_id.is_some() {
            let message = "este número já está atribuído a outro ramal";
            return Err(DomainError::conflict("conflict", message));
        }
        Ok(())
    }
}

/// As duas formas de um número: os guardados levam sempre `+`, os que chegam da
/// rede nem sempre.
#[must_use]
pub fn number_forms(dialed: &str) -> [String; 2] {
    let digits = dialed.trim_start_matches('+');
    let with_plus = match dialed.starts_with('+') {
        true => dialed.to_string(),
        false => format!("+{dialed}"),
    };
    [with_plus, digits.to_string()]
}

/// Para onde vai o que um ramal marcou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// O atendimento das reuniões.
    MeetingAccess,
    /// Um ramal da mesma organização (o utilizador SIP dele).
    Extension(String),
    /// A rede pública, pelo plano de marcação da organização que PAGA: a do
    /// ramal autenticado, nunca a que o pedido disser.
    Outbound { org_id: Uuid, extension: String },
}

/// Um ramal por trás de um número público.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectExtension {
    pub sip_username: String,
    pub org_id: Uuid,
}

#[async_trait]
pub trait ExtensionRouting: Send + Sync {
    async fn extension_exists(&self, org: Uuid, id: Uuid) -> Result<bool, DomainError>;
    async fn number(&self, id: Uuid) -> Result<Option<PublicNumber>, DomainError>;
    /// O número serve uma sala de voz activa.
    async fn number_in_a_room(&self, id: Uuid) -> Result<bool, DomainError>;
    /// `false` se o ramal ganhou outro número entretanto.
    async fn assign(&self, extension: Uuid, number: Uuid) -> Result<bool, DomainError>;
    async fn release(&self, extension: Uuid) -> Result<(), DomainError>;
    /// O utilizador SIP do ramal ACTIVO com este número curto.
    async fn sip_username(&self, org: Uuid, extension: &str)
        -> Result<Option<String>, DomainError>;
    /// O ramal ACTIVO atrás de um número público ACTIVO.
    async fn behind(&self, e164: &str) -> Result<Option<DirectExtension>, DomainError>;
    /// O id e a credencial (cifrada) de um ramal ACTIVO.
    async fn sealed_credential(
        &self,
        org: Uuid,
        sip_username: &str,
    ) -> Result<Option<(Uuid, String)>, DomainError>;
    /// Quantos ramais têm este número curto, em todas as organizações.
    async fn holders_of(&self, extension: &str) -> Result<i64, DomainError>;
    async fn org_slug(&self, org: Uuid) -> Result<Option<String>, DomainError>;
    async fn org_by_slug(&self, slug: &str) -> Result<Option<Uuid>, DomainError>;
}

/// O plano de marcação de uma organização.
#[async_trait]
pub trait OutboundPlan: Send + Sync {
    /// O número sai por um tronco. `Err`: o plano não o reconhece.
    async fn leaves(&self, org: Uuid, number: &str) -> Result<bool, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_free_number_of_the_house_goes_to_an_extension() {
        let org = Uuid::from_u128(1);
        let free = PublicNumber {
            org_id: Some(org),
            active: true,
            extension_id: None,
            e164: "+244222000111".into(),
        };
        assert!(free.ensure_assignable(org).is_ok());
        let refused = |n: PublicNumber| n.ensure_assignable(org).unwrap_err().message;
        let shared = PublicNumber {
            org_id: None,
            ..free.clone()
        };
        assert!(refused(shared).starts_with("só um DID dedicado"));
        let off = PublicNumber {
            active: false,
            ..free.clone()
        };
        assert_eq!(refused(off), "DID inactivo");
        let taken = PublicNumber {
            extension_id: Some(org),
            ..free
        };
        assert!(refused(taken).contains("outro ramal"));
    }

    #[test]
    fn a_number_is_looked_up_with_and_without_the_plus() {
        for dialed in ["+244222000111", "244222000111"] {
            assert_eq!(number_forms(dialed), ["+244222000111", "244222000111"]);
        }
    }
}
