//! As opções de sessão de uma reunião: formato, sala de espera e gravação
//! automática.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub const MEETING_FORMATS: &[&str] = &["meeting", "training", "broadcast", "hybrid"];
pub const RECORD_QUALITIES: &[&str] = &["2160p", "1080p", "720p", "audio"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub format: String,
    pub waiting_room: bool,
    pub auto_record: bool,
    pub record_quality: String,
}

/// O campo ausente fica como está.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Patch {
    pub format: Option<String>,
    pub waiting_room: Option<bool>,
    pub auto_record: Option<bool>,
    pub record_quality: Option<String>,
}

pub fn ensure_format(format: &str) -> Result<(), DomainError> {
    if !MEETING_FORMATS.contains(&format) {
        return Err(DomainError::invalid(
            "invalid_argument",
            "format must be meeting, training, broadcast or hybrid",
        ));
    }
    Ok(())
}

pub fn ensure_record_quality(quality: &str) -> Result<(), DomainError> {
    if !RECORD_QUALITIES.contains(&quality) {
        return Err(DomainError::invalid(
            "invalid_argument",
            "record_quality must be 2160p, 1080p, 720p or audio",
        ));
    }
    Ok(())
}

impl Patch {
    pub fn validate(&self) -> Result<(), DomainError> {
        self.format.as_deref().map_or(Ok(()), ensure_format)?;
        self.record_quality
            .as_deref()
            .map_or(Ok(()), ensure_record_quality)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    #[must_use]
    pub fn over(self, current: Options) -> Options {
        Options {
            format: self.format.unwrap_or(current.format),
            waiting_room: self.waiting_room.unwrap_or(current.waiting_room),
            auto_record: self.auto_record.unwrap_or(current.auto_record),
            record_quality: self.record_quality.unwrap_or(current.record_quality),
        }
    }
}

/// Gravação automática numa sala E2EE: o gravador do servidor não tem a chave,
/// e gravaria ruído cifrado. Recusa-se em vez de aceitar e não gravar.
pub fn refuse_auto_record_on_e2ee(auto_record: bool, e2ee: bool) -> Result<(), DomainError> {
    if auto_record && e2ee {
        return Err(DomainError::precondition(
            "meeting.auto_record_e2ee",
            "a gravação automática do servidor não é possível numa sala com encriptação ponta-a-ponta",
        )
        .with_field("auto_record", "incompatível com e2ee"));
    }
    Ok(())
}

/// Formato de reunião agendada (`meetings.format`) → formato da sala.
#[must_use]
pub fn room_format(meeting_format: &str) -> &'static str {
    match meeting_format {
        "training" => "training",
        "broadcast" => "broadcast",
        "hybrid" => "hybrid",
        _ => "normal",
    }
}

#[async_trait]
pub trait SessionOptionsRepository: Send + Sync {
    async fn load(&self, meeting_id: Uuid) -> Result<Option<Options>, DomainError>;
    /// Sem sala, ou com a sala já apagada, não.
    async fn room_is_e2ee(&self, meeting_id: Uuid) -> Result<bool, DomainError>;
    /// Na reunião e, se a sala já existe, na sala.
    async fn save(&self, meeting_id: Uuid, options: &Options) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Options {
        Options {
            format: "meeting".into(),
            waiting_room: true,
            auto_record: false,
            record_quality: "1080p".into(),
        }
    }

    #[test]
    fn what_is_missing_stays_as_it_was() {
        assert!(Patch::default().is_empty());
        assert_eq!(Patch::default().over(options()), options());
        let patch = Patch {
            waiting_room: Some(false),
            ..Default::default()
        };
        assert!(!patch.is_empty());
        let next = patch.over(options());
        assert_eq!(
            (next.waiting_room, next.format.as_str()),
            (false, "meeting")
        );
    }

    #[test]
    fn only_known_formats_and_qualities_pass() {
        assert!(MEETING_FORMATS.iter().all(|f| ensure_format(f).is_ok()));
        assert!(RECORD_QUALITIES
            .iter()
            .all(|q| ensure_record_quality(q).is_ok()));
        let bad = |format: Option<&str>, quality: Option<&str>| Patch {
            format: format.map(String::from),
            record_quality: quality.map(String::from),
            ..Default::default()
        };
        assert!(bad(Some("normal"), None).validate().is_err());
        assert!(bad(None, Some("4k")).validate().is_err());
        assert_eq!(
            (room_format("meeting"), room_format("hybrid")),
            ("normal", "hybrid")
        );
    }

    #[test]
    fn an_encrypted_room_never_records_by_itself() {
        let refused = refuse_auto_record_on_e2ee(true, true).unwrap_err();
        assert_eq!(refused.code, "meeting.auto_record_e2ee");
        assert!(refuse_auto_record_on_e2ee(true, false).is_ok());
        assert!(refuse_auto_record_on_e2ee(false, true).is_ok());
    }
}
