//! Uma gravação que chega do browser, e o aviso de que uma gravação ficou pronta.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use crate::integration::webhooks::Event;

pub const MAX_BYTES: usize = 512 * 1024 * 1024;

/// Tipos de sessão de uma gravação (coluna `recordings.kind`, migração 0053).
const KINDS: [&str; 4] = ["meeting", "training", "broadcast", "hybrid"];

/// Formato da sala → tipo de sessão da gravação. `normal` é uma reunião.
#[must_use]
pub fn kind_from_room_format(format: &str) -> &'static str {
    let known = KINDS.into_iter().find(|kind| *kind == format);
    known.unwrap_or("meeting")
}

/// O tipo declarado por quem carrega; sem ele, herda o da sala.
pub fn kind_of(declared: Option<&str>, room_format: &str) -> Result<&'static str, DomainError> {
    let Some(declared) = declared.filter(|k| !k.is_empty()) else {
        return Ok(kind_from_room_format(room_format));
    };
    let known = KINDS.into_iter().find(|kind| *kind == declared);
    known.ok_or_else(|| {
        DomainError::invalid(
            "invalid_argument",
            "kind must be meeting, training, broadcast or hybrid",
        )
    })
}

pub fn ensure_size(bytes: usize) -> Result<(), DomainError> {
    match bytes {
        0 => Err(DomainError::invalid("invalid_argument", "empty recording")),
        n if n > MAX_BYTES => Err(DomainError::invalid(
            "invalid_argument",
            "recording too large",
        )),
        _ => Ok(()),
    }
}

/// O nome pedido, ou um com a sala e a hora.
#[must_use]
pub fn display_name(wanted: Option<String>, room_code: &str, now: DateTime<Utc>) -> String {
    let wanted = wanted.filter(|n| !n.trim().is_empty());
    wanted.unwrap_or_else(|| format!("{room_code}-{}.webm", now.format("%Y%m%d-%H%M%S")))
}

/// O que se mediu no ficheiro. Tudo a `None` = não se conseguiu medir.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct MediaInfo {
    pub duration_ms: Option<i64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub fps: Option<f32>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewRecording {
    pub id: Uuid,
    pub room_id: Uuid,
    pub uploader_id: Uuid,
    pub filename: String,
    pub size_bytes: i64,
    pub kind: &'static str,
}

/// Uma gravação que ficou pronta, para o `recording.ready`.
pub struct Ready<'a> {
    pub id: Uuid,
    pub filename: &'a str,
    pub size_bytes: i64,
    pub room_code: &'a str,
    pub kind: &'a str,
    pub media: &'a MediaInfo,
    /// `server` (gravador do servidor) | `upload`.
    pub source: &'static str,
}

impl Ready<'_> {
    #[must_use]
    pub fn event(&self) -> Event {
        let mb = self.size_bytes / (1024 * 1024);
        Event {
            name: "recording.ready",
            title: "Delonix Meet".into(),
            text: format!("Nova gravação disponível: «{}» ({mb} MB)", self.filename),
            payload: serde_json::json!({
                "recording_id": self.id,
                "filename": self.filename,
                "size_bytes": self.size_bytes,
                "room_code": self.room_code,
                "kind": self.kind,
                "source": self.source,
                "duration_ms": self.media.duration_ms,
                "width": self.media.width,
                "height": self.media.height,
                "fps": self.media.fps,
                "video_codec": self.media.video_codec,
                "audio_codec": self.media.audio_codec,
            }),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Room {
    pub id: Uuid,
    pub code: String,
    pub format: String,
}

#[async_trait]
pub trait UploadRooms: Send + Sync {
    async fn by_code(&self, code: &str) -> Result<Option<Room>, DomainError>;
    async fn took_part(&self, room_id: Uuid, user_id: Uuid) -> Result<bool, DomainError>;
}

#[async_trait]
pub trait UploadDesk: Send + Sync {
    /// Cabe na quota de todas as organizações de quem carrega (G3)?
    async fn ensure_quota(&self, uploader: Uuid, bytes: i64) -> Result<(), DomainError>;
    /// A gravação e o registo dos ficheiros que vai ter, numa só transacção e
    /// ANTES de haver ficheiro (`recording_artifacts`).
    async fn register(&self, new: &NewRecording) -> Result<DateTime<Utc>, DomainError>;
    async fn store(&self, id: Uuid, content: &[u8]) -> Result<(), DomainError>;
    /// Desfaz uma gravação cujo ficheiro não ficou.
    async fn discard(&self, id: Uuid) -> Result<(), DomainError>;
    /// Mede o ficheiro e tira a miniatura (`true` = há). Nunca falha a gravação.
    async fn measure(&self, id: Uuid) -> (MediaInfo, bool);
    /// Avisa as organizações de quem carregou. Uma falha perde o aviso, e não a
    /// gravação.
    async fn announce(&self, uploader: Uuid, ready: &Ready<'_>);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_comes_from_who_uploads_or_from_the_room() {
        assert_eq!(kind_of(Some("broadcast"), "normal").unwrap(), "broadcast");
        assert_eq!(kind_of(Some(""), "training").unwrap(), "training");
        assert_eq!(kind_of(None, "normal").unwrap(), "meeting");
        assert!(kind_of(Some("Broadcast"), "normal").is_err());
    }

    /// Os clientes já lêem este texto e estes campos: não mudam.
    #[test]
    fn what_integrations_receive() {
        let media = MediaInfo {
            duration_ms: Some(61_000),
            ..MediaInfo::default()
        };
        let ready = Ready {
            id: Uuid::nil(),
            filename: "a.webm",
            size_bytes: 3 << 20,
            room_code: "abc",
            kind: "meeting",
            media: &media,
            source: "upload",
        };
        let e = ready.event();
        assert_eq!(e.name, "recording.ready");
        assert_eq!(e.text, "Nova gravação disponível: «a.webm» (3 MB)");
        assert_eq!(e.payload.as_object().unwrap().len(), 12);
        assert_eq!(e.payload["duration_ms"], 61_000);
        assert_eq!(e.payload["source"], "upload");
        assert!(e.payload["width"].is_null());
    }
}
