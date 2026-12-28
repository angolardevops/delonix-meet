//! Abrir uma gravação por um link público, sem conta.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{
    crypto::{ct_eq, hmac_sha256},
    DomainError,
};
use uuid::Uuid;

use super::recording::ProcessingFacts;

/// Quanto vale o passe de leitura de um link com palavra-passe.
pub const GRANT_SECS: i64 = 3600;

#[derive(Debug, Clone)]
pub struct LinkedRecording {
    pub recording_id: Uuid,
    pub password_hash: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub filename: String,
    pub size_bytes: i64,
    pub created_at: DateTime<Utc>,
    pub status: String,
}

impl LinkedRecording {
    /// Expirado ou sem ficheiro responde como inexistente: a quem abre um link
    /// não se diz o estado. Um link já não se cria sem ficheiro, mas há
    /// anteriores a essa regra.
    #[must_use]
    pub fn is_live(&self, now: DateTime<Utc>) -> bool {
        let facts = ProcessingFacts {
            status: &self.status,
            ..Default::default()
        };
        self.expires_at.is_none_or(|end| now <= end) && facts.has_file()
    }
}

/// O passe de leitura: `<expira>.<hmac>`. Existe porque um `<video src>` não
/// manda cabeçalhos nem corpo: alguma coisa tem de ir no URL, e não pode ser a
/// palavra-passe, que ficava escrita nos logs de todos os proxies. Só abre ESTE
/// link, e deixa de valer quando a palavra-passe muda, porque o hash dela entra
/// no que se assina.
pub struct Grants {
    key: [u8; 32],
}

impl Grants {
    #[must_use]
    pub fn new(key: [u8; 32]) -> Self {
        Self { key }
    }

    #[must_use]
    pub fn issue(&self, token: &str, password_hash: &str, expires_at: i64) -> String {
        let signed = format!("{token}\n{password_hash}\n{expires_at}");
        let mac = hmac_sha256(self.key, signed);
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        format!("{expires_at}.{hex}")
    }

    #[must_use]
    pub fn accepts(&self, token: &str, password_hash: &str, grant: &str, now: i64) -> bool {
        let expires_at = grant.split_once('.').and_then(|(e, _)| e.parse().ok());
        expires_at.is_some_and(|end: i64| {
            let expected = self.issue(token, password_hash, end);
            end > now && ct_eq(expected.as_bytes(), grant.as_bytes())
        })
    }
}

#[async_trait]
pub trait LinkedRecordings: Send + Sync {
    /// Tal como está gravada, mesmo que o link já não valha.
    async fn find(&self, token: &str) -> Result<Option<LinkedRecording>, DomainError>;
}

/// O travão das palavras-passe erradas, por link.
pub trait LinkGuard: Send + Sync {
    fn matches(&self, password: &str, hash: &str) -> bool;
    fn is_blocked(&self, token: &str) -> bool;
    /// `false` = esta falha já passa do limite.
    fn record_failure(&self, token: &str) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn a_grant_opens_one_link_with_one_password_for_a_while() {
        let grants = Grants::new([7; 32]);
        let grant = grants.issue("abc", "hash", 100);
        assert!(grants.accepts("abc", "hash", &grant, 99));
        assert!(!grants.accepts("abc", "hash", &grant, 100));
        assert!(!grants.accepts("outro", "hash", &grant, 99));
        assert!(!grants.accepts("abc", "novo", &grant, 99));
        assert!(!Grants::new([8; 32]).accepts("abc", "hash", &grant, 99));
        let longer = grant.replacen("100", "900", 1);
        for forged in [longer.as_str(), "", "900", "x.y"] {
            assert!(!grants.accepts("abc", "hash", forged, 99));
        }
    }

    #[test]
    fn an_expired_link_or_one_without_a_file_is_not_live() {
        let now = Utc::now();
        let link = |minutes: Option<i64>, status: &str| LinkedRecording {
            recording_id: Uuid::nil(),
            password_hash: None,
            expires_at: minutes.map(|m| now + Duration::minutes(m)),
            filename: String::new(),
            size_bytes: 0,
            created_at: now,
            status: status.into(),
        };
        assert!(link(None, "ready").is_live(now) && link(Some(1), "ready").is_live(now));
        assert!(!link(Some(-1), "ready").is_live(now));
        assert!(!link(None, "processing").is_live(now));
        assert!(!link(None, "failed").is_live(now));
    }
}
