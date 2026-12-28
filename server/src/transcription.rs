//! Composição da fila da transcrição para o gRPC interno (ADR-0006 §3). As
//! regras estão em `delonix_meet_domain::content::transcription`, o caso de uso
//! em `delonix_meet_application::transcription`.

use std::sync::Arc;

use delonix_meet_application::transcription::TranscriptionJobs;
use delonix_meet_domain::content::transcription::TranscriptionReady;
use delonix_meet_store::content::transcription::PgTranscriptionQueue;
use uuid::Uuid;

use crate::{seiva_ports::Dlp, AppState};

pub struct Notifications(Arc<AppState>);

#[async_trait::async_trait]
impl TranscriptionReady for Notifications {
    async fn announce(&self, recording_id: Uuid) {
        crate::notifications::transcription_ready(&self.0, recording_id).await;
    }
}

pub fn jobs(state: &Arc<AppState>) -> TranscriptionJobs<PgTranscriptionQueue, Dlp, Notifications> {
    TranscriptionJobs {
        queue: PgTranscriptionQueue::new(state.db.clone()),
        dlp: Dlp,
        notifier: Notifications(state.clone()),
    }
}
