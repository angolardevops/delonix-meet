//! Caso de uso de guardar uma gravação vinda do browser.

use chrono::Utc;
use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    content::recording_upload::{
        display_name, ensure_size, kind_of, NewRecording, Ready, UploadDesk, UploadRooms,
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::recording_upload::{Recording, RecordingUpload, UploadMeta, UploadResp};
use uuid::Uuid;

pub struct RecordingUploadService<R, D> {
    pub rooms: R,
    pub desk: D,
}

impl<R: UploadRooms, D: UploadDesk> RecordingUpload for RecordingUploadService<R, D> {
    async fn upload(
        &self,
        uploader: Uuid,
        room_code: &str,
        meta: UploadMeta,
        content: &[u8],
    ) -> Result<UploadResp, DomainError> {
        ensure_size(content.len())?;
        let room = self.rooms.by_code(room_code).await?.ok_or_else(not_found)?;
        if !self.rooms.took_part(room.id, uploader).await? {
            return Err(DomainError::forbidden("room.not_participant")
                .with_message("só quem participou na sala"));
        }
        let size_bytes = content.len() as i64;
        self.desk.ensure_quota(uploader, size_bytes).await?;
        let new = NewRecording {
            id: Uuid::new_v4(),
            room_id: room.id,
            uploader_id: uploader,
            filename: display_name(meta.name, &room.code, Utc::now()),
            size_bytes,
            kind: kind_of(meta.kind.as_deref(), &room.format)?,
        };
        let created_at = self.desk.register(&new).await?;
        if let Err(e) = self.desk.store(new.id, content).await {
            // Sem o ficheiro, a biblioteca mostrava como pronta uma gravação que
            // não abre, e a quota contava-a.
            if let Err(e) = self.desk.discard(new.id).await {
                tracing::error!(id = %new.id, error = %e.message, "gravação sem ficheiro ficou na biblioteca");
            }
            return Err(e);
        }
        // Mede-se antes de responder: quem carrega recebe já a duração e a
        // resolução, e o `recording.ready` sai com elas.
        let (media, has_thumbnail) = self.desk.measure(new.id).await;
        tracing::info!(room = %room.code, id = %new.id, size_bytes, "recording stored");
        let ready = Ready {
            id: new.id,
            filename: &new.filename,
            size_bytes,
            room_code: &room.code,
            kind: new.kind,
            media: &media,
            source: "upload",
        };
        self.desk.announce(uploader, &ready).await;
        Ok(UploadResp {
            recording: Recording {
                id: new.id,
                room_id: new.room_id,
                uploader_id: new.uploader_id,
                filename: new.filename,
                size_bytes,
                created_at,
            },
            kind: new.kind.into(),
            status: "ready".into(),
            duration_ms: media.duration_ms,
            width: media.width,
            height: media.height,
            fps: media.fps,
            video_codec: media.video_codec,
            audio_codec: media.audio_codec,
            has_thumbnail,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;
    use delonix_meet_domain::content::recording_upload::{MediaInfo, Room};
    use std::sync::Mutex;

    const ANA: Uuid = Uuid::from_u128(1);

    #[derive(Default)]
    struct Library {
        disk_is_full: bool,
        done: Mutex<Vec<&'static str>>,
    }

    impl Library {
        fn note(&self, what: &'static str) {
            self.done.lock().unwrap().push(what);
        }
    }

    #[async_trait::async_trait]
    impl UploadRooms for &Library {
        async fn by_code(&self, code: &str) -> Result<Option<Room>, DomainError> {
            Ok((code == "abc").then(|| Room {
                id: Uuid::nil(),
                code: code.into(),
                format: "training".into(),
            }))
        }
        async fn took_part(&self, _: Uuid, user: Uuid) -> Result<bool, DomainError> {
            Ok(user == ANA)
        }
    }

    #[async_trait::async_trait]
    impl UploadDesk for &Library {
        async fn ensure_quota(&self, _: Uuid, bytes: i64) -> Result<(), DomainError> {
            match bytes > 4 {
                true => Err(DomainError::precondition("storage.quota_exceeded", "cheia")),
                false => Ok(()),
            }
        }
        async fn register(&self, _: &NewRecording) -> Result<DateTime<Utc>, DomainError> {
            self.note("row");
            Ok(Utc::now())
        }
        async fn store(&self, _: Uuid, _: &[u8]) -> Result<(), DomainError> {
            self.note("file");
            match self.disk_is_full {
                true => Err(DomainError::internal("disco cheio")),
                false => Ok(()),
            }
        }
        async fn discard(&self, _: Uuid) -> Result<(), DomainError> {
            self.note("row gone");
            Ok(())
        }
        async fn measure(&self, _: Uuid) -> (MediaInfo, bool) {
            (MediaInfo::default(), false)
        }
        async fn announce(&self, _: Uuid, _: &Ready<'_>) {
            self.note("announced");
        }
    }

    async fn upload(
        library: &Library,
        who: Uuid,
        room: &str,
        kind: Option<&str>,
        content: &[u8],
    ) -> Result<UploadResp, DomainError> {
        let service = RecordingUploadService {
            rooms: library,
            desk: library,
        };
        let meta = UploadMeta {
            name: None,
            kind: kind.map(Into::into),
        };
        service.upload(who, room, meta, content).await
    }

    #[tokio::test]
    async fn the_row_comes_before_the_file() {
        let library = Library::default();
        let r = upload(&library, ANA, "abc", None, b"webm").await.unwrap();
        assert_eq!((r.kind.as_str(), r.status.as_str()), ("training", "ready"));
        assert!(r.recording.filename.starts_with("abc-"));
        assert_eq!(*library.done.lock().unwrap(), ["row", "file", "announced"]);
    }

    #[tokio::test]
    async fn a_refused_upload_writes_nothing() {
        let library = Library::default();
        for (who, room, kind, content, code) in [
            (ANA, "abc", None, &b""[..], "invalid_argument"),
            (ANA, "xyz", None, b"webm", "not_found"),
            (Uuid::nil(), "abc", None, b"webm", "room.not_participant"),
            (ANA, "abc", None, b"grande", "storage.quota_exceeded"),
            (ANA, "abc", Some("outro"), b"webm", "invalid_argument"),
        ] {
            let refused = upload(&library, who, room, kind, content).await;
            assert_eq!(refused.unwrap_err().code, code);
        }
        assert!(library.done.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_file_that_did_not_fit_leaves_no_recording_behind() {
        let library = Library {
            disk_is_full: true,
            ..Library::default()
        };
        assert!(upload(&library, ANA, "abc", None, b"webm").await.is_err());
        assert_eq!(*library.done.lock().unwrap(), ["row", "file", "row gone"]);
    }
}
