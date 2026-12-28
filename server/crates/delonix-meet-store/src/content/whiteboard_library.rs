//! Adaptador Postgres da biblioteca de quadros brancos.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use delonix_meet_domain::content::whiteboard_library::{NewWhiteboard, Whiteboard, Whiteboards};
use sqlx::{postgres::PgRow, FromRow, PgPool, Row};
use uuid::Uuid;

pub struct PgWhiteboards(pub PgPool);

const COLUMNS: &str = "id, org_id, owner_id, title, room_code, is_public, share_token, created_at";

struct BoardRow(Whiteboard);

impl FromRow<'_, PgRow> for BoardRow {
    fn from_row(r: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self(Whiteboard {
            id: r.try_get("id")?,
            org_id: r.try_get("org_id")?,
            owner_id: r.try_get("owner_id")?,
            title: r.try_get("title")?,
            room_code: r.try_get("room_code")?,
            is_public: r.try_get("is_public")?,
            share_token: r.try_get("share_token")?,
            created_at: r.try_get("created_at")?,
        }))
    }
}

fn boards(rows: Vec<BoardRow>) -> Vec<Whiteboard> {
    rows.into_iter().map(|r| r.0).collect()
}

#[async_trait]
impl Whiteboards for PgWhiteboards {
    async fn find(&self, id: Uuid) -> Result<Option<Whiteboard>, DomainError> {
        let row: Option<BoardRow> =
            sqlx::query_as(&format!("SELECT {COLUMNS} FROM whiteboards WHERE id = $1"))
                .bind(id)
                .fetch_optional(&self.0)
                .await
                .map_err(DomainError::internal)?;
        Ok(row.map(|r| r.0))
    }

    async fn of_orgs(&self, orgs: &[Uuid]) -> Result<Vec<Whiteboard>, DomainError> {
        let rows = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM whiteboards
              WHERE org_id = ANY($1) ORDER BY created_at DESC LIMIT 200"
        ))
        .bind(orgs)
        .fetch_all(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(boards(rows))
    }

    async fn by_ids(&self, orgs: &[Uuid], ids: &[Uuid]) -> Result<Vec<Whiteboard>, DomainError> {
        let rows = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM whiteboards WHERE org_id = ANY($1) AND id = ANY($2)"
        ))
        .bind(orgs)
        .bind(ids)
        .fetch_all(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(boards(rows))
    }

    async fn png(&self, id: Uuid) -> Result<Option<Vec<u8>>, DomainError> {
        sqlx::query_scalar("SELECT png FROM whiteboards WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.0)
            .await
            .map_err(DomainError::internal)
    }

    async fn public_png(&self, share_token: &str) -> Result<Option<Vec<u8>>, DomainError> {
        sqlx::query_scalar("SELECT png FROM whiteboards WHERE share_token = $1 AND is_public")
            .bind(share_token)
            .fetch_optional(&self.0)
            .await
            .map_err(DomainError::internal)
    }

    async fn save(&self, new: NewWhiteboard) -> Result<Whiteboard, DomainError> {
        let row: BoardRow = sqlx::query_as(&format!(
            "INSERT INTO whiteboards (org_id, owner_id, title, room_code, png)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING {COLUMNS}"
        ))
        .bind(new.org_id)
        .bind(new.owner_id)
        .bind(new.title)
        .bind(new.room_code)
        .bind(new.png)
        .fetch_one(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.0)
    }

    async fn set_public(&self, id: Uuid, public: bool) -> Result<Option<Whiteboard>, DomainError> {
        let row: Option<BoardRow> = sqlx::query_as(&format!(
            "UPDATE whiteboards SET is_public = $1,
                 share_token = CASE WHEN $1 THEN share_token
                                    ELSE encode(gen_random_bytes(12), 'hex') END
             WHERE id = $2
             RETURNING {COLUMNS}"
        ))
        .bind(public)
        .bind(id)
        .fetch_optional(&self.0)
        .await
        .map_err(DomainError::internal)?;
        Ok(row.map(|r| r.0))
    }

    async fn delete(&self, id: Uuid) -> Result<(), DomainError> {
        sqlx::query("DELETE FROM whiteboards WHERE id = $1")
            .bind(id)
            .execute(&self.0)
            .await
            .map_err(DomainError::internal)?;
        Ok(())
    }
}
