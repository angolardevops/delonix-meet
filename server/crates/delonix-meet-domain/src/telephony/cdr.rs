//! Guardar uma chamada acabada: de quem é, e quanto custou.

use super::{
    cost::{call_cost, price_at, PricePoint},
    money::Money,
    ports::{CallDetail, Direction},
};
use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// O custo, congelado ao preço em vigor quando a chamada começou; sem custo,
/// a razão, legível por máquina.
#[derive(Debug, Clone, PartialEq)]
pub struct Billing {
    pub cost: Option<Money>,
    pub price_id: Option<Uuid>,
    pub reason: Option<&'static str>,
}

impl Billing {
    #[must_use]
    pub fn unbilled(reason: &'static str) -> Self {
        Self {
            cost: None,
            price_id: None,
            reason: Some(reason),
        }
    }

    /// `prices` são os do tronco por onde saiu; `None` sem tronco.
    #[must_use]
    pub fn of(call: &CallDetail, prices: Option<&[PricePoint]>) -> Self {
        let prices = match (call.direction, prices) {
            (Direction::Inbound, _) => return Self::unbilled("inbound_not_billed"),
            (Direction::Outbound, None) => return Self::unbilled("no_trunk"),
            (Direction::Outbound, Some(prices)) => prices,
        };
        match price_at(prices, call.started_at) {
            None => Self::unbilled("no_price_in_force"),
            Some(price) => Self {
                cost: Some(call_cost(call.billsec, price.price_per_min)),
                price_id: Some(price.id),
                reason: None,
            },
        }
    }
}

pub struct NewCallRecord<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    /// Já confirmado como sendo da organização.
    pub trunk_id: Option<Uuid>,
    pub call: &'a CallDetail,
    pub billing: Billing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stored {
    pub id: Uuid,
    /// O mesmo registo já cá estava: o media server reenvia em falha.
    pub duplicate: bool,
}

#[async_trait]
pub trait CallLedger: Send + Sync {
    async fn org_exists(&self, org: Uuid) -> Result<bool, DomainError>;
    async fn org_of_voice_room(&self, room: Uuid) -> Result<Option<Uuid>, DomainError>;
    async fn trunk_belongs(&self, org: Uuid, trunk: Uuid) -> Result<bool, DomainError>;
    /// Idempotente pelo id da chamada no media server.
    async fn store(&self, record: &NewCallRecord<'_>) -> Result<Stored, DomainError>;
}
