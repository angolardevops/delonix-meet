//! Os ramais de uma organização e o intervalo de onde saem os números
//! automáticos (R276, R278).

use super::{
    extension::{is_meeting_access_number, is_short_number, SipServer},
    extension_pin::{is_valid_range, DEFAULT_RANGE_END, DEFAULT_RANGE_START, RANGE_MAX, RANGE_MIN},
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

const LABEL_MAX: usize = 80;

/// Um ramal, sem as credenciais dele.
#[derive(Debug, Clone)]
pub struct ExtensionRecord {
    pub id: Uuid,
    pub org_id: Uuid,
    /// `None` num ramal da empresa (recepção, sala, portaria).
    pub member_id: Option<Uuid>,
    pub member_username: Option<String>,
    pub member_email: Option<String>,
    pub extension: String,
    pub sip_username: String,
    pub label: String,
    pub active: bool,
    pub created_at: DateTime<Utc>,
    /// `unset`, `set` ou `locked`; o PIN nunca sai numa leitura.
    pub pin_state: String,
}

/// Sem `Debug`: leva credenciais, ainda que cifradas.
pub struct NewExtension {
    pub id: Uuid,
    pub org_id: Uuid,
    pub member_id: Option<Uuid>,
    pub extension: String,
    pub label: String,
    pub sip_username: String,
    pub password_hash: String,
    pub ha1_sealed: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inserted {
    Created,
    /// O número já é de outro ramal desta organização.
    NumberTaken,
    /// A pessoa já tem ramal.
    MemberHasOne,
    /// A conta SIP, única em toda a instalação, calhou repetida.
    AccountTaken,
}

/// O intervalo de onde saem os números automáticos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumberRange {
    pub start: u32,
    pub end: u32,
    /// Dar um ramal a quem entra na organização.
    pub auto_assign_on_join: bool,
}

impl Default for NumberRange {
    fn default() -> Self {
        Self {
            start: DEFAULT_RANGE_START,
            end: DEFAULT_RANGE_END,
            auto_assign_on_join: false,
        }
    }
}

pub fn ensure_range(start: u32, end: u32) -> Result<(), DomainError> {
    if is_valid_range(start, end) {
        return Ok(());
    }
    Err(DomainError::invalid(
        "ramais.range_invalid",
        format!(
            "o intervalo tem de estar entre {RANGE_MIN} e {RANGE_MAX}, com o início antes do fim"
        ),
    ))
}

/// O que a instalação reserva, e onde os softphones se ligam.
#[derive(Debug, Clone, Default)]
pub struct NumberingPolicy {
    /// O número que qualquer ramal marca para entrar numa reunião (R273).
    pub meeting_access_number: String,
    pub emergency_numbers: Vec<String>,
    pub sip_server: Option<SipServer>,
}

impl NumberingPolicy {
    /// O número pode ser de um ramal. Quem marca o de acesso cai no IVR da sala,
    /// e quem marca o 112 sai para a rede pública: um ramal com um deles nunca
    /// tocava.
    pub fn ensure_assignable(&self, number: &str) -> Result<(), DomainError> {
        let reserved = |message| Err(DomainError::conflict("ramais.extension_reserved", message));
        if !is_short_number(number) {
            return Err(DomainError::invalid(
                "invalid_argument",
                "extensão deve ter entre 3 e 5 dígitos",
            ));
        }
        if is_meeting_access_number(number, &self.meeting_access_number) {
            return reserved(format!(
                "o número {number} está reservado para entrar em reuniões"
            ));
        }
        if self.emergency_numbers.iter().any(|n| n == number) {
            return reserved(format!("o número {number} é um número de emergência"));
        }
        Ok(())
    }
}

#[must_use]
pub fn label(text: &str) -> String {
    text.trim().chars().take(LABEL_MAX).collect()
}

/// Um ramal sem pessoa só se reconhece pela etiqueta.
pub fn ensure_recognisable(member: Option<Uuid>, label: &str) -> Result<(), DomainError> {
    if member.is_some() || !label.is_empty() {
        return Ok(());
    }
    Err(DomainError::invalid(
        "ramais.label_required",
        "um ramal da empresa precisa de uma etiqueta (recepção, sala, portaria)",
    ))
}

#[async_trait]
pub trait ExtensionRepository: Send + Sync {
    /// Por número.
    async fn list(&self, org: Uuid) -> Result<Vec<ExtensionRecord>, DomainError>;
    async fn get(&self, org: Uuid, id: Uuid) -> Result<Option<ExtensionRecord>, DomainError>;
    async fn insert(&self, new: &NewExtension) -> Result<Inserted, DomainError>;
    /// `None` não mexe.
    async fn update(
        &self,
        org: Uuid,
        id: Uuid,
        label: Option<&str>,
        active: Option<bool>,
    ) -> Result<(), DomainError>;
    /// Troca a credencial SIP e anula os bilhetes de configuração por usar: um
    /// QR ainda por ler trocá-la-ia outra vez (R278).
    async fn replace_password(
        &self,
        org: Uuid,
        id: Uuid,
        password_hash: &str,
        ha1_sealed: &str,
    ) -> Result<(), DomainError>;
    async fn delete(&self, org: Uuid, id: Uuid) -> Result<(), DomainError>;
    /// Os números em uso e de quem são.
    async fn numbers(&self, org: Uuid) -> Result<Vec<(String, Option<Uuid>)>, DomainError>;
    /// `None` se a organização nunca escolheu um intervalo.
    async fn range(&self, org: Uuid) -> Result<Option<NumberRange>, DomainError>;
    /// `auto_assign` omisso mantém o que está gravado; devolve o que ficou.
    async fn save_range(
        &self,
        org: Uuid,
        start: u32,
        end: u32,
        auto_assign: Option<bool>,
    ) -> Result<bool, DomainError>;
}

/// Uma password SIP nova, em claro e em Argon2. Sem `Debug`.
pub struct SipPassword {
    pub plain: String,
    pub hash: String,
}

/// As credenciais SIP de um ramal.
#[async_trait]
pub trait SipCredentials: Send + Sync {
    /// Caro (Argon2): uma vez por ramal, e não por número tentado.
    fn new_password(&self) -> Result<SipPassword, DomainError>;
    fn new_account(&self) -> String;
    /// O HA1 do digest, cifrado e amarrado a ESTE ramal.
    fn seal_ha1(
        &self,
        extension: Uuid,
        account: &str,
        domain: &str,
        password: &SipPassword,
    ) -> Result<String, DomainError>;
    async fn domain(&self, org: Uuid) -> Result<String, DomainError>;
}

/// Quem pertence à organização.
#[async_trait]
pub trait Workforce: Send + Sync {
    async fn is_member(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError>;
    /// Ocupa lugar: activo, humano e não convidado externo.
    async fn holds_seat(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError>;
    /// As pessoas activas, por nome.
    async fn active_people(&self, org: Uuid) -> Result<Vec<(Uuid, String)>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_and_malformed_numbers_belong_to_nobody() {
        let policy = NumberingPolicy {
            meeting_access_number: "8000".into(),
            emergency_numbers: vec!["112".into()],
            sip_server: None,
        };
        for ok in ["101", "12345", "99999"] {
            assert!(policy.ensure_assignable(ok).is_ok());
        }
        for bad in ["", "12", "123456", "10a", "+101", " 101"] {
            let refused = policy.ensure_assignable(bad).unwrap_err();
            assert_eq!(refused.code, "invalid_argument");
        }
        for reserved in ["8000", "112"] {
            let refused = policy.ensure_assignable(reserved).unwrap_err();
            assert_eq!(refused.code, "ramais.extension_reserved");
        }
    }

    #[test]
    fn a_company_extension_needs_a_name() {
        assert!(ensure_recognisable(None, &label("  ")).is_err());
        assert!(ensure_recognisable(None, &label(" Recepção ")).is_ok());
        assert!(ensure_recognisable(Some(Uuid::nil()), "").is_ok());
    }

    #[test]
    fn a_range_is_three_to_five_digits_and_in_order() {
        assert!(ensure_range(1000, 1999).is_ok());
        for (start, end) in [(99, 200), (2000, 1000), (1000, 100_000)] {
            assert!(ensure_range(start, end).is_err());
        }
    }
}
