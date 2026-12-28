//! Entrar por SSO (OIDC): o que o fornecedor de identidade de uma organização
//! pode afirmar, e o que essa afirmação abre.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub use super::api_key::RepositoryError;
use super::sign_in::Account;

/// Tecto do `next` do SSO. Um link de sala (`/#/r/<código>?voice`) cabe com
/// folga; o que passar disto não é um destino desta aplicação.
pub const SSO_NEXT_MAX_LEN: usize = 256;

/// O `next` do SSO, só se for um caminho RELATIVO desta aplicação; `None`
/// para tudo o resto, sem dizer porquê (um `next` inválido ignora-se, nunca
/// dá um erro que revele o que se verifica).
///
/// Lista de permissões, não de proibições: começa por `/` (e não por `//`
/// nem `/\`), e só leva `A-Za-z0-9 - _ . ~ / # ? = &`. Sem `:` não há
/// esquema (`javascript:`, `https:`); sem `\`, `%`, `@`, espaços nem
/// caracteres de controlo não há anfitrião escondido nem bytes que um
/// browser normalize. `//` em lado nenhum, no máximo um `#`, e nunca de
/// volta aos ecrãs do próprio fluxo (`#/sso-…`).
pub fn sso_safe_next(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > SSO_NEXT_MAX_LEN {
        return None;
    }
    if !raw.starts_with('/') || raw.starts_with("//") || raw.starts_with("/\\") {
        return None;
    }
    let allowed = |c: char| {
        c.is_ascii_alphanumeric()
            || matches!(c, '-' | '_' | '.' | '~' | '/' | '#' | '?' | '=' | '&')
    };
    if !raw.chars().all(allowed) || raw.contains("//") || raw.matches('#').count() > 1 {
        return None;
    }
    if let Some((_, fragment)) = raw.split_once('#') {
        if fragment.starts_with("/sso-") {
            return None;
        }
    }
    Some(raw.to_string())
}

/// Código estável: a conta existe mas não é membro ACTIVO da org do IdP.
pub const SSO_ACCOUNT_NOT_IN_ORG: &str = "sso.account_not_in_org";
/// Código estável: conta nova de um domínio que não é o da org do IdP.
pub const SSO_EMAIL_DOMAIN_MISMATCH: &str = "sso.email_domain_mismatch";
/// Código estável: a conta já está ligada a um (issuer, subject) diferente
/// do que este IdP afirmou -- nunca se re-liga por email sozinho (achado A1).
pub const SSO_IDENTITY_MISMATCH: &str = "sso.identity_mismatch";
/// Código estável: a conta existe pelo email, ainda não está ligada a nenhuma
/// identidade federada, e nada prova que é desta identidade -- nem o
/// directório do Odoo que a gere, nem um email que o IdP garanta.
pub const SSO_LINK_UNPROVEN: &str = "sso.link_unproven";
/// Código estável: a mesma identidade federada (iss, sub) está ligada a mais
/// do que uma conta -- não se escolhe uma (invariante 9).
pub const SSO_IDENTITY_AMBIGUOUS: &str = "sso.identity_ambiguous";
/// Código estável: domínio ainda sem prova de posse (DNS TXT) -- JIT recusado
/// até lá (achado A3, raiz). `enforce_sso` tem a mesma guarda, noutro sítio
/// (`sso_enforced_for_account`), porque entra pelo login por password, não
/// pelo callback.
pub const SSO_DOMAIN_NOT_VERIFIED: &str = "sso.domain_not_verified";

/// Esquema, anfitrião (sem distinguir maiúsculas) e porta iguais.
pub fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => {
            a.scheme() == b.scheme()
                && a.host_str().map(str::to_ascii_lowercase)
                    == b.host_str().map(str::to_ascii_lowercase)
                && a.port_or_known_default() == b.port_or_known_default()
        }
        _ => false,
    }
}

/// O que o callback SSO pode fazer com o email que o IdP afirmou.
#[derive(Debug, PartialEq, Eq)]
pub enum SsoLoginDecision {
    /// Conta existente e membro activo da org: abre sessão.
    LogIn,
    /// Sem conta, email do domínio da org: cria a conta como membro.
    Provision,
    /// Recusa, com o código estável.
    Refuse(&'static str),
}

/// Regra de pertença do SSO (R130, família R25/R122) — a mais restritiva.
///
/// O IdP de uma organização é configurado pelo administrador DELA, por isso o
/// email que devolve só vale dentro da organização:
/// - conta existente → só se for membro ACTIVO desta org (`account =
///   Some(true)`). Membro de outra org, arquivado, ou órfã: recusa. Nunca se
///   junta à org pelo SSO — isso seria o próprio ataque.
/// - conta nova → só se o domínio do email for o `email_domain` da org, e a
///   org tiver domínio (uma org sem domínio não cria contas por SSO).
///
/// `account`: `None` = não há conta com este email; `Some(activo)`.
/// `domain_verified`: a org já provou o domínio por DNS TXT (A3, raiz)?
/// Só importa no ramo `None` -- o JIT é o que cria confiança do nada; o
/// `LogIn` de uma conta já membro não precisa de prova nenhuma extra.
pub fn sso_login_decision(
    email: &str,
    org_domain: &str,
    account: Option<bool>,
    domain_verified: bool,
) -> SsoLoginDecision {
    match account {
        Some(true) => SsoLoginDecision::LogIn,
        Some(false) => SsoLoginDecision::Refuse(SSO_ACCOUNT_NOT_IN_ORG),
        None => {
            let org_domain = org_domain.trim().to_lowercase();
            let email_domain = match email.rsplit_once('@') {
                Some((local, domain)) if !local.is_empty() => domain.to_lowercase(),
                _ => String::new(),
            };
            if org_domain.is_empty() || email_domain != org_domain {
                SsoLoginDecision::Refuse(SSO_EMAIL_DOMAIN_MISMATCH)
            } else if !domain_verified {
                SsoLoginDecision::Refuse(SSO_DOMAIN_NOT_VERIFIED)
            } else {
                SsoLoginDecision::Provision
            }
        }
    }
}

/// Estado PKCE pendente entre o redirect e o callback. Uso único, 10 minutos.
#[derive(Clone, Debug)]
pub struct PendingSignIn {
    pub verifier: String,
    pub org_id: Uuid,
    pub nonce: String,
    /// Para onde voltar depois do SSO: um caminho relativo já passado por
    /// [`sso_safe_next`]. Vive aqui, preso ao `state` do pedido, e nunca no
    /// browser: o callback não lê `next` nenhum.
    pub next: Option<String>,
}

/// O fornecedor de identidade de uma organização. Sem `Debug`: leva o segredo.
pub struct IdentityProviderConfig {
    pub org_id: Uuid,
    pub issuer_url: String,
    pub client_id: String,
    /// Tal como está guardado (cifrado). Só o adaptador do IdP o abre.
    pub client_secret: String,
}

/// Para onde mandar o browser, e o que guardar até ele voltar.
pub struct AuthorizationStart {
    pub url: String,
    pub state: String,
    pub nonce: String,
    pub verifier: String,
}

/// O que um id_token VERIFICADO afirma.
#[derive(Clone, Debug)]
pub struct FederatedIdentity {
    pub issuer: String,
    pub subject: String,
    /// Em minúsculas.
    pub email: String,
    /// `true` só se o IdP o garantir (`email_verified`, OIDC Core §5.1).
    pub email_verified: bool,
    pub name: String,
}

/// A que autoridade a conta está presa.
#[derive(Clone, Debug, Default)]
pub struct AccountBinding {
    /// Vazio: ainda não está ligada a nenhuma identidade federada.
    pub provider: String,
    pub subject: String,
    pub odoo_org_id: Option<Uuid>,
    pub odoo_uid: Option<i32>,
}

/// Uma conta que nasce do SSO.
pub struct FederatedAccount<'a> {
    pub org_id: Uuid,
    pub identity: &'a FederatedIdentity,
    pub password_hash: String,
}

#[async_trait]
pub trait SsoRepository: Send + Sync {
    /// `None`: sem SSO para o domínio. Senão, se é obrigatório.
    async fn enforcement(&self, domain: &str) -> Result<Option<bool>, RepositoryError>;
    async fn provider_by_domain(
        &self,
        domain: &str,
    ) -> Result<Option<IdentityProviderConfig>, RepositoryError>;
    async fn provider_of(
        &self,
        org_id: Uuid,
    ) -> Result<Option<IdentityProviderConfig>, RepositoryError>;
    async fn save_pending(
        &self,
        state: &str,
        pending: &PendingSignIn,
    ) -> Result<(), RepositoryError>;
    /// Atómico: dois callbacks com o mesmo `state` nunca o recebem os dois.
    async fn take_pending(&self, state: &str) -> Result<Option<PendingSignIn>, RepositoryError>;
    /// No máximo duas: basta para saber que é ambígua.
    async fn accounts_of_identity(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<Vec<Account>, RepositoryError>;
    async fn account_by_email(&self, email: &str) -> Result<Option<Account>, RepositoryError>;
    async fn binding(&self, user_id: Uuid) -> Result<Option<AccountBinding>, RepositoryError>;
    async fn org_domain(&self, org_id: Uuid) -> Result<Option<String>, RepositoryError>;
    /// O endereço do Odoo da organização, com a integração ligada.
    async fn odoo_url(&self, org_id: Uuid) -> Result<Option<String>, RepositoryError>;
    /// Liga a conta à identidade, se ainda não estiver ligada a nenhuma.
    async fn bind(
        &self,
        user_id: Uuid,
        identity: &FederatedIdentity,
    ) -> Result<(), RepositoryError>;
    /// Cria a conta como membro simples da organização.
    async fn provision(&self, new: &FederatedAccount<'_>) -> Result<Account, DomainError>;
}

/// O protocolo OIDC com o IdP: descoberta, redirecção e troca do código.
#[async_trait]
pub trait IdentityProvider: Send + Sync {
    async fn start(
        &self,
        config: &IdentityProviderConfig,
    ) -> Result<AuthorizationStart, DomainError>;
    async fn finish(
        &self,
        config: &IdentityProviderConfig,
        code: &str,
        pending: &PendingSignIn,
    ) -> Result<FederatedIdentity, DomainError>;
}

/// O que a organização sabe da pessoa e do seu domínio.
#[async_trait]
pub trait OrganizationTrust: Send + Sync {
    /// Membro ACTIVO e de pleno direito: um convidado externo não conta (C1).
    async fn is_full_member(&self, org_id: Uuid, user_id: Uuid) -> Result<bool, DomainError>;
    /// A posse do domínio de email está provada por DNS (A3).
    async fn domain_is_verified(&self, org_id: Uuid) -> Result<bool, DomainError>;
    /// A pessoa acabou de entrar na organização.
    async fn on_join(&self, org_id: Uuid, user_id: Uuid);
}

/// O directório prova que esta conta (ainda por ligar) é desta identidade
/// federada? Só quando as três coisas batem: a conta é gerida pelo Odoo desta
/// org, o `sub` é o `odoo_uid` que a sincronização gravou (o `nk_oidc_provider`
/// afirma o id do `res.users`), e o IdP é esse mesmo Odoo. Qualquer outra
/// combinação é `false`: falha fechada.
#[must_use]
pub fn directory_proves_identity(
    org_id: Uuid,
    binding: &AccountBinding,
    identity: &FederatedIdentity,
    odoo_url: Option<&str>,
) -> bool {
    binding.odoo_org_id == Some(org_id)
        && binding
            .odoo_uid
            .is_some_and(|uid| identity.subject == uid.to_string())
        && odoo_url.is_some_and(|url| same_origin(url, &identity.issuer))
}

/// O IdP GARANTE o email, e a conta não é gerida pelo Odoo de OUTRA org
/// (invariante 9: uma conta, uma autoridade).
#[must_use]
pub fn verified_email_proves_identity(
    org_id: Uuid,
    binding: &AccountBinding,
    identity: &FederatedIdentity,
) -> bool {
    identity.email_verified && binding.odoo_org_id.is_none_or(|o| o == org_id)
}
