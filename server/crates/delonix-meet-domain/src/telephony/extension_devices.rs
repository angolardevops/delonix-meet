//! Os aparelhos registados num ramal e quem os acorda por push (ADR-0023). O que
//! se aceita de um aparelho está em `extension_device`.

use super::extension_device::{is_valid_app_version, is_valid_token, Platform, Provider};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Um aparelho. Nunca leva o token.
#[derive(Debug, Clone)]
pub struct Device {
    pub id: Uuid,
    pub platform: String,
    pub provider: String,
    pub app_version: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
}

/// O que se aceita ao registar um aparelho.
pub fn ensure_device(
    platform: &str,
    provider: &str,
    token: &str,
    app_version: &str,
) -> Result<(Platform, Provider), DomainError> {
    let refused = |code, message| Err(DomainError::invalid(code, message));
    let Some(platform) = Platform::parse(platform) else {
        return refused(
            "devices.platform_invalid",
            "a plataforma é «android» ou «ios»",
        );
    };
    let Some(provider) = Provider::parse(provider) else {
        return refused(
            "devices.provider_invalid",
            "o fornecedor é «fcm», «apns_voip», «delonix» ou «lab»",
        );
    };
    if !provider.serves(platform) {
        return refused(
            "devices.provider_platform_mismatch",
            "este fornecedor de push não serve esta plataforma",
        );
    }
    if !is_valid_token(token) {
        return refused(
            "devices.token_invalid",
            "o token de push tem de ser texto visível, sem espaços, até 4096 caracteres",
        );
    }
    if !is_valid_app_version(app_version) {
        return refused(
            "devices.app_version_invalid",
            "a versão da app é curta e sem caracteres de controlo",
        );
    }
    Ok((platform, provider))
}

/// O UUID do canal do FreeSWITCH, que dá idempotência ao *wake*.
pub fn ensure_call_id(call: &str) -> Result<(), DomainError> {
    let visible = |c: char| c.is_ascii_alphanumeric() || c == '-';
    if !call.is_empty() && call.len() <= 64 && call.chars().all(visible) {
        return Ok(());
    }
    Err(DomainError::invalid(
        "push.call_uuid_invalid",
        "call_uuid inválido",
    ))
}

/// Sem `Debug`: leva o token, ainda que cifrado.
pub struct DeviceRegistration {
    pub id: Uuid,
    pub org_id: Uuid,
    pub extension_id: Uuid,
    pub user_id: Uuid,
    /// Terminar esta sessão desliga o aparelho.
    pub session_id: Uuid,
    pub platform: Platform,
    pub provider: Provider,
    pub token_sealed: String,
    pub token_hash: String,
    pub app_version: String,
    /// Renovar um aparelho do delonix-push não lhe troca a credencial: foi
    /// cunhada quando ele nasceu e a app já a tem.
    pub keeps_minted_token: bool,
}

#[derive(Debug)]
pub enum Registered {
    Created(Device),
    Renewed(Device),
    /// O `id` é de um aparelho de outra pessoa ou de outra organização.
    NotYours,
    Revoked,
    TooMany,
}

/// Um token cifrado e o fornecedor dele. Sem `Debug`.
pub struct SealedPush {
    pub device_id: Uuid,
    pub provider: String,
    pub token_sealed: String,
}

/// Um aparelho a acordar. Sem `Debug`.
pub struct WakeTarget {
    pub push: SealedPush,
    pub platform: String,
}

/// Um ramal, visto pela central.
#[derive(Debug, Clone)]
pub struct CalledExtension {
    pub id: Uuid,
    pub number: String,
    pub active: bool,
}

#[async_trait]
pub trait DeviceRepository: Send + Sync {
    async fn is_known(&self, device: Uuid) -> Result<bool, DomainError>;
    /// O mesmo token no mesmo ramal é o mesmo telemóvel: revoga o anterior.
    async fn register(&self, device: &DeviceRegistration) -> Result<Registered, DomainError>;
    async fn active(&self, org: Uuid, extension: Uuid) -> Result<Vec<Device>, DomainError>;
    /// `None` se não existe neste ramal ou já estava revogado.
    async fn revoke(
        &self,
        org: Uuid,
        extension: Uuid,
        device: Uuid,
    ) -> Result<Option<SealedPush>, DomainError>;
    /// Os do delonix-push já desligados aqui (ou com a sessão terminada) e por
    /// revogar lá.
    async fn to_revoke_upstream(&self) -> Result<Vec<SealedPush>, DomainError>;
    async fn revoked_upstream(&self, device: Uuid) -> Result<(), DomainError>;
}

#[async_trait]
pub trait WakeRepository: Send + Sync {
    /// O ramal procura-se DENTRO da organização: nunca atravessa organizações.
    async fn by_account(
        &self,
        org: Uuid,
        sip_username: &str,
    ) -> Result<Option<CalledExtension>, DomainError>;
    /// Chamadas que acordaram este ramal no último minuto, sem contar `call`.
    async fn recent_calls(&self, extension: Uuid, call: &str) -> Result<i64, DomainError>;
    /// Só aparelhos activos cuja sessão continua viva.
    async fn targets(&self, org: Uuid, extension: Uuid) -> Result<Vec<WakeTarget>, DomainError>;
    /// `false` se esta chamada já acordou este aparelho.
    async fn claim(&self, call: &str, device: Uuid, extension: Uuid) -> Result<bool, DomainError>;
}

/// O token de push em repouso, amarrado ao aparelho.
pub trait PushTokenVault: Send + Sync {
    fn seal(&self, device: Uuid, token: &str) -> Result<String, DomainError>;
    fn open(&self, device: Uuid, sealed: &str) -> Result<String, DomainError>;
    fn hash(&self, token: &str) -> String;
}

/// A credencial que o delonix-push cunhou. Sem `Debug`.
pub struct MintedPush {
    pub url: String,
    pub device_id: Uuid,
    pub device_secret: String,
}

/// O que se diz a um telemóvel: o número curto de quem liga, ou nada. Nunca o
/// utilizador SIP de ninguém.
#[derive(Debug, Clone, Copy)]
pub struct IncomingCall<'a> {
    pub call: &'a str,
    pub caller: &'a str,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeOutcome {
    pub sent: i64,
    pub not_configured: usize,
    pub failed: usize,
}

#[async_trait]
pub trait PushGateway: Send + Sync {
    /// O serviço delonix-push está configurado nesta instalação.
    fn mints(&self) -> bool;
    async fn mint(&self, platform: Platform) -> Result<MintedPush, DomainError>;
    /// `true` se o aparelho já não existe lá.
    async fn revoke(&self, push_device: Uuid) -> bool;
    /// Em paralelo e com prazo: um fornecedor lento não prende a chamada.
    async fn wake(&self, targets: &[WakeTarget], call: IncomingCall<'_>) -> WakeOutcome;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_refusal_has_its_own_code() {
        let code = |platform, provider, token, version| {
            let refused = ensure_device(platform, provider, token, version);
            refused.err().map(|e| e.code).unwrap_or_default()
        };
        assert_eq!(code("android", "fcm", "tok", "1.0"), "");
        assert_eq!(code("pc", "fcm", "tok", ""), "devices.platform_invalid");
        assert_eq!(code("ios", "x", "tok", ""), "devices.provider_invalid");
        let mismatch = "devices.provider_platform_mismatch";
        assert_eq!(code("ios", "fcm", "tok", ""), mismatch);
        assert_eq!(code("ios", "lab", "a b", ""), "devices.token_invalid");
        let version = "devices.app_version_invalid";
        assert_eq!(code("ios", "lab", "tok", "1\n"), version);
    }

    #[test]
    fn a_call_id_is_short_and_plain() {
        assert!(ensure_call_id("7f0c-ab").is_ok());
        for bad in ["", "a b", "a/b", &"a".repeat(65)] {
            assert!(ensure_call_id(bad).is_err());
        }
    }
}
