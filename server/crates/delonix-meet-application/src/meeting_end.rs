//! O que se faz quando a sala de uma reunião fica vazia.

use chrono::Utc;
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::{
    meeting_end::{EndedMeetings, MeetingAnnouncer},
    meeting_event::Subject,
};
use uuid::Uuid;

pub struct MeetingEndService<M, N> {
    pub meetings: M,
    pub announcer: N,
}

impl<M: EndedMeetings, N: MeetingAnnouncer> MeetingEndService<M, N> {
    /// Marca o fim, avisa os sistemas integrados e repõe na fila um resumo que
    /// encalhou. Uma sala sem reunião associada não produz nada.
    ///
    /// Ninguém espera por isto, e uma parte que falhe não impede as outras.
    pub async fn room_emptied(&self, room_id: Uuid) {
        let meeting = match self.meetings.last_started_in(room_id).await {
            Ok(Some(m)) => m,
            Ok(None) => return,
            Err(e) => {
                return tracing::warn!(%room_id, error = %e.message, "fim da reunião: a sala não se leu")
            }
        };
        let id = meeting.id;
        let steps = [
            ("hora do fim", self.meetings.mark_ended(id).await),
            ("meeting.ended", self.announce(&meeting).await),
            ("resumo encalhado", self.rescue_summary(id).await),
        ];
        for (step, outcome) in steps {
            if let Err(e) = outcome {
                tracing::warn!(meeting_id = %id, step, error = %e.message, "fim da reunião: um passo falhou");
            }
        }
    }

    async fn announce(&self, meeting: &Subject) -> Result<(), DomainError> {
        let audience = self.announcer.audience(meeting.owner_id).await;
        let queued = self.meetings.register_end(meeting, &audience).await?;
        self.announcer.send(queued).await;
        Ok(())
    }

    async fn rescue_summary(&self, id: Uuid) -> Result<(), DomainError> {
        let progress = self.meetings.minutes_progress(id).await?;
        if progress.is_some_and(|p| p.is_stuck(Utc::now())) {
            self.meetings.queue_summary(id).await?;
            tracing::info!(meeting_id = %id, "acta encalhada — reenfileirada defensivamente");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::{
        integration::webhooks::Attempt,
        scheduling::{meeting_end::MinutesProgress, meeting_event::Audience},
    };
    use std::sync::Mutex;

    /// Uma sala que esvazia, com o resumo encalhado.
    #[derive(Default)]
    struct World {
        ad_hoc: bool,
        db_drops_the_notice: bool,
        done: Mutex<Vec<&'static str>>,
    }

    impl World {
        fn note(&self, what: &'static str) {
            self.done.lock().unwrap().push(what);
        }
    }

    #[async_trait::async_trait]
    impl EndedMeetings for &World {
        async fn last_started_in(&self, _: Uuid) -> Result<Option<Subject>, DomainError> {
            Ok((!self.ad_hoc).then(|| Subject {
                id: Uuid::nil(),
                owner_id: Uuid::nil(),
                title: "Conselho".into(),
                kind: "video".into(),
                starts_at: Utc::now(),
                duration_min: 30,
                room_code: None,
            }))
        }
        async fn mark_ended(&self, _: Uuid) -> Result<(), DomainError> {
            self.note("ended");
            Ok(())
        }
        async fn register_end(
            &self,
            _: &Subject,
            _: &Audience,
        ) -> Result<Vec<Attempt>, DomainError> {
            match self.db_drops_the_notice {
                true => Err(DomainError::internal("a base caiu")),
                false => Ok(vec![]),
            }
        }
        async fn minutes_progress(&self, _: Uuid) -> Result<Option<MinutesProgress>, DomainError> {
            Ok(Some(MinutesProgress {
                has_transcript: true,
                has_minutes: false,
                summarized_at: None,
                queued_at: None,
                created_at: Utc::now() - chrono::Duration::hours(2),
            }))
        }
        async fn queue_summary(&self, _: Uuid) -> Result<(), DomainError> {
            self.note("summary");
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl MeetingAnnouncer for &World {
        async fn audience(&self, _: Uuid) -> Audience {
            Audience::default()
        }
        async fn send(&self, _: Vec<Attempt>) {
            self.note("sent");
        }
    }

    async fn emptied(w: World) -> Vec<&'static str> {
        let service = MeetingEndService {
            meetings: &w,
            announcer: &w,
        };
        service.room_emptied(Uuid::nil()).await;
        w.done.into_inner().unwrap()
    }

    #[tokio::test]
    async fn one_step_failing_does_not_stop_the_others() {
        assert_eq!(
            emptied(World::default()).await,
            ["ended", "sent", "summary"]
        );
        let broken = World {
            db_drops_the_notice: true,
            ..World::default()
        };
        assert_eq!(emptied(broken).await, ["ended", "summary"]);
    }

    #[tokio::test]
    async fn a_room_without_a_meeting_ends_nothing() {
        let room = World {
            ad_hoc: true,
            ..World::default()
        };
        assert!(emptied(room).await.is_empty());
    }
}
