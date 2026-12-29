//! O fim de uma reunião: a sala ficou vazia.

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::meeting_event::{Audience, Subject};
use crate::integration::webhooks::Attempt;

/// Quanto se espera pelo resumo antes de o dar por encalhado. Dá tempo ao fluxo
/// normal (a fila, com três tentativas a 2 e 10 minutos) de acabar sozinho.
const SUMMARY_GRACE_MIN: i64 = 15;

/// Até onde a acta chegou.
#[derive(Debug, Clone)]
pub struct MinutesProgress {
    pub has_transcript: bool,
    pub has_minutes: bool,
    pub summarized_at: Option<DateTime<Utc>>,
    pub queued_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl MinutesProgress {
    /// Há com que resumir, passou o tempo de graça e a ata final não apareceu.
    pub fn is_stuck(&self, now: DateTime<Utc>) -> bool {
        let since = self.queued_at.unwrap_or(self.created_at);
        self.summarized_at.is_none()
            && (self.has_transcript || self.has_minutes)
            && now - since >= Duration::minutes(SUMMARY_GRACE_MIN)
    }
}

#[async_trait]
pub trait EndedMeetings: Send + Sync {
    /// A reunião que acabou nesta sala: a ÚLTIMA que começou, porque as
    /// ocorrências de uma série partilham a sala. `None` se nenhuma começou —
    /// alguém que espreite na véspera e saia não acaba reunião nenhuma.
    async fn last_started_in(&self, room_id: Uuid) -> Result<Option<Subject>, DomainError>;
    async fn mark_ended(&self, meeting_id: Uuid) -> Result<(), DomainError>;
    /// Regista o `meeting.ended` para cada organização, tudo ou nada. Devolve o
    /// que há a enviar.
    async fn register_end(
        &self,
        meeting: &Subject,
        audience: &Audience,
    ) -> Result<Vec<Attempt>, DomainError>;
    async fn minutes_progress(
        &self,
        meeting_id: Uuid,
    ) -> Result<Option<MinutesProgress>, DomainError>;
    async fn queue_summary(&self, meeting_id: Uuid) -> Result<(), DomainError>;
}

#[async_trait]
pub trait MeetingAnnouncer: Send + Sync {
    async fn audience(&self, owner_id: Uuid) -> Audience;
    async fn send(&self, queued: Vec<Attempt>);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_is_only_stuck_with_text_and_after_the_grace() {
        let now = Utc::now();
        let old = now - Duration::hours(1);
        let base = MinutesProgress {
            has_transcript: true,
            has_minutes: false,
            summarized_at: None,
            queued_at: None,
            created_at: old,
        };
        assert!(base.is_stuck(now));
        let changed = |f: fn(&mut MinutesProgress, DateTime<Utc>)| {
            let mut p = base.clone();
            f(&mut p, now);
            p.is_stuck(now)
        };
        assert!(!changed(|p, _| p.has_transcript = false), "nada a resumir");
        assert!(!changed(|p, now| p.summarized_at = Some(now)), "já tem");
        assert!(
            !changed(|p, now| p.queued_at = Some(now)),
            "acabou de pedir"
        );
        assert!(!changed(|p, now| p.created_at = now), "acabou de nascer");
    }
}
