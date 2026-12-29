//! O PIN de um ramal e o bilhete que configura um softphone: quem os pede e de
//! quem são (R276, R278).

use super::extension_pin::pin_refusal;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Um ramal, visto por quem lhe mexe no PIN. O PIN nunca vem: só o estado.
#[derive(Debug, Clone)]
pub struct ExtensionSeat {
    pub id: Uuid,
    pub extension: String,
    pub label: String,
    pub active: bool,
    /// Sem pessoa: recepção, sala, portaria.
    pub company_owned: bool,
    /// `unset`, `set` ou `locked`.
    pub pin_state: String,
}

impl ExtensionSeat {
    /// O PIN de um ramal de pessoa não se define nem se vê por terceiros.
    pub fn ensure_company_owned(&self) -> Result<(), DomainError> {
        if self.company_owned {
            return Ok(());
        }
        Err(DomainError::conflict(
            "ramais.pin_belongs_to_member",
            "o PIN de um ramal de pessoa é dela: limpa-o, e ela gera um novo na sua área",
        ))
    }

    pub fn ensure_active(&self) -> Result<(), DomainError> {
        if self.active {
            return Ok(());
        }
        Err(DomainError::precondition(
            "ramais.extension_inactive",
            "o ramal está inactivo: active-o antes de configurar um aparelho",
        ))
    }
}

/// As recusas, para um PIN escolhido por uma pessoa.
pub fn ensure_chosen_pin(pin: &str, extension: &str) -> Result<(), DomainError> {
    match pin_refusal(pin, extension) {
        None => Ok(()),
        Some(r) => Err(DomainError::invalid(r.code(), r.message())),
    }
}

/// Para onde um QR leva o aparelho. Faltando um dos dois, não se emite nada.
#[derive(Debug, Clone, Default)]
pub struct ProvisioningTargets {
    /// Há um servidor SIP público onde o aparelho se registe.
    pub sip_server: bool,
    /// O endereço https do resgate, ao qual só falta o bilhete.
    pub redeem_url: Option<String>,
}

impl ProvisioningTargets {
    pub fn redeem_url(&self) -> Result<&str, DomainError> {
        if !self.sip_server {
            return Err(DomainError::precondition(
                "ramais.sip_server_missing",
                "a instalação não tem o endereço público do servidor SIP \
                 (VOICE_RAMAIS_PUBLIC_HOST): um QR não levaria o aparelho a lado nenhum",
            ));
        }
        self.redeem_url.as_deref().ok_or_else(|| {
            DomainError::precondition(
                "ramais.public_url_missing",
                "a instalação não tem um endereço https público (CORS_ORIGINS): \
                 o telefone não conseguiria descarregar a configuração",
            )
        })
    }
}

/// O que se guarda de um bilhete: o resumo, nunca o próprio.
#[derive(Debug, Clone)]
pub struct NewTicket {
    pub org_id: Uuid,
    pub extension_id: Uuid,
    pub token_hash: String,
    pub created_by: Uuid,
    pub expires_at: DateTime<Utc>,
}

#[async_trait]
pub trait ExtensionAccessRepository: Send + Sync {
    /// O ramal da pessoa nesta organização.
    async fn of_member(
        &self,
        org: Uuid,
        member: Uuid,
    ) -> Result<Option<ExtensionSeat>, DomainError>;
    async fn find(&self, org: Uuid, id: Uuid) -> Result<Option<ExtensionSeat>, DomainError>;
    /// Um PIN novo começa do zero: levanta qualquer bloqueio.
    async fn store_pin(&self, org: Uuid, id: Uuid, pin_hash: &str) -> Result<(), DomainError>;
    async fn clear_pin(&self, org: Uuid, id: Uuid) -> Result<(), DomainError>;
    /// Um bilhete vivo por ramal: o QR anterior deixa de servir.
    async fn replace_ticket(&self, ticket: &NewTicket) -> Result<(), DomainError>;
}

/// Um bilhete por usar. Sem `Debug`: o texto É a credencial.
pub struct TicketToken {
    pub plain: String,
    pub hash: String,
}

pub trait ExtensionSecrets: Send + Sync {
    /// Seis dígitos sorteados que passam as recusas de `extension_pin`.
    fn new_pin(&self, extension: &str) -> String;
    fn hash_pin(&self, pin: &str) -> Result<String, DomainError>;
    fn new_ticket(&self) -> TicketToken;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_pin_meets_the_same_refusals_as_a_generated_one() {
        assert!(ensure_chosen_pin("482913", "1234").is_ok());
        for bad in ["111111", "123456", "654321", "001234", "12345", "abcdef"] {
            assert!(ensure_chosen_pin(bad, "1234").is_err(), "{bad}");
        }
    }

    #[test]
    fn a_qr_needs_both_a_sip_server_and_a_public_address() {
        let mut targets = ProvisioningTargets::default();
        let code = |t: &ProvisioningTargets| t.redeem_url().unwrap_err().code;
        assert_eq!(code(&targets), "ramais.sip_server_missing");
        targets.sip_server = true;
        assert_eq!(code(&targets), "ramais.public_url_missing");
        targets.redeem_url = Some("https://meet.exemplo.ao/x/".into());
        assert!(targets.redeem_url().is_ok());
    }
}
