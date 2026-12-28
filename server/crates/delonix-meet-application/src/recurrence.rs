//! Casos de uso das séries de reuniões. Correm depois de criar e na passagem
//! diária; nenhum é uma rota, por isso não há contrato na `facade`.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use delonix_meet_domain::scheduling::recurrence::{Series, SeriesRepository};
use uuid::Uuid;

async fn append(
    repository: &impl SeriesRepository,
    series: &Series,
    now: DateTime<Utc>,
) -> Result<(), DomainError> {
    let occurrences = series.occurrences(now);
    if occurrences.is_empty() {
        return Ok(());
    }
    repository.append(series.id, &occurrences).await
}

/// Gera as ocorrências de uma reunião acabada de criar. Sem recorrência, nada.
pub async fn fill(
    repository: &impl SeriesRepository,
    meeting_id: Uuid,
    now: DateTime<Utc>,
) -> Result<(), DomainError> {
    match repository.find(meeting_id).await? {
        Some(series) => append(repository, &series, now).await,
        None => Ok(()),
    }
}

/// Empurra o horizonte de todas as séries activas. Uma que falha não impede as
/// outras: volta-se a tentar na passagem seguinte.
pub async fn extend_all(
    repository: &impl SeriesRepository,
    now: DateTime<Utc>,
) -> Result<(), DomainError> {
    let active = repository.active().await?;
    for series in active.iter().filter(|s| !s.is_complete()) {
        if let Err(e) = append(repository, series, now).await {
            tracing::warn!(meeting_id = %series.id, error = %e, "série: ocorrências por gerar");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Três séries diárias de 3. A primeira falha sempre, a última está cheia.
    #[derive(Default)]
    struct Calendar(Mutex<Vec<(Uuid, usize)>>);

    fn series(n: u128, children: i64) -> Series {
        Series {
            id: Uuid::from_u128(n),
            starts_at: Utc::now(),
            freq: "daily".into(),
            interval: 1,
            until: None,
            count: Some(3),
            byday: None,
            children,
        }
    }

    #[async_trait::async_trait]
    impl SeriesRepository for Calendar {
        async fn find(&self, id: Uuid) -> Result<Option<Series>, DomainError> {
            Ok((id == Uuid::from_u128(2)).then(|| series(2, 0)))
        }
        async fn active(&self) -> Result<Vec<Series>, DomainError> {
            Ok(vec![series(1, 0), series(2, 0), series(3, 3)])
        }
        async fn append(&self, id: Uuid, at: &[DateTime<Utc>]) -> Result<(), DomainError> {
            if id == Uuid::from_u128(1) {
                return Err(DomainError::internal("base em baixo"));
            }
            self.0.lock().unwrap().push((id, at.len()));
            Ok(())
        }
    }

    #[tokio::test]
    async fn one_failing_series_does_not_stop_the_others_and_a_full_one_is_left_alone() {
        let calendar = Calendar::default();
        extend_all(&calendar, Utc::now()).await.unwrap();
        let done = calendar.0.lock().unwrap().clone();
        assert_eq!(done, [(Uuid::from_u128(2), 3)]);
    }

    #[tokio::test]
    async fn a_meeting_without_recurrence_generates_nothing() {
        let calendar = Calendar::default();
        fill(&calendar, Uuid::from_u128(7), Utc::now())
            .await
            .unwrap();
        assert!(calendar.0.lock().unwrap().is_empty());
        fill(&calendar, Uuid::from_u128(2), Utc::now())
            .await
            .unwrap();
        assert_eq!(calendar.0.lock().unwrap().len(), 1);
    }
}
