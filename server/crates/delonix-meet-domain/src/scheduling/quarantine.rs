//! A quarentena: os convidados que não responderam a uma reunião que já
//! começou.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Um período desconhecido conta como o mês.
#[must_use]
pub fn period_days(period: &str) -> i32 {
    match period {
        "week" => 7,
        "quarter" => 90,
        "year" => 365,
        _ => 30,
    }
}

#[derive(Debug, Clone)]
pub struct Unanswered {
    pub user_id: Uuid,
    pub username: String,
    pub count: i64,
}

#[async_trait]
pub trait QuarantineRepository: Send + Sync {
    /// Marca o que falta marcar da organização nos últimos `days` dias.
    async fn sweep_org(&self, org_id: Uuid, days: i32) -> Result<(), DomainError>;
    async fn ranking(&self, org_id: Uuid, days: i32) -> Result<Vec<Unanswered>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_period_is_a_month() {
        let days = ["week", "month", "quarter", "year", "decade", ""].map(period_days);
        assert_eq!(days, [7, 30, 90, 365, 30, 30]);
    }
}
