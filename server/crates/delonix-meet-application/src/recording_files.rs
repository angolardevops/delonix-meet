//! Casos de uso dos ficheiros de uma gravação: quem os pode ver ou levar.
//! Servir os bytes é de quem chama.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    content::{
        recording_files::{
            ensure_downloads, ensure_playable, ensure_viewer, Track, TrackFile, TrackRepository,
        },
        recording_library::{Entry, Shelf},
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::recording_files::{RecordingFiles, TrackItem, TracksResp};
use uuid::Uuid;

use crate::recording_library::seen;

pub struct RecordingFilesService<S, R> {
    pub shelf: S,
    pub tracks: R,
}

fn item(t: Track) -> TrackItem {
    TrackItem {
        id: t.id,
        kind: t.kind,
        size_bytes: t.size_bytes,
        starts_at_ms: t.starts_at_ms,
        source_number: t.source_number,
        source_label: t.source_label,
        publisher_id: t.publisher_id,
    }
}

impl<S: Shelf, R: TrackRepository> RecordingFilesService<S, R> {
    /// O ficheiro composto, para reproduzir (basta ver) ou para guardar.
    ///
    /// Quem não chega à gravação recebe o `not_found` ANTES de qualquer outra
    /// resposta: a causa de uma falha não se diz a outra organização.
    pub async fn composed(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        to_keep: bool,
    ) -> Result<Entry, DomainError> {
        let entry = seen(&self.shelf, recording_id, user_id).await?;
        ensure_playable(&entry)?;
        let refusal = "só o dono ou um administrador da organização descarrega o ficheiro";
        if to_keep {
            ensure_downloads(&entry, refusal)?;
        } else {
            ensure_viewer(&entry, "recording.download_forbidden", refusal)?;
        }
        Ok(entry)
    }

    /// Uma pista é um FICHEIRO: levá-la exige a mesma permissão que levar a
    /// gravação composta. Sem isto, a gravação ISO era a porta de serviço para
    /// quem só pode ver.
    pub async fn track(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        id: Uuid,
    ) -> Result<TrackFile, DomainError> {
        let entry = seen(&self.shelf, recording_id, user_id).await?;
        ensure_downloads(
            &entry,
            "só o dono ou um administrador da organização descarrega os ficheiros",
        )?;
        self.tracks
            .file(recording_id, id)
            .await?
            .ok_or_else(not_found)
    }
}

impl<S: Shelf, R: TrackRepository> RecordingFiles for RecordingFilesService<S, R> {
    async fn tracks(&self, user_id: Uuid, recording_id: Uuid) -> Result<TracksResp, DomainError> {
        let entry = seen(&self.shelf, recording_id, user_id).await?;
        ensure_viewer(
            &entry,
            "recording.view_forbidden",
            "sem acesso a esta gravação",
        )?;
        let tracks = self.tracks.all(recording_id).await?;
        Ok(TracksResp {
            items: tracks.into_iter().map(item).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording_library::tests::{tape, OneTape, DEPARTED, GUEST, OWNER, STRANGER, TAPE};

    struct OneTrack;

    #[async_trait::async_trait]
    impl TrackRepository for OneTrack {
        async fn all(&self, _: Uuid) -> Result<Vec<Track>, DomainError> {
            Ok(vec![Track {
                id: TAPE,
                kind: "camera_audio".into(),
                size_bytes: 1,
                starts_at_ms: 0,
                source_number: None,
                source_label: None,
                publisher_id: OWNER,
            }])
        }
        async fn file(&self, _: Uuid, id: Uuid) -> Result<Option<TrackFile>, DomainError> {
            Ok((id == TAPE).then(|| TrackFile {
                filename: "a.ogg".into(),
                kind: "camera_audio".into(),
            }))
        }
    }

    fn service() -> RecordingFilesService<OneTape, OneTrack> {
        RecordingFilesService {
            shelf: OneTape::default(),
            tracks: OneTrack,
        }
    }

    fn code<T>(r: Result<T, DomainError>) -> String {
        r.err().unwrap().code.to_string()
    }

    #[tokio::test]
    async fn who_only_watches_does_not_take_the_files() {
        let s = service();
        assert!(s.composed(GUEST, TAPE, false).await.is_ok());
        assert_eq!(s.tracks(GUEST, TAPE).await.unwrap().items.len(), 1);
        let taken = [
            code(s.composed(GUEST, TAPE, true).await),
            code(s.track(GUEST, TAPE, TAPE).await),
        ];
        assert_eq!(taken, ["recording.download_forbidden"; 2]);
        assert!(s.composed(OWNER, TAPE, true).await.is_ok());
        let track = s.track(OWNER, TAPE, TAPE).await.unwrap();
        assert_eq!(track.content_type(), "audio/ogg");
        assert_eq!(code(s.track(OWNER, TAPE, OWNER).await), "not_found");
        for gone in [DEPARTED, STRANGER] {
            assert_eq!(code(s.composed(gone, TAPE, false).await), "not_found");
            assert_eq!(code(s.tracks(gone, TAPE).await), "not_found");
            assert_eq!(code(s.track(gone, TAPE, TAPE).await), "not_found");
        }
    }

    #[test]
    fn an_admin_who_was_not_there_takes_the_file_but_does_not_play_it() {
        let mut entry = tape(STRANGER);
        entry.org_admin = true;
        entry.active_member = true;
        assert!(entry.facts().can_see());
        assert!(ensure_downloads(&entry, "").is_ok());
        let refused = ensure_viewer(&entry, "recording.view_forbidden", "");
        assert_eq!(code(refused), "recording.view_forbidden");
    }

    #[test]
    fn a_recording_without_a_file_says_why() {
        let mut entry = tape(OWNER);
        assert!(ensure_playable(&entry).is_ok());
        entry.status = "failed".into();
        entry.failure_reason = Some("sem pistas".into());
        assert_eq!(ensure_playable(&entry).unwrap_err().message, "sem pistas");
    }
}
