//! A biblioteca de quadros brancos de uma organização.

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// PNG máximo aceite (evita abusos): 8 MB.
const MAX_PNG_BYTES: usize = 8 * 1024 * 1024;
const MAX_TITLE_CHARS: usize = 120;
const MAX_ROOM_CODE_CHARS: usize = 64;

fn bad(message: &str) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

const PNG_MAGIC: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

pub fn decode_png(s: &str) -> Result<Vec<u8>, DomainError> {
    let raw = s.split(',').next_back().unwrap_or(s).trim();
    // Rejeita ANTES de descodificar (evita alocar ~500MB só para rejeitar).
    if raw.len() > MAX_PNG_BYTES * 4 / 3 + 4 {
        return Err(bad("tamanho do quadro fora do limite"));
    }
    let bytes = STANDARD.decode(raw).map_err(|_| bad("PNG inválido"))?;
    if bytes.len() > MAX_PNG_BYTES {
        return Err(bad("tamanho do quadro fora do limite"));
    }
    // Valida a assinatura PNG (impede guardar bytes arbitrários servidos como image/png).
    if !bytes.starts_with(PNG_MAGIC) {
        return Err(bad("o conteúdo não é um PNG válido"));
    }
    Ok(bytes)
}

#[derive(Debug, Clone)]
pub struct Whiteboard {
    pub id: Uuid,
    pub org_id: Uuid,
    pub owner_id: Uuid,
    pub title: String,
    pub room_code: String,
    pub is_public: bool,
    pub share_token: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewWhiteboard {
    pub org_id: Uuid,
    pub owner_id: Uuid,
    pub title: String,
    pub room_code: String,
    pub png: Vec<u8>,
}

impl NewWhiteboard {
    /// `png` vem em base64, com ou sem prefixo `data:`.
    pub fn new(
        org_id: Uuid,
        owner_id: Uuid,
        title: &str,
        room_code: &str,
        png: &str,
    ) -> Result<Self, DomainError> {
        let title = match title.trim() {
            "" => "Quadro sem título".to_string(),
            text => text.chars().take(MAX_TITLE_CHARS).collect(),
        };
        Ok(Self {
            org_id,
            owner_id,
            title,
            room_code: room_code.chars().take(MAX_ROOM_CODE_CHARS).collect(),
            png: decode_png(png)?,
        })
    }
}

/// Nada aqui filtra por acesso, salvo o que recebe as organizações.
#[async_trait]
pub trait Whiteboards: Send + Sync {
    async fn find(&self, id: Uuid) -> Result<Option<Whiteboard>, DomainError>;
    /// Mais recentes primeiro, até 200.
    async fn of_orgs(&self, orgs: &[Uuid]) -> Result<Vec<Whiteboard>, DomainError>;
    async fn by_ids(&self, orgs: &[Uuid], ids: &[Uuid]) -> Result<Vec<Whiteboard>, DomainError>;
    async fn png(&self, id: Uuid) -> Result<Option<Vec<u8>>, DomainError>;
    /// A imagem do quadro com este token, se for público.
    async fn public_png(&self, share_token: &str) -> Result<Option<Vec<u8>>, DomainError>;
    async fn save(&self, new: NewWhiteboard) -> Result<Whiteboard, DomainError>;
    /// Desactivar roda o token: o link antigo deixa de funcionar.
    async fn set_public(&self, id: Uuid, public: bool) -> Result<Option<Whiteboard>, DomainError>;
    async fn delete(&self, id: Uuid) -> Result<(), DomainError>;
}

/// O lugar de uma pessoa nas organizações. Só contam pertenças activas.
#[async_trait]
pub trait Standing: Send + Sync {
    async fn orgs_of(&self, user_id: Uuid) -> Result<Vec<Uuid>, DomainError>;
    async fn role_in(&self, org_id: Uuid, user_id: Uuid) -> Result<Option<String>, DomainError>;
    /// Tem a capacidade de administrar a organização.
    async fn administers(&self, org_id: Uuid, user_id: Uuid) -> Result<bool, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_png_within_the_limit_is_accepted() {
        let png = STANDARD.encode([PNG_MAGIC, b"resto"].concat());
        assert!(decode_png(&png).is_ok());
        assert!(decode_png(&format!("data:image/png;base64,{png}")).is_ok());
        let huge = "A".repeat(MAX_PNG_BYTES * 4 / 3 + 5);
        for refused in ["", "%%%", STANDARD.encode("GIF89a").as_str(), huge.as_str()] {
            assert_eq!(decode_png(refused).unwrap_err().code, "invalid_argument");
        }
    }

    #[test]
    fn the_title_has_a_default_and_a_limit() {
        let png = STANDARD.encode(PNG_MAGIC);
        let titled = |t: &str| {
            let new = NewWhiteboard::new(Uuid::nil(), Uuid::nil(), t, &"r".repeat(99), &png);
            new.unwrap()
        };
        assert_eq!(titled("  ").title, "Quadro sem título");
        assert_eq!(titled(&"é".repeat(300)).title.chars().count(), 120);
        assert_eq!(titled("x").room_code.len(), 64);
    }
}
