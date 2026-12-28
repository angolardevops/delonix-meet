//! Casos de uso do leitor de gravações.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    content::{
        recording_captions::ensure_manager,
        recording_library::{Entry, Shelf},
        recording_reader::{self as rules, ParticipantPosition, ReaderRepository, Thumbnails},
        recording_sharing::ShowingGate,
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::{
    recording_library::RecordingItem,
    recording_reader::{
        PageWanted, Participant, ParticipantPage, PublishReq, RecordingReader, Segment, Transcript,
    },
};
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::{
    account_mail::record,
    recording_library::{item, seen},
};

const DEFAULT_PAGE_SIZE: i64 = 50;
const MAX_PAGE_SIZE: i64 = 100;

pub struct RecordingReaderService<S, G, R, T, A> {
    pub shelf: S,
    pub gate: G,
    pub repository: R,
    pub thumbnails: T,
    pub audit: A,
}

fn bad(message: impl Into<String>) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

fn size(wanted: &PageWanted) -> Result<i64, DomainError> {
    match wanted.page_size {
        None => Ok(DEFAULT_PAGE_SIZE),
        Some(n) if (1..=MAX_PAGE_SIZE).contains(&n) => Ok(n),
        Some(_) => Err(bad(format!("page_size must be 1-{MAX_PAGE_SIZE}"))),
    }
}

fn cursor(wanted: &PageWanted) -> Result<Option<ParticipantPosition>, DomainError> {
    match wanted.page_token.as_deref() {
        None | Some("") => Ok(None),
        Some(token) => decode_cursor(token)
            .map(Some)
            .ok_or_else(|| bad("page_token inválido")),
    }
}

/// Cursor opaco `(instante, id)`. O cliente não o interpreta.
fn encode_cursor(at: DateTime<Utc>, id: Uuid) -> String {
    URL_SAFE_NO_PAD.encode(format!("{}.{id}", at.timestamp_micros()))
}

fn decode_cursor(token: &str) -> Option<ParticipantPosition> {
    let raw = URL_SAFE_NO_PAD.decode(token).ok()?;
    let text = String::from_utf8(raw).ok()?;
    let (micros, id) = text.split_once('.')?;
    let at = DateTime::<Utc>::from_timestamp_micros(micros.parse().ok()?)?;
    Some((at, id.parse().ok()?))
}

/// `people` traz um a mais do que `size` quando há outra página.
fn page(mut people: Vec<rules::Participant>, size: i64) -> ParticipantPage {
    let size = usize::try_from(size).unwrap_or_default();
    let more = people.len() > size;
    people.truncate(size);
    let last = people.last().filter(|_| more);
    let next_page_token = last.map(|p| encode_cursor(p.joined_at, p.user_id));
    let items = people.into_iter().map(|p| Participant {
        user_id: p.user_id,
        username: p.username,
        joined_at: p.joined_at,
    });
    ParticipantPage {
        items: items.collect(),
        next_page_token,
    }
}

impl<S: Shelf, G, R: ReaderRepository, T: Thumbnails, A: AuditSink>
    RecordingReaderService<S, G, R, T, A>
{
    /// O JPEG da miniatura.
    pub async fn thumbnail(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
    ) -> Result<Vec<u8>, DomainError> {
        seen(&self.shelf, recording_id, user_id).await?;
        let image = self.thumbnails.read(recording_id).await;
        image.ok_or_else(not_found)
    }

    async fn directly_related(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        refusal: &'static str,
    ) -> Result<Entry, DomainError> {
        let entry = seen(&self.shelf, recording_id, user_id).await?;
        rules::ensure_direct_relation(entry.facts().has_direct_relation(), refusal)?;
        Ok(entry)
    }

    async fn people(
        &self,
        room: Uuid,
        wanted: &PageWanted,
    ) -> Result<ParticipantPage, DomainError> {
        let (size, after) = (size(wanted)?, cursor(wanted)?);
        let people = self.repository.participants(room, after, size + 1).await?;
        Ok(page(people, size))
    }

    async fn note(&self, me: Uuid, action: &str, recording: Uuid) {
        record(&self.audit, me, action, &recording.to_string()).await;
    }
}

impl<S, G, R, T, A> RecordingReader for RecordingReaderService<S, G, R, T, A>
where
    S: Shelf,
    G: ShowingGate,
    R: ReaderRepository,
    T: Thumbnails,
    A: AuditSink,
{
    async fn publish(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        publication: PublishReq,
    ) -> Result<RecordingItem, DomainError> {
        // Publicar é MOSTRAR A OUTREM, como partilhar e como o link público:
        // pede a porta deles, não «gerir metadados». Ver a R306 — sem isto, um
        // papel a quem a organização negava `recordings.publish` publicava a
        // gravação de um colega.
        let showable = self.gate.showable(recording_id, user_id).await?;
        rules::check_visibility(&publication.visibility)?;
        showable.ensure_file()?;
        self.repository.set_published(recording_id, true).await?;
        self.note(user_id, "recording.published", recording_id)
            .await;
        Ok(item(seen(&self.shelf, recording_id, user_id).await?, None))
    }

    async fn unpublish(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
    ) -> Result<RecordingItem, DomainError> {
        // De propósito, não é a porta de publicar (R304).
        let entry = seen(&self.shelf, recording_id, user_id).await?;
        ensure_manager(entry.facts().can_manage())?;
        self.repository.set_published(recording_id, false).await?;
        self.note(user_id, "recording.unpublished", recording_id)
            .await;
        Ok(item(seen(&self.shelf, recording_id, user_id).await?, None))
    }

    async fn count_view(&self, user_id: Uuid, recording_id: Uuid) -> Result<(), DomainError> {
        let entry = seen(&self.shelf, recording_id, user_id).await?;
        entry.require_file()?;
        self.repository.count_view(recording_id, user_id).await
    }

    async fn participants(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        page: PageWanted,
    ) -> Result<ParticipantPage, DomainError> {
        let refusal = "recording.participants_forbidden";
        let entry = self.directly_related(user_id, recording_id, refusal);
        self.people(entry.await?.room_id, &page).await
    }

    async fn room_participants(
        &self,
        user_id: Uuid,
        room_code: &str,
        page: PageWanted,
    ) -> Result<ParticipantPage, DomainError> {
        // Uma sala onde não se esteve e um código que não existe respondem o
        // mesmo.
        let visit = self.shelf.room(room_code, user_id).await?;
        let visit = visit.filter(|v| v.was_there).ok_or_else(not_found)?;
        self.people(visit.room_id, &page).await
    }

    async fn transcript(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
    ) -> Result<Transcript, DomainError> {
        let refusal = "recording.transcript_forbidden";
        self.directly_related(user_id, recording_id, refusal)
            .await?;
        let found = self.repository.transcript(recording_id).await?;
        let found = found.ok_or_else(not_found)?;
        let segments = found.segments.into_iter().map(|s| Segment {
            start_ms: s.start_ms,
            end_ms: s.end_ms,
            text: s.text,
            confidence: s.confidence,
        });
        Ok(Transcript {
            recording_id,
            status: found.status.into(),
            progress_pct: found.progress_pct,
            language: found.language,
            confidence: found.confidence,
            transcribed_at: found.transcribed_at,
            error: found.error,
            text: found.text,
            segments: segments.collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording_library::tests::{OneTape, DEPARTED, GUEST, OWNER, STRANGER, TAPE};
    use delonix_meet_domain::content::recording_sharing::Showable;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    /// O que se escreveu, por ordem.
    #[derive(Default)]
    struct Written(Mutex<Vec<&'static str>>);

    #[async_trait::async_trait]
    impl ReaderRepository for Written {
        async fn set_published(&self, _: Uuid, on: bool) -> Result<(), DomainError> {
            let what = if on { "published" } else { "private" };
            self.0.lock().unwrap().push(what);
            Ok(())
        }
        async fn count_view(&self, _: Uuid, _: Uuid) -> Result<(), DomainError> {
            self.0.lock().unwrap().push("view");
            Ok(())
        }
        async fn participants(
            &self,
            _: Uuid,
            _: Option<ParticipantPosition>,
            _: i64,
        ) -> Result<Vec<rules::Participant>, DomainError> {
            Ok(vec![])
        }
        async fn transcript(&self, _: Uuid) -> Result<Option<rules::Transcript>, DomainError> {
            Ok(None)
        }
    }

    /// Só `OWNER` a pode mostrar a outrem.
    struct Showing;

    #[async_trait::async_trait]
    impl ShowingGate for Showing {
        async fn showable(&self, _: Uuid, user: Uuid) -> Result<Showable, DomainError> {
            let owner = (user == OWNER).then(|| Showable {
                status: "ready".into(),
            });
            owner.ok_or_else(|| DomainError::forbidden("authz.missing_capability"))
        }
    }

    struct NoImage;

    #[async_trait::async_trait]
    impl Thumbnails for NoImage {
        async fn read(&self, _: Uuid) -> Option<Vec<u8>> {
            Some(vec![1])
        }
    }

    fn code<T>(r: Result<T, DomainError>) -> String {
        r.err().unwrap().code.to_string()
    }

    #[tokio::test]
    async fn who_watches_does_not_publish_and_who_left_reads_nothing() {
        let s = RecordingReaderService {
            shelf: OneTape::default(),
            gate: Showing,
            repository: Written::default(),
            thumbnails: NoImage,
            audit: RecordingAuditSink::default(),
        };
        let to = |visibility: &str| PublishReq {
            visibility: visibility.into(),
        };
        let refused = s.publish(GUEST, TAPE, to("org")).await;
        assert_eq!(code(refused), "authz.missing_capability");
        assert_eq!(
            code(s.publish(OWNER, TAPE, to("todos")).await),
            "invalid_argument"
        );
        assert_eq!(code(s.unpublish(GUEST, TAPE).await), "permission_denied");
        for gone in [DEPARTED, STRANGER] {
            assert_eq!(code(s.count_view(gone, TAPE).await), "not_found");
            assert_eq!(code(s.thumbnail(gone, TAPE).await), "not_found");
            assert_eq!(code(s.transcript(gone, TAPE).await), "not_found");
            let people = s.participants(gone, TAPE, PageWanted::default()).await;
            assert_eq!(code(people), "not_found");
        }
        let outside = s.room_participants(STRANGER, "abc", PageWanted::default());
        assert_eq!(code(outside.await), "not_found");
        assert!(s.repository.0.lock().unwrap().is_empty() && s.audit.entries().is_empty());

        s.publish(OWNER, TAPE, to("org")).await.unwrap();
        s.unpublish(OWNER, TAPE).await.unwrap();
        s.count_view(GUEST, TAPE).await.unwrap();
        let written = s.repository.0.lock().unwrap().clone();
        assert_eq!(written, ["published", "private", "view"]);
        assert_eq!(s.audit.entries().len(), 2);
    }

    #[test]
    fn cursor_ida_e_volta() {
        let at = DateTime::<Utc>::from_timestamp_micros(1_789_000_000_123_456).unwrap();
        let id = Uuid::new_v4();
        assert_eq!(decode_cursor(&encode_cursor(at, id)), Some((at, id)));
        assert_eq!(decode_cursor("lixo"), None);
        assert_eq!(decode_cursor(""), None);
    }

    #[test]
    fn page_size_fora_do_intervalo_e_recusado_e_nao_cortado() {
        let q = PageWanted {
            page_size: Some(500),
            page_token: None,
        };
        assert!(size(&q).is_err());
        assert_eq!(size(&PageWanted::default()).unwrap(), DEFAULT_PAGE_SIZE);
    }

    #[test]
    fn a_page_has_a_cursor_only_when_there_is_more() {
        // Microssegundos: é a resolução do `timestamptz` de onde o cursor vem.
        let at = DateTime::<Utc>::from_timestamp_micros(Utc::now().timestamp_micros()).unwrap();
        let people: Vec<rules::Participant> = (1..4)
            .map(|n| rules::Participant {
                user_id: Uuid::from_u128(n),
                username: "ana".into(),
                joined_at: at,
            })
            .collect();
        let cut = page(people.clone(), 2);
        assert_eq!(cut.items.len(), 2);
        let next = cut.next_page_token.as_deref().and_then(decode_cursor);
        assert_eq!(next, Some((at, Uuid::from_u128(2))));
        // Na última página o cursor sai como `null`, não desaparece.
        let last = serde_json::to_value(page(people, 3)).unwrap();
        assert!(last.as_object().unwrap()["next_page_token"].is_null());
    }
}
