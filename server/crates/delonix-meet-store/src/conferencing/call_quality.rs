//! Adaptador Postgres das medições das chamadas.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::call_quality::{CallMeasurements, Sample, Timings};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgCallMeasurements {
    pub db: PgPool,
}

#[async_trait]
impl CallMeasurements for PgCallMeasurements {
    async fn save_timings(&self, room: Uuid, user: Uuid, t: &Timings) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO call_timings
               (room_id, user_id, join_ms, ws_ms, ice_gathering_ms,
                first_audio_ms, first_video_ms, ice_restarts, reconnects)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(room)
        .bind(user)
        .bind(t.join_ms)
        .bind(t.ws_ms)
        .bind(t.ice_gathering_ms)
        .bind(t.first_audio_ms)
        .bind(t.first_video_ms)
        .bind(t.ice_restarts.unwrap_or(0))
        .bind(t.reconnects.unwrap_or(0))
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }

    async fn save_sample(&self, room: Uuid, user: Uuid, s: &Sample) -> Result<(), DomainError> {
        sqlx::query(
            "INSERT INTO call_quality_samples
               (room_id, user_id, rtt_ms, loss_pct, up_kbps,
                down_kbps, jitter_ms, score, freeze_ms, concealment_pct,
                frames_dropped, nack, pli, fir, turn_relay, candidate_pair, limited_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::int::smallint, $9, $10, $11, $12, $13, $14,
                     $15, $16, $17)",
        )
        .bind(room)
        .bind(user)
        .bind(s.rtt_ms)
        .bind(s.loss_pct)
        .bind(s.up_kbps)
        .bind(s.down_kbps)
        .bind(s.jitter_ms)
        .bind(s.score)
        .bind(s.freeze_ms)
        .bind(s.concealment_pct)
        .bind(s.frames_dropped)
        .bind(s.nack)
        .bind(s.pli)
        .bind(s.fir)
        .bind(s.turn_relay)
        .bind(&s.candidate_pair)
        .bind(&s.limited_by)
        .execute(&self.db)
        .await
        .map(|_| ())
        .map_err(DomainError::internal)
    }
}
