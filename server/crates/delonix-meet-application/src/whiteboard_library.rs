//! Casos de uso da biblioteca de quadros brancos.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    content::{
        whiteboard as links,
        whiteboard_library::{NewWhiteboard, Standing, Whiteboard, Whiteboards as Boards},
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::whiteboard_library::{
    SaveReq, ShareReq, SignedUrl, WhiteboardMeta, Whiteboards,
};
use uuid::Uuid;

pub struct WhiteboardService<B, M> {
    pub boards: B,
    pub standing: M,
    /// A subchave dos URLs assinados.
    pub signing_key: [u8; 32],
}

/// Não expõe o token de partilha enquanto o quadro não for público.
fn meta(board: Whiteboard) -> WhiteboardMeta {
    WhiteboardMeta {
        id: board.id,
        title: board.title,
        room_code: board.room_code,
        share_token: if board.is_public {
            board.share_token
        } else {
            String::new()
        },
        is_public: board.is_public,
        created_at: board.created_at,
    }
}

impl<B: Boards, M: Standing> WhiteboardService<B, M> {
    /// Um quadro de outra organização e um que não existe respondem o mesmo.
    async fn seen(&self, user_id: Uuid, id: Uuid) -> Result<Whiteboard, DomainError> {
        let orgs = self.standing.orgs_of(user_id).await?;
        let found = self.boards.find(id).await?;
        found
            .filter(|b| orgs.contains(&b.org_id))
            .ok_or_else(not_found)
    }

    /// A imagem, para um membro activo da organização dona.
    pub async fn image(&self, user_id: Uuid, id: Uuid) -> Result<Vec<u8>, DomainError> {
        self.seen(user_id, id).await?;
        self.boards.png(id).await?.ok_or_else(not_found)
    }

    /// A imagem por um URL assinado, sem sessão. Assinatura errada, prazo
    /// passado e quadro inexistente respondem o mesmo.
    pub async fn signed_image(
        &self,
        id: &str,
        exp: Option<&str>,
        sig: Option<&str>,
    ) -> Result<Vec<u8>, DomainError> {
        let id = Uuid::parse_str(id).map_err(|_| not_found())?;
        let (Some(exp), Some(sig)) = (exp, sig) else {
            return Err(not_found());
        };
        if !links::verify(&self.signing_key, id, exp, sig, Utc::now().timestamp()) {
            return Err(not_found());
        }
        self.boards.png(id).await?.ok_or_else(not_found)
    }

    /// A imagem pelo link público, sem sessão.
    pub async fn public_image(&self, share_token: &str) -> Result<Vec<u8>, DomainError> {
        let png = self.boards.public_png(share_token).await?;
        png.ok_or_else(not_found)
    }

    /// Os de `ids` das organizações de `user_id`, na mesma ordem.
    pub async fn pick(
        &self,
        user_id: Uuid,
        ids: &[Uuid],
    ) -> Result<Vec<WhiteboardMeta>, DomainError> {
        let orgs = self.standing.orgs_of(user_id).await?;
        let found = self.boards.by_ids(&orgs, ids).await?;
        let mut by_id: HashMap<Uuid, Whiteboard> = found.into_iter().map(|b| (b.id, b)).collect();
        let ordered = ids.iter().filter_map(|id| by_id.remove(id));
        Ok(ordered.map(meta).collect())
    }
}

impl<B: Boards, M: Standing> Whiteboards for WhiteboardService<B, M> {
    async fn save(&self, user_id: Uuid, board: SaveReq) -> Result<WhiteboardMeta, DomainError> {
        let orgs = self.standing.orgs_of(user_id).await?;
        let org_id = *orgs.first().ok_or_else(|| {
            DomainError::invalid("invalid_argument", "utilizador sem organização")
        })?;
        let (title, room, png) = (&board.title, &board.room_code, &board.png_base64);
        let new = NewWhiteboard::new(org_id, user_id, title, room, png)?;
        Ok(meta(self.boards.save(new).await?))
    }

    async fn all(&self, user_id: Uuid) -> Result<Vec<WhiteboardMeta>, DomainError> {
        let orgs = self.standing.orgs_of(user_id).await?;
        if orgs.is_empty() {
            return Ok(Vec::new());
        }
        let found = self.boards.of_orgs(&orgs).await?;
        Ok(found.into_iter().map(meta).collect())
    }

    async fn one(&self, user_id: Uuid, id: Uuid) -> Result<WhiteboardMeta, DomainError> {
        Ok(meta(self.seen(user_id, id).await?))
    }

    async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<(), DomainError> {
        let board = self.boards.find(id).await?.ok_or_else(not_found)?;
        // Fora da organização do quadro (ou arquivado nela) não existe.
        let role = self.standing.role_in(board.org_id, user_id).await?;
        let role = role.ok_or_else(not_found)?;
        if board.owner_id != user_id && role != "admin" {
            return Err(DomainError::forbidden("whiteboard.not_manager")
                .with_message("só o dono do quadro ou um administrador da organização o apaga"));
        }
        self.boards.delete(id).await
    }

    async fn set_public(
        &self,
        user_id: Uuid,
        id: Uuid,
        change: ShareReq,
    ) -> Result<WhiteboardMeta, DomainError> {
        let board = self.boards.find(id).await?.ok_or_else(not_found)?;
        if board.owner_id != user_id && !self.standing.administers(board.org_id, user_id).await? {
            return Err(DomainError::forbidden("permission_denied").with_message("forbidden"));
        }
        let changed = self.boards.set_public(id, change.public).await?;
        Ok(meta(changed.ok_or_else(not_found)?))
    }

    async fn signed_url(&self, user_id: Uuid, id: Uuid) -> Result<SignedUrl, DomainError> {
        self.seen(user_id, id).await?;
        let exp = links::expiry_from(Utc::now().timestamp());
        let expires_at = DateTime::from_timestamp(exp, 0);
        Ok(SignedUrl {
            url: links::signed_path(&self.signing_key, id, exp),
            expires_at: expires_at.ok_or_else(|| DomainError::internal("prazo"))?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const OWNER: Uuid = Uuid::from_u128(1);
    const COLLEAGUE: Uuid = Uuid::from_u128(2);
    const ADMIN: Uuid = Uuid::from_u128(3);
    const STRANGER: Uuid = Uuid::from_u128(4);
    const ORG: Uuid = Uuid::from_u128(8);
    const BOARD: Uuid = Uuid::from_u128(9);

    /// Um quadro, de `OWNER`, em `ORG`: `(público, apagado)`.
    #[derive(Default)]
    struct OneBoard(Mutex<(bool, bool)>);

    impl OneBoard {
        fn board(&self) -> Whiteboard {
            Whiteboard {
                id: BOARD,
                org_id: ORG,
                owner_id: OWNER,
                title: "t".into(),
                room_code: String::new(),
                is_public: self.0.lock().unwrap().0,
                share_token: "segredo".into(),
                created_at: Utc::now(),
            }
        }
    }

    #[async_trait::async_trait]
    impl Boards for OneBoard {
        async fn find(&self, id: Uuid) -> Result<Option<Whiteboard>, DomainError> {
            Ok((id == BOARD).then(|| self.board()))
        }
        async fn of_orgs(&self, orgs: &[Uuid]) -> Result<Vec<Whiteboard>, DomainError> {
            Ok(orgs.iter().map(|_| self.board()).collect())
        }
        async fn by_ids(&self, orgs: &[Uuid], _: &[Uuid]) -> Result<Vec<Whiteboard>, DomainError> {
            self.of_orgs(orgs).await
        }
        async fn png(&self, _: Uuid) -> Result<Option<Vec<u8>>, DomainError> {
            Ok(Some(vec![1]))
        }
        async fn public_png(&self, token: &str) -> Result<Option<Vec<u8>>, DomainError> {
            let public = self.0.lock().unwrap().0 && token == "segredo";
            Ok(public.then(|| vec![1]))
        }
        async fn save(&self, _: NewWhiteboard) -> Result<Whiteboard, DomainError> {
            Ok(self.board())
        }
        async fn set_public(&self, _: Uuid, on: bool) -> Result<Option<Whiteboard>, DomainError> {
            self.0.lock().unwrap().0 = on;
            Ok(Some(self.board()))
        }
        async fn delete(&self, _: Uuid) -> Result<(), DomainError> {
            self.0.lock().unwrap().1 = true;
            Ok(())
        }
    }

    struct OneOrg;

    #[async_trait::async_trait]
    impl Standing for OneOrg {
        async fn orgs_of(&self, user: Uuid) -> Result<Vec<Uuid>, DomainError> {
            Ok((user != STRANGER).then_some(ORG).into_iter().collect())
        }
        async fn role_in(&self, _: Uuid, user: Uuid) -> Result<Option<String>, DomainError> {
            let role = if user == ADMIN { "admin" } else { "member" };
            Ok((user != STRANGER).then(|| role.into()))
        }
        async fn administers(&self, _: Uuid, user: Uuid) -> Result<bool, DomainError> {
            Ok(user == ADMIN)
        }
    }

    fn service() -> WhiteboardService<OneBoard, OneOrg> {
        WhiteboardService {
            boards: OneBoard::default(),
            standing: OneOrg,
            signing_key: [7; 32],
        }
    }

    fn code<T>(r: Result<T, DomainError>) -> String {
        r.err().unwrap().code.to_string()
    }

    #[tokio::test]
    async fn outside_the_organisation_the_board_does_not_exist() {
        let s = service();
        assert_eq!(s.one(COLLEAGUE, BOARD).await.unwrap().share_token, "");
        assert!(s.image(COLLEAGUE, BOARD).await.is_ok());
        assert_eq!(s.pick(COLLEAGUE, &[BOARD]).await.unwrap().len(), 1);
        assert_eq!(code(s.one(STRANGER, BOARD).await), "not_found");
        assert_eq!(code(s.image(STRANGER, BOARD).await), "not_found");
        assert_eq!(code(s.signed_url(STRANGER, BOARD).await), "not_found");
        assert_eq!(code(s.delete(STRANGER, BOARD).await), "not_found");
        assert!(s.all(STRANGER).await.unwrap().is_empty());
        assert!(s.pick(STRANGER, &[BOARD]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn only_the_owner_or_an_administrator_publishes_and_deletes() {
        let s = service();
        let on = || ShareReq { public: true };
        assert_eq!(code(s.public_image("segredo").await), "not_found");
        for refused in [COLLEAGUE, STRANGER] {
            assert_eq!(
                code(s.set_public(refused, BOARD, on()).await),
                "permission_denied"
            );
        }
        assert_eq!(
            code(s.delete(COLLEAGUE, BOARD).await),
            "whiteboard.not_manager"
        );
        assert_eq!(*s.boards.0.lock().unwrap(), (false, false));
        let public = s.set_public(ADMIN, BOARD, on()).await.unwrap();
        assert_eq!(public.share_token, "segredo");
        assert!(s.public_image("segredo").await.is_ok());
        s.delete(OWNER, BOARD).await.unwrap();
        assert!(s.boards.0.lock().unwrap().1);
    }

    #[tokio::test]
    async fn a_signed_address_opens_only_what_it_signs() {
        let s = service();
        let url = s.signed_url(COLLEAGUE, BOARD).await.unwrap().url;
        let query = url.split_once("?exp=").unwrap().1;
        let (exp, sig) = query.split_once("&sig=").unwrap();
        let (id, other) = (BOARD.to_string(), ORG.to_string());
        assert!(s.signed_image(&id, Some(exp), Some(sig)).await.is_ok());
        for (id, exp, sig) in [
            (id.as_str(), Some(exp), None),
            (id.as_str(), None, Some(sig)),
            (id.as_str(), Some("1"), Some(sig)),
            (other.as_str(), Some(exp), Some(sig)),
            ("nao-e-uuid", Some(exp), Some(sig)),
        ] {
            assert_eq!(code(s.signed_image(id, exp, sig).await), "not_found");
        }
    }
}
