//! Casos de uso da agenda de uma pessoa.

use std::collections::HashMap;

use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::agenda as rules;
use delonix_meet_facade::agenda::{Agenda, MeetingItem};
use uuid::Uuid;

pub struct AgendaService<R> {
    pub reader: R,
}

fn item(m: rules::AgendaItem) -> MeetingItem {
    MeetingItem {
        id: m.id,
        owner_id: m.owner_id,
        owner_name: m.owner_name,
        title: m.title,
        description: m.description,
        kind: m.kind,
        starts_at: m.starts_at,
        duration_min: m.duration_min,
        room_code: m.room_code,
        started_at: m.started_at,
        is_owner: m.is_owner,
        minutes: m.minutes,
        room_ref: m.room_ref,
        room_name: m.room_name,
        my_status: m.my_status,
        recurrence_freq: m.recurrence_freq,
        recurrence_interval: m.recurrence_interval,
        recurrence_parent_id: m.recurrence_parent_id,
        format: m.format,
        waiting_room: m.waiting_room,
        auto_record: m.auto_record,
        record_quality: m.record_quality,
        invitee_count: m.invitee_count,
        external_source: m.external_source,
    }
}

impl<R: rules::AgendaReader> Agenda for AgendaService<R> {
    async fn mine(&self, user_id: Uuid) -> Result<Vec<MeetingItem>, DomainError> {
        let found = self.reader.of(user_id, None).await?;
        Ok(found.into_iter().map(item).collect())
    }

    async fn pick(&self, user_id: Uuid, ids: &[Uuid]) -> Result<Vec<MeetingItem>, DomainError> {
        let found = self.reader.of(user_id, Some(ids)).await?;
        let mut by_id: HashMap<Uuid, _> = found.into_iter().map(|m| (m.id, m)).collect();
        let picked = ids.iter().filter_map(|id| by_id.remove(id));
        Ok(picked.map(item).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    struct Three;

    #[async_trait::async_trait]
    impl rules::AgendaReader for Three {
        async fn of(
            &self,
            user_id: Uuid,
            _: Option<&[Uuid]>,
        ) -> Result<Vec<rules::AgendaItem>, DomainError> {
            let one = |n: u128| rules::AgendaItem {
                id: Uuid::from_u128(n),
                owner_id: user_id,
                owner_name: "ana".into(),
                title: String::new(),
                description: String::new(),
                kind: "video".into(),
                starts_at: Utc::now(),
                duration_min: 30,
                room_code: None,
                started_at: None,
                is_owner: true,
                minutes: String::new(),
                room_ref: None,
                room_name: None,
                my_status: "owner".into(),
                recurrence_freq: None,
                recurrence_interval: 1,
                recurrence_parent_id: None,
                format: "meeting".into(),
                waiting_room: false,
                auto_record: false,
                record_quality: "1080p".into(),
                invitee_count: 0,
                external_source: None,
            };
            Ok((1..=3).map(one).collect())
        }
    }

    #[tokio::test]
    async fn picked_meetings_keep_the_order_asked_and_skip_the_unknown() {
        let service = AgendaService { reader: Three };
        let ids = [3, 99, 1].map(Uuid::from_u128);
        let picked = service.pick(Uuid::nil(), &ids).await.unwrap();
        let got: Vec<Uuid> = picked.iter().map(|m| m.id).collect();
        assert_eq!(got, [ids[0], ids[2]]);
    }
}
