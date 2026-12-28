//! Adaptador Postgres das pistas por fonte.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::recording_files::{Track, TrackFile, TrackRepository};
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgTracks(pub PgPool);

#[derive(sqlx::FromRow)]
struct TrackRow {
    id: Uuid,
    kind: String,
    size_bytes: i64,
    starts_at_ms: i64,
    source_number: Option<i32>,
    source_label: Option<String>,
    publisher_id: Uuid,
}

impl From<TrackRow> for Track {
    fn from(r: TrackRow) -> Self {
        Self {
            id: r.id,
            kind: r.kind,
            size_bytes: r.size_bytes,
            starts_at_ms: r.starts_at_ms,
            source_number: r.source_number,
            source_label: r.source_label,
            publisher_id: r.publisher_id,
        }
    }
}

#[async_trait]
impl TrackRepository for PgTracks {
    async fn all(&self, recording_id: Uuid) -> Result<Vec<Track>, DomainError> {
        let rows: Vec<TrackRow> = sqlx::query_as(
            "SELECT id, kind, size_bytes, starts_at_ms, source_number, source_label, publisher_id
             FROM recording_tracks WHERE recording_id = $1
             ORDER BY source_number NULLS LAST, starts_at_ms, filename",
        )
        .bind(recording_id)
        .fetch_all(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn file(&self, recording_id: Uuid, id: Uuid) -> Result<Option<TrackFile>, DomainError> {
        // O `recording_id` entra na consulta: sem ele, um id de pista de OUTRA
        // gravação (a que esta pessoa não chega) era servido por aqui.
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT filename, kind FROM recording_tracks WHERE id = $1 AND recording_id = $2",
        )
        .bind(id)
        .bind(recording_id)
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(filename, kind)| TrackFile { filename, kind }))
    }
}
