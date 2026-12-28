//! Os convites de uma reunião: a resposta de quem é convidado, e os endereços
//! de fora.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

use crate::identity::validation::{normalize_email, validate_email};

/// Quantos endereços externos uma reunião aceita. Não é um número redondo por
/// gosto: cada um é um email a sair e um `.ics` a construir, e uma lista sem
/// tecto era um caminho para mandar correio em nome desta instalação.
pub const MAX_EXTERNAL_INVITEES: usize = 50;

/// Uma resposta já validada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: String,
    pub reason: String,
}

impl Answer {
    /// Recusar exige motivo.
    pub fn parse(status: &str, reason: &str) -> Result<Self, DomainError> {
        if !matches!(status, "accepted" | "declined" | "tentative") {
            return Err(DomainError::invalid("invalid_argument", "status inválido"));
        }
        let answer = Self {
            status: status.to_string(),
            reason: reason.trim().to_string(),
        };
        if answer.is_refusal() && answer.reason.is_empty() {
            return Err(DomainError::invalid(
                "invalid_argument",
                "é obrigatório indicar o motivo da recusa",
            ));
        }
        Ok(answer)
    }

    #[must_use]
    pub fn is_refusal(&self) -> bool {
        self.status == "declined"
    }
}

fn too_many() -> DomainError {
    DomainError::invalid(
        "meeting.too_many_external_invitees",
        format!("no máximo {MAX_EXTERNAL_INVITEES} endereços externos por reunião"),
    )
}

/// O tecto conta a lista INTEIRA, não só o que chega agora: senão
/// acrescentava-se um a um até não haver tecto nenhum.
pub fn ensure_room_for_one_more(already: i64) -> Result<(), DomainError> {
    if already >= MAX_EXTERNAL_INVITEES as i64 {
        return Err(too_many());
    }
    Ok(())
}

pub fn external_email(raw: &str) -> Result<String, DomainError> {
    let email = normalize_email(raw);
    validate_email(&email)
        .map_err(|m| DomainError::invalid("meeting.invalid_external_email", m))?;
    Ok(email)
}

/// Normaliza e valida a lista de endereços externos, **sem repetidos**.
pub fn external_emails(raw: &[String]) -> Result<Vec<String>, DomainError> {
    if raw.len() > MAX_EXTERNAL_INVITEES {
        return Err(too_many());
    }
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for one in raw {
        let email = external_email(one)?;
        if !out.contains(&email) {
            out.push(email);
        }
    }
    Ok(out)
}

#[async_trait]
pub trait InvitationRepository: Send + Sync {
    /// Grava a resposta e tira a pessoa da quarentena desta reunião. `false` =
    /// não é convidada.
    async fn answer(
        &self,
        meeting_id: Uuid,
        user_id: Uuid,
        answer: &Answer,
    ) -> Result<bool, DomainError>;
    async fn external_count(&self, meeting_id: Uuid) -> Result<i64, DomainError>;
    async fn add_external(
        &self,
        meeting_id: Uuid,
        email: &str,
        invited_by: Uuid,
    ) -> Result<(), DomainError>;
    async fn remove_external(&self, meeting_id: Uuid, email: &str) -> Result<(), DomainError>;
}

/// O que sai da plataforma por causa de um convite.
#[async_trait]
pub trait InvitationNotices: Send + Sync {
    /// Diz ao anfitrião, se estiver ligado, quem recusou e porquê.
    async fn refused(
        &self,
        meeting_id: Uuid,
        user_id: Uuid,
        reason: &str,
    ) -> Result<(), DomainError>;
    /// Manda o convite e devolve por onde seguiu. Não conseguir mandar não é
    /// erro: o anfitrião entrega o link à mão.
    async fn invite_external(
        &self,
        meeting_id: Uuid,
        email: &str,
    ) -> Result<&'static str, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusing_needs_a_reason_and_accepting_does_not() {
        assert!(Answer::parse("accepted", "").is_ok());
        assert!(Answer::parse("declined", "  ").is_err());
        assert_eq!(
            Answer::parse("declined", " férias ").unwrap().reason,
            "férias"
        );
        for other in ["pending", "owner", ""] {
            assert!(Answer::parse(other, "x").is_err(), "{other}");
        }
    }

    #[test]
    fn external_emails_are_normalised_unique_and_limited() {
        let raw = [" Eva@Fora.pt ", "eva@fora.pt"].map(String::from);
        assert_eq!(external_emails(&raw).unwrap(), ["eva@fora.pt"]);
        let bad = external_emails(&["não é email".to_string()]).unwrap_err();
        assert_eq!(bad.code, "meeting.invalid_external_email");
        let many: Vec<String> = (0..=MAX_EXTERNAL_INVITEES)
            .map(|n| format!("p{n}@fora.pt"))
            .collect();
        assert!(external_emails(&many[1..]).is_ok());
        let code = "meeting.too_many_external_invitees";
        assert_eq!(external_emails(&many).unwrap_err().code, code);
        assert!(ensure_room_for_one_more(49).is_ok());
        assert_eq!(ensure_room_for_one_more(50).unwrap_err().code, code);
    }
}
