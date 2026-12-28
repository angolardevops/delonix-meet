//! Entrar com email e palavra-passe, e o segundo factor.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub use super::api_key::RepositoryError;
use super::factors::Factors;

/// Os dados públicos de uma conta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: Uuid,
    pub email: String,
    pub username: String,
    pub created_at: DateTime<Utc>,
    pub locale: String,
}

/// Uma conta com o hash da palavra-passe. Sem `Debug`: o hash não vai para um
/// registo por engano.
pub struct AccountCredentials {
    pub account: Account,
    pub password_hash: String,
}

#[async_trait]
pub trait AccountSource: Send + Sync {
    async fn by_email(&self, email: &str) -> Result<Option<AccountCredentials>, RepositoryError>;
    async fn by_id(&self, user_id: Uuid) -> Result<Option<Account>, RepositoryError>;
}

/// Quem está obrigado a entrar por SSO.
#[async_trait]
pub trait SsoRequirement: Send + Sync {
    /// Uma conta que existe só fica presa ao SSO da organização de que é
    /// membro de pleno direito, e nunca pelo domínio do email sozinho (A3).
    async fn binds_account(&self, user_id: Uuid, domain: &str) -> Result<bool, DomainError>;
    /// Quem ainda não tem conta segue o domínio, se a posse dele estiver
    /// provada.
    async fn binds_newcomer(&self, email: &str) -> bool;
}

/// A regra única de «esta palavra-passe é a desta conta», incluindo as contas
/// geridas por um Odoo.
#[async_trait]
pub trait PasswordVerifier: Send + Sync {
    async fn matches(&self, credentials: &AccountCredentials, password: &str) -> bool;
    /// Gasta o tempo de uma verificação: a demora não diz se a conta existe.
    fn burn(&self, password: &str);
    /// Primeira entrada pelo Odoo da plataforma. `None`: desligado, ou as
    /// credenciais não servem.
    async fn first_sign_in(&self, email: &str, password: &str) -> Option<Account>;
}

/// O desafio do segundo factor: prova só que a palavra-passe foi aceite.
pub trait ChallengeSigner: Send + Sync {
    fn sign(&self, user_id: Uuid) -> Result<String, DomainError>;
    fn verify(&self, token: &str) -> Option<Uuid>;
}

/// O travão das tentativas, por conta e não por IP: distribuí-las por vários
/// endereços não ajuda.
pub trait SignInThrottle: Send + Sync {
    /// Conta a tentativa. `false`: já são demais.
    fn allow(&self, key: &str) -> bool;
}

/// Como a pessoa pode responder ao desafio.
#[must_use]
pub fn challenge_methods(factors: Factors) -> Vec<String> {
    let mut methods = Vec::new();
    if factors.totp_enabled {
        methods.push("totp".to_string());
    }
    if factors.passkeys > 0 {
        methods.push("passkey".to_string());
    }
    methods
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_offers_only_what_the_account_has() {
        let methods = |totp_enabled, passkeys| {
            challenge_methods(Factors {
                totp_enabled,
                passkeys,
            })
        };
        assert_eq!(methods(true, 0), ["totp"]);
        assert_eq!(methods(false, 2), ["passkey"]);
        assert_eq!(methods(true, 1), ["totp", "passkey"]);
        assert!(methods(false, 0).is_empty());
    }
}
