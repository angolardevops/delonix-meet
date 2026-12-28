//! Casos de uso dos recortes de uma gravação. A composição é da fila.

use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::{
    content::{
        clip::validate,
        recording_captions::ensure_manager,
        recording_clips::{self as rules, ClipFiles, ClipRepository},
        recording_library::{Entry, Shelf},
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::recording_clips::{Clip, ClipPage, CreateClipReq, RecordingClips};
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::{account_mail::record, recording_library::seen};

pub struct RecordingClipsService<S, R, F, A> {
    pub shelf: S,
    pub clips: R,
    pub files: F,
    pub audit: A,
}

/// O ficheiro de um recorte, e o rótulo que lhe dá o nome.
#[derive(Debug)]
pub struct Video {
    pub label: String,
    pub bytes: Vec<u8>,
}

fn dto(c: rules::Clip) -> Clip {
    Clip {
        id: c.id,
        recording_id: c.recording_id,
        created_by: c.created_by,
        kind: c.kind,
        label: c.label,
        start_ms: c.start_ms,
        end_ms: c.end_ms,
        focus: c.focus,
        captions_lang: c.captions_lang,
        status: c.status,
        progress: c.progress,
        attempts: c.attempts,
        size_bytes: c.size_bytes,
        duration_ms: c.duration_ms,
        error_code: c.error_code,
        created_at: c.created_at,
        ready_at: c.ready_at,
    }
}

impl<S: Shelf, R: ClipRepository, F: ClipFiles, A: AuditSink> RecordingClipsService<S, R, F, A> {
    async fn managed(&self, user_id: Uuid, recording_id: Uuid) -> Result<Entry, DomainError> {
        let entry = seen(&self.shelf, recording_id, user_id).await?;
        ensure_manager(entry.facts().can_manage())?;
        Ok(entry)
    }

    /// Ver um recorte é ver a gravação.
    async fn found(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        id: Uuid,
    ) -> Result<rules::Clip, DomainError> {
        seen(&self.shelf, recording_id, user_id).await?;
        let clip = self.clips.find(recording_id, id).await?;
        clip.ok_or_else(not_found)
    }

    pub async fn video(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        id: Uuid,
    ) -> Result<Video, DomainError> {
        let clip = self.found(user_id, recording_id, id).await?;
        clip.ensure_downloadable()?;
        let bytes = self.files.video(id).await.ok_or_else(not_found)?;
        Ok(Video {
            label: clip.label,
            bytes,
        })
    }
}

impl<S, R, F, A> RecordingClips for RecordingClipsService<S, R, F, A>
where
    S: Shelf,
    R: ClipRepository,
    F: ClipFiles,
    A: AuditSink,
{
    async fn request(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        wanted: CreateClipReq,
    ) -> Result<Clip, DomainError> {
        let entry = self.managed(user_id, recording_id).await?;
        // Recortar uma gravação ainda a compor não dá nada.
        entry.require_file()?;
        let wanted = validate(
            &wanted.kind,
            &wanted.label,
            wanted.start_ms,
            wanted.end_ms,
            wanted.focus.as_deref(),
            wanted.captions_lang.as_deref(),
            entry.duration_ms,
        )?;
        let clip = self.clips.request(recording_id, user_id, &wanted).await?;
        let summary = format!("{} ({})", clip.id, wanted.kind.as_str());
        record(&self.audit, user_id, "recording.clip_requested", &summary).await;
        Ok(dto(clip))
    }

    async fn all(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        page: PageRequest,
    ) -> Result<ClipPage, DomainError> {
        seen(&self.shelf, recording_id, user_id).await?;
        let (size, after) = (page.size(), page.cursor()?);
        let limit = i64::from(size) + 1;
        let found = self.clips.list(recording_id, after, limit).await?;
        let page = Page::from_overfetch(found, size, |c| (c.created_at, c.id));
        Ok(ClipPage {
            items: page.items.into_iter().map(dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn one(&self, user_id: Uuid, recording_id: Uuid, id: Uuid) -> Result<Clip, DomainError> {
        Ok(dto(self.found(user_id, recording_id, id).await?))
    }

    async fn captions(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        id: Uuid,
    ) -> Result<String, DomainError> {
        let clip = self.found(user_id, recording_id, id).await?;
        if clip.captions_lang.is_none() {
            return Err(not_found());
        }
        self.files.subtitles(id).await.ok_or_else(not_found)
    }

    async fn delete(&self, user_id: Uuid, recording_id: Uuid, id: Uuid) -> Result<(), DomainError> {
        self.managed(user_id, recording_id).await?;
        if !self.clips.remove(recording_id, id).await? {
            return Err(not_found());
        }
        // Os ficheiros depois da linha: a ordem inversa deixava uma linha a
        // apontar para nada.
        self.files.discard(id).await;
        let summary = id.to_string();
        record(&self.audit, user_id, "recording.clip_deleted", &summary).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording_library::tests::{OneTape, DEPARTED, GUEST, OWNER, STRANGER, TAPE};
    use chrono::Utc;
    use delonix_meet_domain::content::{clip::Request, recording_clips::ClipPosition};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    /// Um recorte com este estado; o que se escreveu, por ordem.
    struct OneClip {
        status: &'static str,
        log: Mutex<Vec<&'static str>>,
    }

    impl OneClip {
        fn clip(&self) -> rules::Clip {
            rules::Clip {
                id: TAPE,
                recording_id: TAPE,
                created_by: OWNER,
                kind: "clip".into(),
                label: "a".into(),
                start_ms: 0,
                end_ms: 1,
                focus: "center".into(),
                captions_lang: None,
                status: self.status.into(),
                progress: 0.0,
                attempts: 0,
                size_bytes: None,
                duration_ms: None,
                error_code: None,
                created_at: Utc::now(),
                ready_at: None,
            }
        }
    }

    #[async_trait::async_trait]
    impl ClipRepository for OneClip {
        async fn request(&self, _: Uuid, _: Uuid, _: &Request) -> Result<rules::Clip, DomainError> {
            self.log.lock().unwrap().push("requested");
            Ok(self.clip())
        }
        async fn list(
            &self,
            _: Uuid,
            _: Option<ClipPosition>,
            _: i64,
        ) -> Result<Vec<rules::Clip>, DomainError> {
            Ok(vec![self.clip()])
        }
        async fn find(&self, _: Uuid, id: Uuid) -> Result<Option<rules::Clip>, DomainError> {
            Ok((id == TAPE).then(|| self.clip()))
        }
        async fn remove(&self, _: Uuid, id: Uuid) -> Result<bool, DomainError> {
            self.log.lock().unwrap().push("row");
            Ok(id == TAPE)
        }
    }

    #[derive(Default)]
    struct Disk(Mutex<u32>);

    #[async_trait::async_trait]
    impl ClipFiles for Disk {
        async fn video(&self, _: Uuid) -> Option<Vec<u8>> {
            Some(vec![1])
        }
        async fn subtitles(&self, _: Uuid) -> Option<String> {
            Some("WEBVTT\n".into())
        }
        async fn discard(&self, _: Uuid) {
            *self.0.lock().unwrap() += 1;
        }
    }

    type Service = RecordingClipsService<OneTape, OneClip, Disk, RecordingAuditSink>;

    fn service(status: &'static str) -> Service {
        RecordingClipsService {
            shelf: OneTape::default(),
            clips: OneClip {
                status,
                log: Mutex::default(),
            },
            files: Disk::default(),
            audit: RecordingAuditSink::default(),
        }
    }

    fn wanted(end_ms: i64) -> CreateClipReq {
        CreateClipReq {
            kind: "clip".into(),
            label: "momento".into(),
            start_ms: 0,
            end_ms,
            focus: None,
            captions_lang: None,
        }
    }

    fn code<T>(r: Result<T, DomainError>) -> String {
        r.err().unwrap().code.to_string()
    }

    #[tokio::test]
    async fn a_clip_is_as_visible_as_its_recording() {
        let s = service("ready");
        assert!(s.video(GUEST, TAPE, TAPE).await.is_ok());
        let page = s.all(GUEST, TAPE, PageRequest::default()).await.unwrap();
        assert_eq!(page.items.len(), 1);
        // Existe, mas não se pediram legendas.
        assert_eq!(code(s.captions(GUEST, TAPE, TAPE).await), "not_found");
        for gone in [DEPARTED, STRANGER] {
            assert_eq!(code(s.one(gone, TAPE, TAPE).await), "not_found");
            assert_eq!(code(s.video(gone, TAPE, TAPE).await), "not_found");
            let all = s.all(gone, TAPE, PageRequest::default()).await;
            assert_eq!(code(all), "not_found");
            assert_eq!(code(s.delete(gone, TAPE, TAPE).await), "not_found");
        }
        let unfinished = service("processing").video(OWNER, TAPE, TAPE).await;
        assert!(unfinished.is_err());
    }

    #[tokio::test]
    async fn only_who_manages_the_recording_cuts_and_deletes() {
        let s = service("ready");
        let refused = s.request(GUEST, TAPE, wanted(60_000)).await;
        assert_eq!(code(refused), "permission_denied");
        assert_eq!(code(s.delete(GUEST, TAPE, TAPE).await), "permission_denied");
        assert!(s.request(OWNER, TAPE, wanted(0)).await.is_err());
        assert!(s.clips.log.lock().unwrap().is_empty());
        s.request(OWNER, TAPE, wanted(60_000)).await.unwrap();
        // O que não existia não leva ficheiros de ninguém.
        assert_eq!(code(s.delete(OWNER, TAPE, OWNER).await), "not_found");
        assert_eq!(*s.files.0.lock().unwrap(), 0);
        s.delete(OWNER, TAPE, TAPE).await.unwrap();
        assert_eq!(*s.files.0.lock().unwrap(), 1);
        assert_eq!(*s.clips.log.lock().unwrap(), ["requested", "row", "row"]);
        assert_eq!(s.audit.entries().len(), 2);
    }
}
