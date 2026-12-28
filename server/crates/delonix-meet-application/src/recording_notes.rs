//! Casos de uso dos capítulos e dos comentários de uma gravação.

use chrono::{DateTime, Utc};
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::{
    content::{
        recording as limits,
        recording_notes::{self as rules, ChapterRepository, CommentRepository, RecordingAccess},
    },
    identity::own_account::not_found,
    scheduling::minutes::Redactor,
};
use delonix_meet_facade::recording_notes::{
    Chapter, ChapterPage, Comment, CommentPage, CreateChapterReq, CreateCommentReq, RecordingNotes,
    UpdateCommentReq,
};
use seiva_core::ports::AuditSink;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::account_mail::record;

pub struct RecordingNotesService<G, C, M, D, A> {
    pub access: G,
    pub chapters: C,
    pub comments: M,
    pub redactor: D,
    pub audit: A,
}

#[derive(Serialize, Deserialize)]
struct ChapterCursor {
    at: i64,
    id: Uuid,
}

#[derive(Serialize, Deserialize)]
struct CommentCursor {
    k: i64,
    at: DateTime<Utc>,
    id: Uuid,
}

fn chapter(c: rules::Chapter) -> Chapter {
    Chapter {
        id: c.id,
        recording_id: c.recording_id,
        t_ms: c.t_ms,
        title: c.title,
        source: c.source,
        created_by: c.created_by,
        created_at: c.created_at,
    }
}

fn comment(c: rules::Comment) -> Comment {
    Comment {
        id: c.id,
        recording_id: c.recording_id,
        t_ms: c.t_ms,
        body: c.body,
        user_id: c.user_id,
        username: c.username,
        created_at: c.created_at,
        edited_at: c.edited_at,
    }
}

impl<G: RecordingAccess, C, M: CommentRepository, D: Redactor, A>
    RecordingNotesService<G, C, M, D, A>
{
    async fn seen(&self, recording_id: Uuid, user_id: Uuid) -> Result<rules::Seen, DomainError> {
        rules::ensure_seen(self.access.seen(recording_id, user_id).await?)
    }

    async fn managed(&self, recording_id: Uuid, user_id: Uuid) -> Result<rules::Seen, DomainError> {
        let seen = self.seen(recording_id, user_id).await?;
        rules::ensure_manager(seen.can_manage)?;
        Ok(seen)
    }

    async fn find_comment(
        &self,
        recording_id: Uuid,
        id: Uuid,
    ) -> Result<rules::Comment, DomainError> {
        let found = self.comments.find(recording_id, id).await?;
        found.ok_or_else(not_found)
    }

    /// DLP antes de qualquer byte chegar à base: um comentário é lido por toda
    /// a gente que vê a gravação, e pode sair num export.
    fn clean(&self, body: &str) -> Result<String, DomainError> {
        Ok(self.redactor.redact(&limits::validate_comment_body(body)?))
    }
}

impl<G, C, M, D, A> RecordingNotes for RecordingNotesService<G, C, M, D, A>
where
    G: RecordingAccess,
    C: ChapterRepository,
    M: CommentRepository,
    D: Redactor,
    A: AuditSink,
{
    async fn chapters(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        page: PageRequest,
    ) -> Result<ChapterPage, DomainError> {
        self.seen(recording_id, user_id).await?;
        let after = page.cursor()?.map(|c: ChapterCursor| (c.at, c.id));
        let limit = i64::from(page.size()) + 1;
        let rows = self.chapters.list(recording_id, after, limit).await?;
        let page = Page::from_overfetch(rows, page.size(), |c| ChapterCursor {
            at: c.t_ms,
            id: c.id,
        })
        .map(chapter);
        Ok(ChapterPage {
            items: page.items,
            next_page_token: page.next_page_token,
        })
    }

    async fn chapter(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        chapter_id: Uuid,
    ) -> Result<Chapter, DomainError> {
        self.seen(recording_id, user_id).await?;
        let found = self.chapters.find(recording_id, chapter_id).await?;
        found.map(chapter).ok_or_else(not_found)
    }

    async fn create_chapter(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        request: CreateChapterReq,
    ) -> Result<Chapter, DomainError> {
        let seen = self.managed(recording_id, user_id).await?;
        let title = limits::validate_chapter_title(&request.title)?;
        let t_ms = limits::validate_t_ms(request.t_ms, seen.duration_ms)?;
        let added = self.chapters.add(recording_id, t_ms, &title, user_id);
        let added = added.await?.ok_or_else(rules::too_many_chapters)?;
        let what = recording_id.to_string();
        record(&self.audit, user_id, "recording.chapter_created", &what).await;
        Ok(chapter(added))
    }

    async fn delete_chapter(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        chapter_id: Uuid,
    ) -> Result<(), DomainError> {
        self.managed(recording_id, user_id).await?;
        if !self.chapters.remove(recording_id, chapter_id).await? {
            return Err(not_found());
        }
        let what = chapter_id.to_string();
        record(&self.audit, user_id, "recording.chapter_deleted", &what).await;
        Ok(())
    }

    async fn comments(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        page: PageRequest,
    ) -> Result<CommentPage, DomainError> {
        self.seen(recording_id, user_id).await?;
        let after = page.cursor()?.map(|c: CommentCursor| (c.k, c.at, c.id));
        let limit = i64::from(page.size()) + 1;
        let rows = self.comments.list(recording_id, after, limit).await?;
        let page = Page::from_overfetch(rows, page.size(), |c| {
            let (k, at, id) = c.position();
            CommentCursor { k, at, id }
        })
        .map(comment);
        Ok(CommentPage {
            items: page.items,
            next_page_token: page.next_page_token,
        })
    }

    async fn comment(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        comment_id: Uuid,
    ) -> Result<Comment, DomainError> {
        self.seen(recording_id, user_id).await?;
        self.find_comment(recording_id, comment_id)
            .await
            .map(comment)
    }

    async fn create_comment(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        request: CreateCommentReq,
    ) -> Result<Comment, DomainError> {
        let seen = self.seen(recording_id, user_id).await?;
        let body = self.clean(&request.body)?;
        let t_ms = request.t_ms;
        let t_ms = t_ms.map(|t| limits::validate_t_ms(t, seen.duration_ms));
        let id = self
            .comments
            .add(recording_id, t_ms.transpose()?, &body, user_id)
            .await?;
        self.find_comment(recording_id, id).await.map(comment)
    }

    async fn update_comment(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        comment_id: Uuid,
        request: UpdateCommentReq,
    ) -> Result<Comment, DomainError> {
        let seen = self.seen(recording_id, user_id).await?;
        let current = self.find_comment(recording_id, comment_id).await?;
        rules::ensure_author(&current, user_id)?;
        let body = request.body.as_deref().map(|b| self.clean(b)).transpose()?;
        let t_ms = request.t_ms;
        let t_ms = t_ms.map(|t| limits::validate_t_ms(t, seen.duration_ms));
        self.comments
            .edit(recording_id, comment_id, body.as_deref(), t_ms.transpose()?)
            .await?;
        self.find_comment(recording_id, comment_id)
            .await
            .map(comment)
    }

    async fn delete_comment(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        comment_id: Uuid,
    ) -> Result<(), DomainError> {
        self.seen(recording_id, user_id).await?;
        let current = self.find_comment(recording_id, comment_id).await?;
        rules::ensure_author(&current, user_id)?;
        let removed = self.comments.remove(recording_id, comment_id).await?;
        removed.then_some(()).ok_or_else(not_found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const OWNER: Uuid = Uuid::from_u128(1);
    const VIEWER: Uuid = Uuid::from_u128(2);
    const STRANGER: Uuid = Uuid::from_u128(3);
    const REC: Uuid = Uuid::from_u128(9);

    struct Gate;

    #[async_trait::async_trait]
    impl RecordingAccess for Gate {
        async fn seen(&self, _: Uuid, who: Uuid) -> Result<Option<rules::Seen>, DomainError> {
            Ok((who != STRANGER).then_some(rules::Seen {
                duration_ms: Some(60_000),
                can_manage: who == OWNER,
            }))
        }
    }

    #[derive(Default)]
    struct Shelf {
        chapters: Mutex<Vec<rules::Chapter>>,
        comments: Mutex<Vec<rules::Comment>>,
        full: bool,
    }

    #[async_trait::async_trait]
    impl ChapterRepository for &Shelf {
        async fn list(
            &self,
            _: Uuid,
            after: Option<(i64, Uuid)>,
            limit: i64,
        ) -> Result<Vec<rules::Chapter>, DomainError> {
            let mut rows = self.chapters.lock().unwrap().clone();
            rows.sort_by_key(|c| (c.t_ms, c.id));
            rows.retain(|c| after.is_none_or(|a| (c.t_ms, c.id) > a));
            rows.truncate(limit as usize);
            Ok(rows)
        }
        async fn find(&self, _: Uuid, id: Uuid) -> Result<Option<rules::Chapter>, DomainError> {
            let rows = self.chapters.lock().unwrap();
            Ok(rows.iter().find(|c| c.id == id).cloned())
        }
        async fn add(
            &self,
            recording_id: Uuid,
            t_ms: i64,
            title: &str,
            author: Uuid,
        ) -> Result<Option<rules::Chapter>, DomainError> {
            let mut rows = self.chapters.lock().unwrap();
            let new = rules::Chapter {
                id: Uuid::from_u128(100 + rows.len() as u128),
                recording_id,
                t_ms,
                title: title.into(),
                source: "manual".into(),
                created_by: Some(author),
                created_at: Utc::now(),
            };
            rows.push(new.clone());
            Ok((!self.full).then_some(new))
        }
        async fn remove(&self, _: Uuid, id: Uuid) -> Result<bool, DomainError> {
            let mut rows = self.chapters.lock().unwrap();
            let before = rows.len();
            rows.retain(|c| c.id != id);
            Ok(rows.len() < before)
        }
    }

    #[async_trait::async_trait]
    impl CommentRepository for &Shelf {
        async fn list(
            &self,
            _: Uuid,
            after: Option<rules::CommentPosition>,
            limit: i64,
        ) -> Result<Vec<rules::Comment>, DomainError> {
            let mut rows = self.comments.lock().unwrap().clone();
            rows.sort_by_key(rules::Comment::position);
            rows.retain(|c| after.is_none_or(|a| c.position() > a));
            rows.truncate(limit as usize);
            Ok(rows)
        }
        async fn find(&self, _: Uuid, id: Uuid) -> Result<Option<rules::Comment>, DomainError> {
            let rows = self.comments.lock().unwrap();
            Ok(rows.iter().find(|c| c.id == id).cloned())
        }
        async fn add(
            &self,
            recording_id: Uuid,
            t_ms: Option<i64>,
            body: &str,
            author: Uuid,
        ) -> Result<Uuid, DomainError> {
            let mut rows = self.comments.lock().unwrap();
            let id = Uuid::from_u128(200 + rows.len() as u128);
            rows.push(rules::Comment {
                id,
                recording_id,
                t_ms,
                body: body.into(),
                user_id: author,
                username: "ana".into(),
                created_at: Utc::now(),
                edited_at: None,
            });
            Ok(id)
        }
        async fn edit(
            &self,
            _: Uuid,
            id: Uuid,
            body: Option<&str>,
            t_ms: Option<i64>,
        ) -> Result<(), DomainError> {
            let mut rows = self.comments.lock().unwrap();
            let row = rows.iter_mut().find(|c| c.id == id).unwrap();
            row.body = body.map_or(row.body.clone(), Into::into);
            row.t_ms = t_ms.or(row.t_ms);
            Ok(())
        }
        async fn remove(&self, _: Uuid, id: Uuid) -> Result<bool, DomainError> {
            let mut rows = self.comments.lock().unwrap();
            let before = rows.len();
            rows.retain(|c| c.id != id);
            Ok(rows.len() < before)
        }
    }

    struct Hide;

    impl Redactor for Hide {
        fn redact(&self, text: &str) -> String {
            text.replace("segredo", "***")
        }
    }

    type Service<'a> = RecordingNotesService<Gate, &'a Shelf, &'a Shelf, Hide, RecordingAuditSink>;

    fn service(shelf: &Shelf) -> Service<'_> {
        RecordingNotesService {
            access: Gate,
            chapters: shelf,
            comments: shelf,
            redactor: Hide,
            audit: RecordingAuditSink::default(),
        }
    }

    fn at(t_ms: i64) -> CreateChapterReq {
        CreateChapterReq {
            t_ms,
            title: "Abertura".into(),
        }
    }

    fn say(body: &str, t_ms: Option<i64>) -> CreateCommentReq {
        CreateCommentReq {
            body: body.into(),
            t_ms,
        }
    }

    #[tokio::test]
    async fn only_the_manager_writes_chapters_and_it_is_audited() {
        let shelf = Shelf::default();
        let s = service(&shelf);
        for (who, code) in [(VIEWER, "recording.not_manager"), (STRANGER, "not_found")] {
            let refused = s.create_chapter(who, REC, at(0)).await;
            assert_eq!(refused.err().unwrap().code, code);
        }
        let beyond = s.create_chapter(OWNER, REC, at(60_001)).await;
        assert_eq!(beyond.err().unwrap().code, "recording.invalid_timestamp");
        assert!(shelf.chapters.lock().unwrap().is_empty());

        let made = s.create_chapter(OWNER, REC, at(0)).await.unwrap();
        assert!(s.chapter(VIEWER, REC, made.id).await.is_ok());
        let refused = s.delete_chapter(VIEWER, REC, made.id).await;
        assert_eq!(refused.unwrap_err().code, "recording.not_manager");
        s.delete_chapter(OWNER, REC, made.id).await.unwrap();
        let again = s.delete_chapter(OWNER, REC, made.id).await;
        assert_eq!(again.unwrap_err().code, "not_found");
        let done: Vec<String> = s.audit.entries().into_iter().map(|e| e.operation).collect();
        assert_eq!(
            done,
            ["recording.chapter_created", "recording.chapter_deleted"]
        );
    }

    #[tokio::test]
    async fn a_full_recording_takes_no_more_chapters() {
        let shelf = Shelf {
            full: true,
            ..Default::default()
        };
        let s = service(&shelf);
        let refused = s.create_chapter(OWNER, REC, at(0)).await;
        assert_eq!(refused.err().unwrap().code, "recording.too_many_chapters");
        assert!(s.audit.entries().is_empty());
    }

    #[tokio::test]
    async fn pages_follow_each_other_and_untimed_comments_come_last() {
        let shelf = Shelf::default();
        let s = service(&shelf);
        for (body, t) in [("geral", None), ("b", Some(2)), ("a", Some(1))] {
            s.create_comment(VIEWER, REC, say(body, t)).await.unwrap();
        }
        let ask = |page_token| PageRequest {
            page_size: Some(2),
            page_token,
        };
        let first = s.comments(OWNER, REC, ask(None)).await.unwrap();
        let next = s.comments(OWNER, REC, ask(first.next_page_token.clone()));
        let next = next.await.unwrap();
        let bodies: Vec<_> = first.items.iter().chain(&next.items).collect();
        let bodies: Vec<_> = bodies.into_iter().map(|c| c.body.as_str()).collect();
        assert_eq!(bodies, ["a", "b", "geral"]);
        assert!(next.next_page_token.is_none());
        let broken = s.chapters(OWNER, REC, ask(Some("%%".into()))).await;
        assert_eq!(broken.err().unwrap().code, "page.invalid_token");
    }

    #[tokio::test]
    async fn a_comment_is_redacted_and_only_its_author_touches_it() {
        let shelf = Shelf::default();
        let s = service(&shelf);
        let made = s.create_comment(VIEWER, REC, say("o segredo", None)).await;
        let made = made.unwrap();
        assert_eq!(made.body, "o ***");
        let change = || UpdateCommentReq {
            body: Some("outro segredo".into()),
            t_ms: Some(5),
        };
        // Nem quem gere a gravação altera as palavras de outra pessoa.
        let refused = s.update_comment(OWNER, REC, made.id, change()).await;
        assert_eq!(refused.err().unwrap().code, "recording.not_comment_author");
        let refused = s.delete_comment(OWNER, REC, made.id).await;
        assert_eq!(refused.unwrap_err().code, "recording.not_comment_author");
        let hidden = s.comment(STRANGER, REC, made.id).await;
        assert_eq!(hidden.err().unwrap().code, "not_found");

        let edited = s.update_comment(VIEWER, REC, made.id, change()).await;
        let edited = edited.unwrap();
        assert_eq!((edited.body.as_str(), edited.t_ms), ("outro ***", Some(5)));
        s.delete_comment(VIEWER, REC, made.id).await.unwrap();
        let gone = s.comment(VIEWER, REC, made.id).await;
        assert_eq!(gone.err().unwrap().code, "not_found");
    }
}
