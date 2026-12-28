//! Adaptador Postgres da biblioteca de gravações.

use std::sync::LazyLock;

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::{
    recording::LibraryScope,
    recording_library::{Change, Entry, RoomVisit, Shelf},
};
use sqlx::{postgres::PgRow, FromRow, PgPool, Row};
use uuid::Uuid;

/// Os predicados de pertença, que vivem em `org.rs`: `(dono, quem pede)`.
#[derive(Clone, Copy)]
pub struct Membership {
    /// Uma linha: `org_admin`, `active_member`, `archived_member`.
    pub standing: fn(&str, &str) -> String,
    /// Uma linha, ou nenhuma: `id`, `name`.
    pub uploader_org: fn(&str, &str) -> String,
}

struct EntryRow(Entry);

impl FromRow<'_, PgRow> for EntryRow {
    fn from_row(r: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self(Entry {
            id: r.try_get("id")?,
            room_id: r.try_get("room_id")?,
            room_code: r.try_get("room_code")?,
            uploader_id: r.try_get("uploader_id")?,
            uploader_name: r.try_get("uploader_name")?,
            filename: r.try_get("filename")?,
            size_bytes: r.try_get("size_bytes")?,
            created_at: r.try_get("created_at")?,
            status: r.try_get("status")?,
            failure_reason: r.try_get("failure_reason")?,
            transcribed: r.try_get("transcribed")?,
            transcription_failed: r.try_get("transcription_failed")?,
            lease_active: r.try_get("lease_active")?,
            kind: r.try_get("kind")?,
            duration_ms: r.try_get("duration_ms")?,
            width: r.try_get("width")?,
            height: r.try_get("height")?,
            fps: r.try_get("fps")?,
            video_codec: r.try_get("video_codec")?,
            audio_codec: r.try_get("audio_codec")?,
            has_thumbnail: r.try_get("has_thumbnail")?,
            progress_pct: r.try_get("progress_pct")?,
            transcript_language: r.try_get("transcript_language")?,
            transcribed_at: r.try_get("transcribed_at")?,
            description: r.try_get("description")?,
            tags: r.try_get("tags")?,
            visibility: r.try_get("visibility")?,
            published_at: r.try_get("published_at")?,
            published: r.try_get("published")?,
            is_uploader: r.try_get("is_uploader")?,
            participant: r.try_get("participant")?,
            shared: r.try_get("shared")?,
            org_admin: r.try_get("org_admin")?,
            active_member: r.try_get("active_member")?,
            archived_member: r.try_get("archived_member")?,
            published_to_my_org: r.try_get("published_to_my_org")?,
            share_count: r.try_get("share_count")?,
            chapter_count: r.try_get("chapter_count")?,
            comment_count: r.try_get("comment_count")?,
            view_count: r.try_get("view_count")?,
            participant_count: r.try_get("participant_count")?,
            caption_languages: r.try_get("caption_languages")?,
            uploader_org_id: r.try_get("uploader_org_id")?,
            uploader_org_name: r.try_get("uploader_org_name")?,
        }))
    }
}

/// Uma linha por gravação, com os factos de acesso de `$1` (quem pede).
///
/// A pertença lê-se UMA vez, numa só junção: admin activo, membro activo e
/// membro arquivado de uma organização do dono. O dono (`o`) não se filtra por
/// `archived_at` — a gravação de quem saiu continua da empresa (S3); quem pede
/// (`me`) sim, pela regra do domínio. O `published_to_my_org` reusa o
/// `active_member` DESSA junção: publicar não abre uma segunda leitura de
/// pertença que pudesse divergir da primeira.
fn item_select(m: &Membership) -> String {
    format!(
        r#"
SELECT r.id, r.room_id, rm.code AS room_code, r.uploader_id, u.username AS uploader_name,
       r.filename, r.size_bytes, r.created_at, r.status, r.failure_reason,
       (r.transcribed_at IS NOT NULL) AS transcribed,
       (r.transcription_failed_at IS NOT NULL) AS transcription_failed,
       (r.transcription_lease_token IS NOT NULL
        AND r.transcription_lease_expires_at >= now()) AS lease_active,
       r.kind, r.duration_ms, r.width, r.height, r.fps, r.video_codec, r.audio_codec,
       r.has_thumbnail, r.progress_pct, r.transcript_language, r.transcribed_at,
       r.description, r.tags, r.visibility, r.published_at,
       (r.published_at IS NOT NULL) AS published,
       (r.uploader_id = $1) AS is_uploader,
       EXISTS(SELECT 1 FROM room_participants p
               WHERE p.room_id = r.room_id AND p.user_id = $1) AS participant,
       EXISTS(SELECT 1 FROM recording_shares s
               WHERE s.recording_id = r.id AND s.user_id = $1) AS shared,
       m.org_admin, m.active_member, m.archived_member,
       (r.visibility = 'org' AND r.published_at IS NOT NULL AND m.active_member)
           AS published_to_my_org,
       (SELECT COUNT(*) FROM recording_shares sc WHERE sc.recording_id = r.id) AS share_count,
       (SELECT COUNT(*) FROM recording_chapters ch WHERE ch.recording_id = r.id) AS chapter_count,
       (SELECT COUNT(*) FROM recording_comments cm
         WHERE cm.recording_id = r.id AND cm.deleted_at IS NULL) AS comment_count,
       (SELECT COUNT(*) FROM recording_views v WHERE v.recording_id = r.id) AS view_count,
       (SELECT COUNT(*) FROM room_participants pp WHERE pp.room_id = r.room_id)
           AS participant_count,
       COALESCE((SELECT array_agg(cap.lang ORDER BY cap.lang) FROM recording_captions cap
                  WHERE cap.recording_id = r.id AND cap.status = 'published'),
                '{{}}'::text[]) AS caption_languages,
       uo.id AS uploader_org_id, uo.name AS uploader_org_name
  FROM recordings r
  JOIN rooms rm ON rm.id = r.room_id
  JOIN users u ON u.id = r.uploader_id
  CROSS JOIN LATERAL (
{standing}
  ) m
  LEFT JOIN LATERAL ({uploader_org}) uo ON true
"#,
        standing = (m.standing)("r.uploader_id", "$1"),
        uploader_org = (m.uploader_org)("r.uploader_id", "$1"),
    )
}

/// «Saiu da organização» (S3) sobre as colunas de [`item_select`] (alias `i`).
const NOT_DEPARTED: &str = "NOT (i.archived_member AND NOT i.active_member)";

/// A biblioteca `mine` em SQL: `AccessFacts::listed_in(Mine, _)`. Publicar não
/// enche a biblioteca pessoal dos colegas, por isso este predicado NÃO olha
/// para `published_to_my_org`.
static LIBRARY_VISIBLE_MINE: LazyLock<String> =
    LazyLock::new(|| format!("(i.is_uploader OR i.participant OR i.shared) AND {NOT_DEPARTED}"));

/// A biblioteca `published` em SQL: `AccessFacts::listed_in(Published, published)`.
///
/// Escreve-se em SQL porque filtra ANTES de paginar; o teste
/// `library_scopes_agree_with_access_facts` prova que os dois concordam com o
/// domínio linha a linha.
static LIBRARY_VISIBLE_PUBLISHED: LazyLock<String> = LazyLock::new(|| {
    format!(
        "i.published AND (i.is_uploader OR i.participant OR i.shared OR i.published_to_my_org) \
         AND {NOT_DEPARTED}"
    )
});

pub struct PgShelf {
    db: PgPool,
    select: String,
}

impl PgShelf {
    #[must_use]
    pub fn new(db: PgPool, membership: Membership) -> Self {
        Self {
            db,
            select: item_select(&membership),
        }
    }
}

fn entries(rows: Vec<EntryRow>) -> Vec<Entry> {
    rows.into_iter().map(|r| r.0).collect()
}

#[async_trait]
impl Shelf for PgShelf {
    async fn find(&self, id: Uuid, viewer: Uuid) -> Result<Option<Entry>, DomainError> {
        let row: Option<EntryRow> = sqlx::query_as(&format!("{} WHERE r.id = $2", self.select))
            .bind(viewer)
            .bind(id)
            .fetch_optional(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(row.map(|r| r.0))
    }

    async fn by_ids(&self, ids: &[Uuid], viewer: Uuid) -> Result<Vec<Entry>, DomainError> {
        let rows = sqlx::query_as(&format!("{} WHERE r.id = ANY($2)", self.select))
            .bind(viewer)
            .bind(ids)
            .fetch_all(&self.db)
            .await
            .map_err(DomainError::internal)?;
        Ok(entries(rows))
    }

    async fn room(&self, code: &str, viewer: Uuid) -> Result<Option<RoomVisit>, DomainError> {
        let row: Option<(Uuid, bool)> = sqlx::query_as(
            "SELECT r.id, EXISTS(SELECT 1 FROM room_participants p
                                  WHERE p.room_id = r.id AND p.user_id = $2)
               FROM rooms r WHERE r.code = $1",
        )
        .bind(code.to_lowercase())
        .bind(viewer)
        .fetch_optional(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|(room_id, was_there)| RoomVisit { room_id, was_there }))
    }

    async fn in_room(&self, room_id: Uuid, viewer: Uuid) -> Result<Vec<Entry>, DomainError> {
        let rows = sqlx::query_as(&format!(
            "{} WHERE r.room_id = $2 ORDER BY r.created_at DESC, r.id DESC",
            self.select
        ))
        .bind(viewer)
        .bind(room_id)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(entries(rows))
    }

    async fn library(
        &self,
        viewer: Uuid,
        scope: LibraryScope,
        search: Option<&str>,
    ) -> Result<Vec<Entry>, DomainError> {
        let visible: &str = match scope {
            LibraryScope::Mine => &LIBRARY_VISIBLE_MINE,
            LibraryScope::Published => &LIBRARY_VISIBLE_PUBLISHED,
        };
        // Duas instruções distintas em vez de `$2 IS NULL OR …`: um plano
        // genérico com o OR deixava de usar o índice GIN.
        let matching = match search {
            Some(_) => "r.search_vector @@ to_tsquery('dlx_search', $2)",
            None => "$2::text IS NULL",
        };
        let rows = sqlx::query_as(&format!(
            "SELECT * FROM ({} WHERE {matching}) i
              WHERE {visible}
              ORDER BY i.created_at DESC, i.id DESC",
            self.select,
        ))
        .bind(viewer)
        .bind(search)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(entries(rows))
    }

    /// Só para as linhas devolvidas: o `ts_headline` relê o texto inteiro.
    async fn snippets(
        &self,
        ids: &[Uuid],
        search: &str,
    ) -> Result<Vec<(Uuid, String)>, DomainError> {
        sqlx::query_as(
            r#"SELECT r.id, ts_headline('dlx_search',
                        CASE WHEN to_tsvector('dlx_search', r.transcript) @@ q.q
                             THEN r.transcript
                             ELSE coalesce(r.title, '') || ' ' || r.filename END,
                        q.q,
                        'MaxFragments=1, MaxWords=18, MinWords=6, StartSel="«", StopSel="»"')
                 FROM recordings r, to_tsquery('dlx_search', $2) AS q(q)
                WHERE r.id = ANY($1)"#,
        )
        .bind(ids)
        .bind(search)
        .fetch_all(&self.db)
        .await
        .map_err(DomainError::internal)
    }

    async fn update(&self, id: Uuid, change: &Change) -> Result<(), DomainError> {
        sqlx::query(
            "UPDATE recordings
                SET filename = COALESCE($2, filename),
                    description = COALESCE($3, description),
                    tags = COALESCE($4, tags),
                    kind = COALESCE($5, kind)
              WHERE id = $1",
        )
        .bind(id)
        .bind(&change.filename)
        .bind(&change.description)
        .bind(&change.tags)
        .bind(change.kind.map(|k| k.as_str()))
        .execute(&self.db)
        .await
        .map_err(DomainError::internal)?;
        Ok(())
    }
}
