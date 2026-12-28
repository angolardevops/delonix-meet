//! Escrever a acta de uma reunião e pedir-lhe o resumo.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

const MAX_CHARS: usize = 200_000;
/// Menos do que isto não chega para valer um resumo.
const MIN_TRANSCRIPT_CHARS: usize = 80;

/// O que fazer a uma acta que chega quando já pode haver outra.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Incoming {
    /// Traz mais da reunião do que a que havia: fica, e resume-se de novo.
    Fuller,
    /// A mesma transcrição com outra acta: fica a acta, o resumo não se repete.
    Corrected,
    /// Traz menos: fica a que havia.
    Shorter,
}

/// Cada participante grava, ao sair, o que o SEU browser ouviu. Fica a mais
/// longa: gravar sempre a última trocava a reunião inteira pelos dez minutos de
/// quem entrou tarde.
#[must_use]
pub fn compare(before: &str, now: &str) -> Incoming {
    if before == now {
        Incoming::Corrected
    } else if now.chars().count() >= before.chars().count() {
        Incoming::Fuller
    } else {
        Incoming::Shorter
    }
}

#[must_use]
pub fn clip(text: &str) -> String {
    text.chars().take(MAX_CHARS).collect()
}

pub fn ensure_worth_summarising(transcript: &str) -> Result<(), DomainError> {
    if transcript.trim().chars().count() < MIN_TRANSCRIPT_CHARS {
        return Err(DomainError::precondition(
            "mom.no_transcript",
            "esta reunião não tem transcrição suficiente para valer um resumo",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct SummaryState {
    pub queued_at: Option<DateTime<Utc>>,
    pub attempts: i32,
    pub next_attempt_at: Option<DateTime<Utc>>,
    pub summarized_at: Option<DateTime<Utc>>,
}

/// Tira de um texto o que não se pode guardar (cartões, BI, IBAN…).
pub trait Redactor: Send + Sync {
    fn redact(&self, text: &str) -> String;
}

#[async_trait]
pub trait MinutesRepository: Send + Sync {
    /// Grava segundo [`compare`] e, se gravou, põe o resumo na fila: tudo ou
    /// nada.
    async fn save(
        &self,
        meeting_id: Uuid,
        minutes: &str,
        transcript: &str,
    ) -> Result<(), DomainError>;
    /// A última reunião da sala a arrancar, de que a pessoa é dona ou
    /// convidada. Numa série as ocorrências partilham o código da sala.
    async fn meeting_in_room(
        &self,
        room_code: &str,
        user_id: Uuid,
    ) -> Result<Option<Uuid>, DomainError>;
    async fn queue_summary(&self, meeting_id: Uuid) -> Result<SummaryState, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_transcript_stays() {
        assert_eq!(compare("", "olá"), Incoming::Fuller);
        assert_eq!(compare("olá", "olá a todos"), Incoming::Fuller);
        assert_eq!(compare("olá", "olé"), Incoming::Fuller);
        assert_eq!(compare("olá a todos", "olá"), Incoming::Shorter);
        assert_eq!(compare("olá", "olá"), Incoming::Corrected);
    }

    #[test]
    fn a_summary_needs_eighty_characters() {
        assert!(ensure_worth_summarising(&"é".repeat(80)).is_ok());
        let short = ensure_worth_summarising(&format!("{}  ", "é".repeat(79)));
        assert_eq!(short.unwrap_err().code, "mom.no_transcript");
    }

    #[test]
    fn clipping_counts_characters_not_bytes() {
        assert_eq!(clip(&"é".repeat(MAX_CHARS + 1)).chars().count(), MAX_CHARS);
    }
}
