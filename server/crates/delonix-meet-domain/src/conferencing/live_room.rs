//! O que a sala em curso precisa de saber da base, e o que lá deixa.

use super::room::Room;
use async_trait::async_trait;
use delonix_meet_core::DomainError;
use serde::Serialize;
use uuid::Uuid;

/// Uma sondagem fechada, como fica guardada na reunião.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PollResult {
    pub question: String,
    pub options: Vec<String>,
    /// Votos por opção.
    pub counts: Vec<u32>,
    /// A resposta certa, num quiz.
    pub correct: Option<usize>,
    pub total_votes: usize,
    pub total_right: usize,
    pub total_wrong: usize,
    pub by: String,
}

impl PollResult {
    /// Um voto fora das opções conta como voto, mas não vai a nenhuma.
    #[must_use]
    pub fn tally(
        question: String,
        options: Vec<String>,
        correct: Option<usize>,
        votes: &[usize],
        by: String,
    ) -> Self {
        let mut counts = vec![0u32; options.len()];
        for vote in votes {
            if let Some(count) = counts.get_mut(*vote) {
                *count += 1;
            }
        }
        let right = votes.iter().filter(|v| Some(**v) == correct).count();
        Self {
            question,
            options,
            counts,
            correct,
            total_votes: votes.len(),
            total_right: right,
            total_wrong: votes.len() - right,
            by,
        }
    }
}

#[async_trait]
pub trait LiveRooms: Send + Sync {
    async fn room(&self, id: Uuid) -> Result<Option<Room>, DomainError>;
    /// O tecto que o operador fixou à organização. `None`: nenhum.
    async fn participant_limit(&self, org: Uuid) -> Result<Option<i32>, DomainError>;
    /// A organização deixa usar o reconhecimento de voz do browser? `None`: não
    /// é uma organização.
    async fn allows_web_speech(&self, org: Uuid) -> Result<Option<bool>, DomainError>;
    /// Guarda a sondagem na reunião desta sala, se houver.
    async fn keep_poll(&self, room_code: &str, poll: &PollResult) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tally(correct: Option<usize>, votes: &[usize]) -> PollResult {
        let options = vec!["sim".to_string(), "não".to_string()];
        PollResult::tally("Avançamos?".into(), options, correct, votes, "ana".into())
    }

    #[test]
    fn a_quiz_counts_who_was_right() {
        let quiz = tally(Some(1), &[1, 1, 0, 7]);
        assert_eq!(quiz.counts, [1, 2]);
        let totals = (quiz.total_votes, quiz.total_right, quiz.total_wrong);
        assert_eq!(totals, (4, 2, 2));
    }

    #[test]
    fn a_plain_poll_has_nobody_right() {
        let poll = tally(None, &[0, 1]);
        assert_eq!((poll.total_right, poll.total_wrong), (0, 2));
    }
}
