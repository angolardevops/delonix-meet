//! Casos de uso da biblioteca de gravações.

use std::collections::HashMap;

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    content::{
        recording::{self as rules, LibraryScope},
        recording_library::{ensure_was_there, Change, Entry, Shelf},
        recording_notes::ensure_manager,
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::recording_library::{RecordingItem, RecordingLibrary, UpdateRecordingReq};
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::account_mail::record;

pub struct RecordingLibraryService<S, A> {
    pub shelf: S,
    pub audit: A,
}

/// Como sai para quem pede.
#[must_use]
pub fn item(e: Entry, snippet: Option<String>) -> RecordingItem {
    let facts = e.facts();
    let pf = e.processing_facts();
    let file = rules::file_status(pf);
    let state = rules::display_state(file, e.published).to_string();
    let transcript_status = rules::transcript_status(pf).as_str().to_string();
    let status = file.as_str().to_string();
    RecordingItem {
        id: e.id,
        room_id: e.room_id,
        room_code: e.room_code,
        uploader_id: e.uploader_id,
        uploader_name: e.uploader_name,
        filename: e.filename,
        size_bytes: e.size_bytes,
        created_at: e.created_at,
        // `owned` foi sempre «participou na sala» (ver o teste de conteúdo).
        owned: e.participant,
        share_count: e.share_count,
        can_download: facts.can_download(),
        can_manage: facts.can_manage(),
        status,
        failure_reason: e.failure_reason,
        state,
        progress_pct: e.progress_pct,
        kind: e.kind,
        duration_ms: e.duration_ms,
        width: e.width,
        height: e.height,
        fps: e.fps,
        video_codec: e.video_codec,
        audio_codec: e.audio_codec,
        has_thumbnail: e.has_thumbnail,
        transcript_status,
        transcript_language: e.transcript_language,
        transcribed_at: e.transcribed_at,
        chapter_count: e.chapter_count,
        comment_count: e.comment_count,
        view_count: e.view_count,
        participant_count: e.participant_count,
        caption_languages: e.caption_languages,
        description: e.description,
        tags: e.tags,
        visibility: e.visibility,
        published_at: e.published_at,
        uploader_org_id: e.uploader_org_id,
        uploader_org_name: e.uploader_org_name,
        snippet,
    }
}

/// A gravação para quem a pode ver de alguma forma. Não existir e não chegar lá
/// respondem o mesmo: não se confirma que existe.
pub async fn seen(shelf: &impl Shelf, id: Uuid, viewer: Uuid) -> Result<Entry, DomainError> {
    let found = shelf.find(id, viewer).await?;
    found.filter(|e| e.facts().can_see()).ok_or_else(not_found)
}

/// As de `ids` que `viewer` vê nessa biblioteca, na mesma ordem.
pub async fn pick(
    shelf: &impl Shelf,
    viewer: Uuid,
    scope: LibraryScope,
    ids: &[Uuid],
) -> Result<Vec<RecordingItem>, DomainError> {
    let found = shelf.by_ids(ids, viewer).await?;
    let mut by_id: HashMap<Uuid, Entry> = found
        .into_iter()
        .filter(|e| e.facts().listed_in(scope, e.published))
        .map(|e| (e.id, e))
        .collect();
    let ordered = ids.iter().filter_map(|id| by_id.remove(id));
    Ok(ordered.map(|e| item(e, None)).collect())
}

/// Um `q` vazio não filtra; um `q` só com pontuação é erro de quem pede, não
/// «tudo» nem «nada» em silêncio.
fn search_terms(q: Option<&str>) -> Result<Option<String>, DomainError> {
    let Some(text) = q.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    let terms = rules::search_query(text).ok_or_else(|| {
        DomainError::invalid(
            "recording.invalid_query",
            "a pesquisa tem de ter pelo menos uma letra ou dígito",
        )
        .with_field("q", "letras e dígitos")
    })?;
    Ok(Some(terms))
}

impl<S: Shelf, A: AuditSink> RecordingLibrary for RecordingLibraryService<S, A> {
    async fn all(
        &self,
        user_id: Uuid,
        scope: Option<String>,
        q: Option<String>,
    ) -> Result<Vec<RecordingItem>, DomainError> {
        let scope = LibraryScope::parse(scope.as_deref())?;
        let terms = search_terms(q.as_deref())?;
        let found = self.shelf.library(user_id, scope, terms.as_deref()).await?;
        let mut snippets = HashMap::new();
        if let Some(terms) = &terms {
            let ids: Vec<Uuid> = found.iter().map(|e| e.id).collect();
            snippets.extend(self.shelf.snippets(&ids, terms).await?);
        }
        let items = found.into_iter().map(|e| {
            let snippet = snippets.remove(&e.id);
            item(e, snippet)
        });
        Ok(items.collect())
    }

    async fn one(&self, user_id: Uuid, recording_id: Uuid) -> Result<RecordingItem, DomainError> {
        Ok(item(seen(&self.shelf, recording_id, user_id).await?, None))
    }

    async fn in_room(
        &self,
        user_id: Uuid,
        room_code: &str,
    ) -> Result<Vec<RecordingItem>, DomainError> {
        let visit = self.shelf.room(room_code, user_id).await?;
        let visit = visit.ok_or_else(not_found)?;
        ensure_was_there(visit)?;
        let found = self.shelf.in_room(visit.room_id, user_id).await?;
        // Ter estado na sala não chega: quem saiu da organização do dono já não
        // chega à gravação, e lia aqui a descrição e as etiquetas dela. Quem
        // paginar isto passa o filtro para a consulta, senão as páginas
        // encolhem.
        let visible = found.into_iter().filter(|e| e.facts().can_see());
        Ok(visible.map(|e| item(e, None)).collect())
    }

    async fn update(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        change: UpdateRecordingReq,
    ) -> Result<RecordingItem, DomainError> {
        let entry = seen(&self.shelf, recording_id, user_id).await?;
        ensure_manager(entry.facts().can_manage())?;
        // Valida tudo ANTES de escrever.
        let text = change.filename.as_deref();
        let filename = text.map(rules::validate_filename).transpose()?;
        let text = change.description.as_deref();
        let description = text.map(rules::validate_description).transpose()?;
        let tags = change.tags.as_deref();
        let tags = tags.map(rules::normalize_tags).transpose()?;
        let kind = change.kind.as_deref();
        let kind = kind.map(rules::Kind::parse).transpose()?;
        let change = Change {
            filename,
            description,
            tags,
            kind,
        };
        self.shelf.update(recording_id, &change).await?;
        let summary = recording_id.to_string();
        record(&self.audit, user_id, "recording.updated", &summary).await;
        self.one(user_id, recording_id).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::Utc;
    use delonix_meet_domain::content::recording_library::RoomVisit;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    pub(crate) const OWNER: Uuid = Uuid::from_u128(1);
    pub(crate) const GUEST: Uuid = Uuid::from_u128(2);
    pub(crate) const DEPARTED: Uuid = Uuid::from_u128(3);
    pub(crate) const STRANGER: Uuid = Uuid::from_u128(4);
    pub(crate) const TAPE: Uuid = Uuid::from_u128(9);

    /// Uma gravação, de `OWNER`. `DEPARTED` esteve na sala e saiu da
    /// organização.
    #[derive(Default)]
    pub(crate) struct OneTape(Mutex<Vec<Change>>);

    pub(crate) fn tape(viewer: Uuid) -> Entry {
        Entry {
            id: TAPE,
            room_id: Uuid::nil(),
            room_code: "abc".into(),
            uploader_id: OWNER,
            uploader_name: "ana".into(),
            filename: "a.webm".into(),
            size_bytes: 4,
            created_at: Utc::now(),
            status: "ready".into(),
            failure_reason: None,
            transcribed: false,
            transcription_failed: false,
            lease_active: false,
            kind: "meeting".into(),
            duration_ms: None,
            width: None,
            height: None,
            fps: None,
            video_codec: None,
            audio_codec: None,
            has_thumbnail: false,
            progress_pct: None,
            transcript_language: None,
            transcribed_at: None,
            description: String::new(),
            tags: vec![],
            visibility: "private".into(),
            published_at: None,
            published: false,
            is_uploader: viewer == OWNER,
            participant: viewer != STRANGER,
            shared: false,
            org_admin: false,
            active_member: viewer == OWNER || viewer == GUEST,
            archived_member: viewer == DEPARTED,
            published_to_my_org: false,
            share_count: 0,
            chapter_count: 0,
            comment_count: 0,
            view_count: 0,
            participant_count: 0,
            caption_languages: vec![],
            uploader_org_id: None,
            uploader_org_name: None,
        }
    }

    #[async_trait::async_trait]
    impl Shelf for OneTape {
        async fn find(&self, id: Uuid, viewer: Uuid) -> Result<Option<Entry>, DomainError> {
            Ok((id == TAPE).then(|| tape(viewer)))
        }
        async fn by_ids(&self, ids: &[Uuid], viewer: Uuid) -> Result<Vec<Entry>, DomainError> {
            Ok(ids
                .contains(&TAPE)
                .then(|| tape(viewer))
                .into_iter()
                .collect())
        }
        async fn room(&self, code: &str, viewer: Uuid) -> Result<Option<RoomVisit>, DomainError> {
            Ok((code == "abc").then_some(RoomVisit {
                room_id: Uuid::nil(),
                was_there: viewer != STRANGER,
            }))
        }
        async fn in_room(&self, _: Uuid, viewer: Uuid) -> Result<Vec<Entry>, DomainError> {
            Ok(vec![tape(viewer)])
        }
        async fn library(
            &self,
            viewer: Uuid,
            _: LibraryScope,
            _: Option<&str>,
        ) -> Result<Vec<Entry>, DomainError> {
            Ok(vec![tape(viewer)])
        }
        async fn snippets(&self, _: &[Uuid], q: &str) -> Result<Vec<(Uuid, String)>, DomainError> {
            Ok(vec![(TAPE, format!("«{q}»"))])
        }
        async fn update(&self, _: Uuid, change: &Change) -> Result<(), DomainError> {
            self.0.lock().unwrap().push(change.clone());
            Ok(())
        }
    }

    fn service() -> RecordingLibraryService<OneTape, RecordingAuditSink> {
        RecordingLibraryService {
            shelf: OneTape::default(),
            audit: RecordingAuditSink::default(),
        }
    }

    fn rename(filename: &str) -> UpdateRecordingReq {
        UpdateRecordingReq {
            filename: Some(filename.into()),
            description: None,
            tags: None,
            kind: None,
        }
    }

    #[tokio::test]
    async fn who_left_the_organisation_no_longer_finds_it_anywhere() {
        let s = service();
        assert!(s.one(GUEST, TAPE).await.is_ok());
        assert_eq!(s.in_room(GUEST, "abc").await.unwrap().len(), 1);
        for gone in [DEPARTED, STRANGER] {
            assert_eq!(s.one(gone, TAPE).await.err().unwrap().code, "not_found");
            let picked = pick(&s.shelf, gone, LibraryScope::Mine, &[TAPE]).await;
            assert!(picked.unwrap().is_empty());
        }
        assert!(s.in_room(DEPARTED, "abc").await.unwrap().is_empty());
        let outside = s.in_room(STRANGER, "abc").await;
        assert_eq!(outside.err().unwrap().code, "room.not_participant");
        let unknown = s.in_room(OWNER, "xyz").await;
        assert_eq!(unknown.err().unwrap().code, "not_found");
    }

    #[tokio::test]
    async fn only_who_manages_it_changes_it_and_only_with_valid_data() {
        let s = service();
        let refused = s.update(GUEST, TAPE, rename("b")).await;
        assert_eq!(refused.err().unwrap().code, "recording.not_manager");
        let invalid = s.update(OWNER, TAPE, rename("  ")).await;
        assert_eq!(invalid.err().unwrap().code, "recording.invalid_filename");
        assert!(s.shelf.0.lock().unwrap().is_empty() && s.audit.entries().is_empty());
        s.update(OWNER, TAPE, rename("b")).await.unwrap();
        let written = s.shelf.0.lock().unwrap()[0].clone();
        assert_eq!(written.filename.as_deref(), Some("b"));
        assert!(written.tags.is_none());
        assert_eq!(s.audit.entries().len(), 1);
    }

    #[tokio::test]
    async fn a_search_brings_the_excerpt_and_needs_a_letter() {
        let s = service();
        let q = |q: &str| Some(q.to_string());
        assert!(s.all(OWNER, None, None).await.unwrap()[0].snippet.is_none());
        assert!(s.all(OWNER, None, q(" ")).await.unwrap()[0]
            .snippet
            .is_none());
        let found = s.all(OWNER, None, q("acta")).await.unwrap();
        assert!(found[0].snippet.as_deref().unwrap().contains("acta"));
        let empty = s.all(OWNER, None, q("?!")).await;
        assert_eq!(empty.err().unwrap().code, "recording.invalid_query");
        let scope = s.all(OWNER, Some("tudo".into()), None).await;
        assert_eq!(scope.err().unwrap().code, "recording.invalid_scope");
    }
}
