//! As mensagens de SMS de uma organização: o que se guarda, e o que cada um vê.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

const DEFAULT_PAGE: i64 = 50;
const MAX_PAGE: i64 = 100;

#[derive(Debug, Clone)]
pub struct SmsMessage {
    pub id: Uuid,
    pub to: String,
    pub body: String,
    pub encoding: String,
    pub segments: i32,
    pub route: String,
    pub operator: Option<String>,
    pub device_id: Option<Uuid>,
    pub status: String,
    pub error: Option<String>,
    pub provider_ref: Option<String>,
    pub created_at: DateTime<Utc>,
    pub sent_at: Option<DateTime<Utc>>,
    pub purpose: String,
    pub recipient_user_id: Option<Uuid>,
    pub meeting_id: Option<Uuid>,
    pub created_by: Option<Uuid>,
}

impl SmsMessage {
    /// A vista de quem NÃO é admin: o número do destinatário é dado pessoal que
    /// o membro não escreveu e não tem de conhecer.
    #[must_use]
    pub fn for_member(mut self) -> Self {
        self.to = mask_msisdn(&self.to);
        self
    }
}

/// `+244923111222` → `+244*******22`. Mantém o país e os dois últimos dígitos,
/// o suficiente para distinguir duas mensagens sem revelar o número.
#[must_use]
pub fn mask_msisdn(e164: &str) -> String {
    let (cc, rest) = match e164.strip_prefix("+244") {
        Some(r) => ("+244", r),
        None => ("", e164),
    };
    let n = rest.chars().count();
    let keep = if n > 4 { 2 } else { 0 };
    let tail: String = rest.chars().skip(n - keep).collect();
    format!("{cc}{}{tail}", "*".repeat(n - keep))
}

/// Quantas mensagens se pedem de uma vez.
pub fn page_size(requested: Option<i64>) -> Result<i64, DomainError> {
    let size = requested.unwrap_or(DEFAULT_PAGE);
    if (1..=MAX_PAGE).contains(&size) {
        return Ok(size);
    }
    Err(DomainError::invalid(
        "invalid_argument",
        "page_size tem de estar entre 1 e 100",
    ))
}

/// Uma mensagem codificada e encaminhada, pronta a entrar na fila.
#[derive(Debug, Clone)]
pub struct NewSms {
    pub org_id: Uuid,
    pub created_by: Option<Uuid>,
    pub to: String,
    pub body: String,
    pub encoding: &'static str,
    pub segments: i32,
    pub route: &'static str,
    pub operator: Option<&'static str>,
    pub device_id: Option<Uuid>,
    pub idempotency_key: Option<String>,
    pub purpose: &'static str,
    pub recipient_user_id: Option<Uuid>,
    pub meeting_id: Option<Uuid>,
}

#[async_trait]
pub trait SmsMessageRepository: Send + Sync {
    /// As mais recentes primeiro; com `sender`, só as que essa pessoa mandou.
    async fn recent(
        &self,
        org: Uuid,
        sender: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<SmsMessage>, DomainError>;
    async fn find(
        &self,
        org: Uuid,
        id: Uuid,
        sender: Option<Uuid>,
    ) -> Result<Option<SmsMessage>, DomainError>;
    async fn by_idempotency_key(
        &self,
        org: Uuid,
        key: &str,
    ) -> Result<Option<SmsMessage>, DomainError>;
    /// Põe na fila. `None` quando a chave de idempotência já existia: a mensagem
    /// que ganhou lê-se com [`Self::by_idempotency_key`].
    async fn enqueue(&self, new: &NewSms) -> Result<Option<SmsMessage>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_view_masks_the_number() {
        assert_eq!(mask_msisdn("+244923111222"), "+244*******22");
        assert!(!mask_msisdn("+244923111222").contains("923111"));
        assert_eq!(mask_msisdn(""), "");
    }

    #[test]
    fn a_page_has_between_one_and_a_hundred() {
        assert_eq!(page_size(None).unwrap(), 50);
        assert_eq!(page_size(Some(100)).unwrap(), 100);
        assert!(page_size(Some(0)).is_err());
        assert!(page_size(Some(101)).is_err());
    }
}
