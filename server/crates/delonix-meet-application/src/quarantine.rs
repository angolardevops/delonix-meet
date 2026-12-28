//! Caso de uso da quarentena.

use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::quarantine as rules;
use delonix_meet_facade::quarantine::{Quarantine, QuarantineRow};
use delonix_meet_facade::Caller;

pub struct QuarantineService<R> {
    pub repository: R,
}

impl<R: rules::QuarantineRepository> Quarantine for QuarantineService<R> {
    async fn ranking(
        &self,
        caller: &Caller,
        period: &str,
    ) -> Result<Vec<QuarantineRow>, DomainError> {
        let (org, days) = (caller.org_id(), rules::period_days(period));
        // Marca antes de contar: a análise fica exacta sem esperar pela tarefa
        // de fundo.
        self.repository.sweep_org(org, days).await?;
        let found = self.repository.ranking(org, days).await?;
        let row = |u: rules::Unanswered| QuarantineRow {
            user_id: u.user_id,
            username: u.username,
            count: u.count,
        };
        Ok(found.into_iter().map(row).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use uuid::Uuid;

    #[derive(Default)]
    struct Marked(Mutex<Option<(Uuid, i32)>>);

    #[async_trait::async_trait]
    impl rules::QuarantineRepository for Marked {
        async fn sweep_org(&self, org_id: Uuid, days: i32) -> Result<(), DomainError> {
            *self.0.lock().unwrap() = Some((org_id, days));
            Ok(())
        }
        async fn ranking(
            &self,
            org_id: Uuid,
            days: i32,
        ) -> Result<Vec<rules::Unanswered>, DomainError> {
            let swept = *self.0.lock().unwrap() == Some((org_id, days));
            Ok(vec![rules::Unanswered {
                user_id: Uuid::nil(),
                username: "ana".into(),
                count: i64::from(swept),
            }])
        }
    }

    #[tokio::test]
    async fn what_is_counted_was_marked_first_for_the_same_org_and_period() {
        let service = QuarantineService {
            repository: Marked::default(),
        };
        let caller = Caller::verified(Uuid::from_u128(1), Uuid::from_u128(2));
        let rows = service.ranking(&caller, "week").await.unwrap();
        assert_eq!(rows[0].count, 1);
    }
}
