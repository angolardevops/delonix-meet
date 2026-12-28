//! Casos de uso das opções de sessão de uma reunião.

use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::own_account;
use delonix_meet_domain::scheduling::{
    meeting_reading::{ensure_host, MeetingReader},
    session_options::{self as rules, Options, Patch, SessionOptionsRepository},
};
use delonix_meet_facade::meeting_options::{MeetingOptions, SessionOptions, SessionOptionsPatch};
use uuid::Uuid;

pub struct MeetingOptionsService<M, R> {
    pub reader: M,
    pub repository: R,
}

fn dto(o: Options) -> SessionOptions {
    SessionOptions {
        format: o.format,
        waiting_room: o.waiting_room,
        auto_record: o.auto_record,
        record_quality: o.record_quality,
    }
}

fn patch(p: &SessionOptionsPatch) -> Patch {
    Patch {
        format: p.format.clone(),
        waiting_room: p.waiting_room,
        auto_record: p.auto_record,
        record_quality: p.record_quality.clone(),
    }
}

pub fn validate(options: &SessionOptions) -> Result<(), DomainError> {
    rules::ensure_format(&options.format)?;
    rules::ensure_record_quality(&options.record_quality)
}

pub fn validate_patch(p: &SessionOptionsPatch) -> Result<(), DomainError> {
    patch(p).validate()
}

pub async fn load(
    repository: &impl SessionOptionsRepository,
    meeting_id: Uuid,
) -> Result<SessionOptions, DomainError> {
    let found = repository.load(meeting_id).await?;
    found.map(dto).ok_or_else(own_account::not_found)
}

/// A mesma mudança para a sessão da pessoa e para a chave de API. **Não
/// verifica quem pede**: é de quem chama. Valida antes de escrever.
pub async fn apply(
    repository: &impl SessionOptionsRepository,
    meeting_id: Uuid,
    change: &SessionOptionsPatch,
) -> Result<SessionOptions, DomainError> {
    let change = patch(change);
    change.validate()?;
    let current = repository.load(meeting_id).await?;
    let current = current.ok_or_else(own_account::not_found)?;
    if change.is_empty() {
        return Ok(dto(current));
    }
    let next = change.over(current);
    rules::refuse_auto_record_on_e2ee(
        next.auto_record,
        repository.room_is_e2ee(meeting_id).await?,
    )?;
    repository.save(meeting_id, &next).await?;
    Ok(dto(next))
}

impl<M: MeetingReader, R: SessionOptionsRepository> MeetingOptions for MeetingOptionsService<M, R> {
    async fn change(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        patch: SessionOptionsPatch,
    ) -> Result<SessionOptions, DomainError> {
        let standing = self.reader.standing(meeting_id, user_id).await?;
        ensure_host(standing, "só o anfitrião altera as opções da reunião")?;
        apply(&self.repository, meeting_id, &patch).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting_reading::tests::{World, HOST, INVITEE, MEETING, STRANGER};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Store {
        e2ee: bool,
        saved: Mutex<Vec<Options>>,
    }

    #[async_trait::async_trait]
    impl SessionOptionsRepository for Store {
        async fn load(&self, _: Uuid) -> Result<Option<Options>, DomainError> {
            Ok(Some(Options {
                format: "meeting".into(),
                waiting_room: false,
                auto_record: false,
                record_quality: "1080p".into(),
            }))
        }
        async fn room_is_e2ee(&self, _: Uuid) -> Result<bool, DomainError> {
            Ok(self.e2ee)
        }
        async fn save(&self, _: Uuid, options: &Options) -> Result<(), DomainError> {
            self.saved.lock().unwrap().push(options.clone());
            Ok(())
        }
    }

    fn service(e2ee: bool) -> MeetingOptionsService<World, Store> {
        MeetingOptionsService {
            reader: World,
            repository: Store {
                e2ee,
                ..Default::default()
            },
        }
    }

    fn record() -> SessionOptionsPatch {
        SessionOptionsPatch {
            auto_record: Some(true),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn only_the_host_changes_the_options() {
        let s = service(false);
        for (who, code) in [(INVITEE, "meeting.not_host"), (STRANGER, "not_found")] {
            let refused = s.change(who, MEETING, record()).await;
            assert_eq!(refused.err().unwrap().code, code);
        }
        assert!(s.repository.saved.lock().unwrap().is_empty());
        assert!(s.change(HOST, MEETING, record()).await.unwrap().auto_record);
        assert_eq!(s.repository.saved.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_encrypted_room_or_an_empty_change_writes_nothing() {
        let s = service(true);
        let refused = s.change(HOST, MEETING, record()).await;
        assert_eq!(refused.err().unwrap().code, "meeting.auto_record_e2ee");
        let nothing = SessionOptionsPatch::default();
        assert!(!s.change(HOST, MEETING, nothing).await.unwrap().auto_record);
        assert!(s.repository.saved.lock().unwrap().is_empty());
    }
}
