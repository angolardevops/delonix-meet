//! Os convites para uma organização. O token é a credencial: só existe na
//! resposta que o cria, e guarda-se o hash.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::entry_rules::{domain_allowed, EntryRules};
use crate::identity::authorization::SystemRole;

pub use crate::identity::api_key::RepositoryError;

const PREFIX_LEN: usize = 8;
const MAX_INVITE_HOURS: i64 = 24 * 30;

/// Uma semana.
pub const DEFAULT_INVITE_HOURS: i64 = 168;
pub const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

#[must_use]
pub fn new_token(delivery: &str) -> String {
    if delivery == "code" {
        let bytes: [u8; 10] = delonix_meet_core::crypto::random_bytes();
        bytes
            .iter()
            .map(|b| CODE_ALPHABET[*b as usize % CODE_ALPHABET.len()] as char)
            .collect()
    } else {
        delonix_meet_core::crypto::prefixed_token("dlxi_")
    }
}

#[must_use]
pub fn token_hash(token: &str) -> String {
    delonix_meet_core::crypto::sha256_hex(token.trim().to_uppercase_if_code())
}

trait CodeNorm {
    fn to_uppercase_if_code(&self) -> String;
}
impl CodeNorm for str {
    /// Os códigos curtos escrevem-se à mão: sem maiúsculas nem hífenes.
    fn to_uppercase_if_code(&self) -> String {
        if self.starts_with("dlxi_") {
            self.to_string()
        } else {
            self.replace('-', "").to_uppercase()
        }
    }
}

#[derive(Debug, Clone)]
pub struct Invitation {
    pub id: Uuid,
    pub org_id: Uuid,
    pub email: String,
    pub role_id: Uuid,
    pub role_name: String,
    pub department_id: Option<Uuid>,
    pub department_name: Option<String>,
    pub external: bool,
    pub delivery: String,
    pub token_prefix: String,
    pub status: String,
    pub expires_at: DateTime<Utc>,
    pub invited_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub resent_at: Option<DateTime<Utc>>,
    pub accepted_at: Option<DateTime<Utc>>,
}

impl Invitation {
    /// Quem só gere um departamento não vê nem mexe nos convites dos outros.
    pub fn ensure_within(&self, department: Option<Uuid>) -> Result<(), DomainError> {
        if department.is_some_and(|d| self.department_id != Some(d)) {
            return Err(super::directory::outside_department());
        }
        Ok(())
    }

    pub fn ensure_resendable(&self) -> Result<(), DomainError> {
        if matches!(self.status.as_str(), "pending" | "expired") {
            return Ok(());
        }
        Err(DomainError::conflict(
            "invitation.not_pending",
            "só se reenvia um convite pendente ou expirado",
        ))
    }
}

#[must_use]
pub fn not_pending() -> DomainError {
    DomainError::conflict("invitation.not_pending", "o convite já não está pendente")
}

/// O estado pedido na lista; omisso são os pendentes.
pub fn status_filter(raw: Option<String>) -> Result<String, DomainError> {
    let status = raw.unwrap_or_else(|| "pending".into());
    if !matches!(
        status.as_str(),
        "pending" | "accepted" | "revoked" | "expired" | "all"
    ) {
        return Err(
            DomainError::invalid("invitation.invalid_status", "estado desconhecido")
                .with_field("status", "pending | accepted | revoked | expired | all"),
        );
    }
    Ok(status)
}

/// O que se guarda de um token.
pub struct StoredToken {
    pub hash: String,
    /// Para o reconhecer na consola.
    pub prefix: String,
}

impl StoredToken {
    #[must_use]
    pub fn of(token: &str) -> Self {
        Self {
            hash: token_hash(token),
            prefix: token.chars().take(PREFIX_LEN).collect(),
        }
    }
}

/// A última linha mostrada, por data de criação.
#[derive(Debug, Clone, Copy)]
pub struct InvitationPosition {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

pub struct InvitationSearch {
    pub status: String,
    pub department_id: Option<Uuid>,
    pub after: Option<InvitationPosition>,
    pub limit: i64,
}

#[async_trait]
pub trait InvitationRepository: Send + Sync {
    async fn list(
        &self,
        org_id: Uuid,
        search: &InvitationSearch,
    ) -> Result<Vec<Invitation>, RepositoryError>;
    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<Invitation>, RepositoryError>;
    /// O papel existe na organização? A chave só existe nos de sistema.
    async fn role(
        &self,
        org_id: Uuid,
        role_id: Uuid,
    ) -> Result<Option<InvitedRole>, RepositoryError>;
    async fn has_department(&self, org_id: Uuid, id: Uuid) -> Result<bool, RepositoryError>;
    async fn org_domain(&self, org_id: Uuid) -> Result<String, RepositoryError>;
    /// Quantos convidados externos por mês o papel permite. `None`: sem tecto.
    async fn guest_limit(&self, role_id: Uuid) -> Result<Option<i32>, RepositoryError>;
    async fn guests_invited_this_month(
        &self,
        org_id: Uuid,
        by: Uuid,
    ) -> Result<i64, RepositoryError>;
    /// Um pendente para o mesmo correio é `invitation.already_pending`; um que
    /// já passou do prazo não conta.
    async fn insert(&self, new: &NewInvitation) -> Result<Uuid, DomainError>;
    /// `false`: já não estava pendente.
    async fn revoke(&self, org_id: Uuid, id: Uuid) -> Result<bool, RepositoryError>;
    /// Troca o token e a validade. `false`: já não estava pendente.
    async fn rotate(
        &self,
        org_id: Uuid,
        id: Uuid,
        token: &StoredToken,
        hours: i64,
    ) -> Result<bool, RepositoryError>;
    /// Muda o papel e o departamento de um pendente. `false`: nada mudou, ou o
    /// papel não se convida.
    async fn retarget(
        &self,
        org_id: Uuid,
        id: Uuid,
        role_id: Uuid,
        department_id: Option<Uuid>,
    ) -> Result<bool, DomainError>;
    /// Passa a `expired` os pendentes fora de prazo; devolve quantos.
    async fn expire_overdue(&self) -> Result<u64, RepositoryError>;
}

/// O papel que se dá a quem é convidado.
#[derive(Debug, Clone)]
pub struct InvitedRole {
    pub system_key: Option<String>,
}

impl InvitedRole {
    #[must_use]
    pub fn is_external_guest(&self) -> bool {
        self.system_key.as_deref() == Some(SystemRole::ExternalGuest.key())
    }

    pub fn ensure_invitable(&self) -> Result<(), DomainError> {
        if self.system_key.as_deref() == Some(SystemRole::Owner.key()) {
            return Err(DomainError::precondition(
                "invitation.owner_forbidden",
                "não se convida alguém como Proprietário — atribui-se depois de entrar",
            ));
        }
        Ok(())
    }
}

/// Um convite pronto a gravar.
pub struct NewInvitation {
    pub org_id: Uuid,
    pub email: String,
    pub role_id: Uuid,
    pub department_id: Option<Uuid>,
    pub external: bool,
    pub delivery: String,
    pub token: StoredToken,
    pub hours: i64,
    pub invited_by: Uuid,
}

/// O correio, normalizado.
pub fn validate_email(raw: &str) -> Result<String, DomainError> {
    use crate::identity::validation;
    let email = validation::normalize_email(raw);
    validation::validate_email(&email).map_err(|m| {
        DomainError::invalid("invitation.invalid_email", m).with_field("email", "correio válido")
    })?;
    Ok(email)
}

pub fn validate_delivery(delivery: &str) -> Result<(), DomainError> {
    if matches!(delivery, "link" | "code") {
        return Ok(());
    }
    Err(
        DomainError::invalid("invitation.invalid_delivery", "delivery é link ou code")
            .with_field("delivery", "link | code"),
    )
}

/// Uma pessoa da organização tem de ter correio de um domínio aprovado; um
/// convidado externo não.
pub fn ensure_domain(email: &str, rules: &EntryRules, org_domain: &str) -> Result<(), DomainError> {
    if domain_allowed(email, &rules.approved_domains, org_domain) {
        return Ok(());
    }
    Err(DomainError::precondition(
        "invitation.domain_not_approved",
        "o domínio do correio não está nos domínios aprovados — convide como convidado externo",
    )
    .with_field("email", "domínio aprovado"))
}

/// Limite mensal do papel de quem convida (ADR-0008 §8).
pub fn ensure_guest_quota(used: i64, limit: i32) -> Result<(), DomainError> {
    if used < i64::from(limit) {
        return Ok(());
    }
    Err(DomainError::precondition(
        "role.external_guest_limit_reached",
        format!("o seu papel permite {limit} convidados externos por mês"),
    ))
}

/// A validade pedida, ou a de omissão.
pub fn validity_hours(
    asked: Option<i64>,
    external: bool,
    rules: &EntryRules,
) -> Result<i64, DomainError> {
    match asked {
        Some(h) if !(1..=MAX_INVITE_HOURS).contains(&h) => Err(DomainError::invalid(
            "invitation.invalid_expiry",
            "expires_in_hours é 1–720",
        )
        .with_field("expires_in_hours", "1–720")),
        Some(h) => Ok(h),
        None if external => Ok(i64::from(rules.external_guest_ttl_hours)),
        None => Ok(DEFAULT_INVITE_HOURS),
    }
}

/// O que a organização sabe de quem convida e de quem é convidado.
#[async_trait]
pub trait InvitingAuthority: Send + Sync {
    /// Sem escalada: ninguém dá um papel acima do seu (ADR-0008 §5).
    async fn ensure_can_assign(
        &self,
        org_id: Uuid,
        actor: Uuid,
        role_id: Uuid,
    ) -> Result<(), DomainError>;
    async fn is_active_member(&self, org_id: Uuid, email: &str) -> Result<bool, DomainError>;
    async fn role_of(&self, org_id: Uuid, user_id: Uuid) -> Result<Option<Uuid>, DomainError>;
}

/// Um convite pendente, já preso pela transacção que o aceita.
#[derive(Debug, Clone)]
pub struct PendingInvitation {
    pub id: Uuid,
    pub org_id: Uuid,
    pub email: String,
    pub role_id: Uuid,
    pub department_id: Option<Uuid>,
    pub external: bool,
    pub delivery: String,
    pub expires_at: DateTime<Utc>,
}

impl PendingInvitation {
    pub fn ensure_fresh(&self, now: DateTime<Utc>) -> Result<(), DomainError> {
        if self.expires_at > now {
            return Ok(());
        }
        Err(DomainError::precondition(
            "invitation.expired",
            "o convite expirou — peça que o reenviem",
        ))
    }

    /// O token é a credencial; o correio da sessão tem de ser o do convite como
    /// defesa em profundidade.
    pub fn ensure_addressed_to(&self, email: &str) -> Result<(), DomainError> {
        if email.eq_ignore_ascii_case(&self.email) {
            return Ok(());
        }
        Err(DomainError::forbidden("invitation.email_mismatch")
            .with_message("o convite é para outro correio"))
    }

    /// Como a pessoa entrou, na pertença.
    #[must_use]
    pub fn origin(&self) -> &'static str {
        if self.delivery == "code" {
            "code"
        } else {
            "invitation"
        }
    }
}

#[must_use]
pub fn not_found() -> DomainError {
    DomainError::not_found("invitation.not_found")
}

/// Um convite aceite. `access_expires_at` só existe num convidado externo.
#[derive(Debug, Clone)]
pub struct AcceptedInvitation {
    pub id: Uuid,
    pub org_id: Uuid,
    pub role_id: Uuid,
    pub department_id: Option<Uuid>,
    pub access_expires_at: Option<DateTime<Utc>>,
}

#[async_trait]
pub trait InvitationAcceptance: Send + Sync {
    /// Usa o convite e activa a pertença, tudo ou nada. Uso único: dois pedidos
    /// com o mesmo token nunca entram os dois.
    async fn accept(
        &self,
        token_hash: &str,
        user_id: Uuid,
    ) -> Result<AcceptedInvitation, DomainError>;
}

/// O que se prepara para quem acaba de entrar.
#[async_trait]
pub trait MemberOnboarding: Send + Sync {
    async fn on_join(&self, org_id: Uuid, user_id: Uuid);
}

/// O convite por correio. Nunca falha: devolve o canal por que foi.
#[async_trait]
pub trait InvitationMailer: Send + Sync {
    async fn send(&self, invitation: &Invitation, token: &str, hours: i64) -> &'static str;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn pending() -> PendingInvitation {
        PendingInvitation {
            id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            email: "ana@kaeso.ao".into(),
            role_id: Uuid::new_v4(),
            department_id: None,
            external: false,
            delivery: "link".into(),
            expires_at: Utc::now(),
        }
    }

    #[test]
    fn a_pending_invitation_serves_its_address_until_it_expires() {
        let i = pending();
        assert!(i.ensure_fresh(i.expires_at - Duration::seconds(1)).is_ok());
        let late = i.ensure_fresh(i.expires_at).unwrap_err();
        assert_eq!(late.code, "invitation.expired");
        assert!(i.ensure_addressed_to("Ana@Kaeso.ao").is_ok());
        let other = i.ensure_addressed_to("rui@kaeso.ao").unwrap_err();
        assert_eq!(other.code, "invitation.email_mismatch");
    }

    #[test]
    fn validity_defaults_to_a_week_or_to_the_guest_rules() {
        let rules = EntryRules::default();
        assert_eq!(validity_hours(None, false, &rules).unwrap(), 168);
        assert_eq!(validity_hours(None, true, &rules).unwrap(), 24);
        assert_eq!(validity_hours(Some(720), true, &rules).unwrap(), 720);
        for bad in [0, 721] {
            assert!(validity_hours(Some(bad), false, &rules).is_err());
        }
    }
}
