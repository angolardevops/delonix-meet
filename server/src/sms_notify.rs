//! SMS de reunião: a porta HTTP e os adaptadores (ADR-0005, «contactos»).
//!
//! As regras vivem em `delonix_meet_application::sms_meetings`. O lembrete não
//! tem daemon próprio: é uma das filas do SMS (`sms::levanta_filas`), e a
//! reivindicação é atómica na base — dois pods não lembram a mesma reunião.

use delonix_meet_application::sms_meetings::MeetingSmsService;
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    sms_meetings::{self, SmsHosts},
    sms_sending::Role,
};
use delonix_meet_store::telephony::{
    sms_contacts::PgSmsSettings, sms_meetings::PgSmsMeetings, sms_messages::PgSmsMessages,
};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    seiva_ports::AuditTrail,
    sms::{Directory, Quota},
    AppState,
};

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SkippedRecipient {
    pub user_id: Uuid,
    /// Código estável: `sms.recipient_opted_out`, `sms.recipient_no_phone`,
    /// `sms.recipient_not_member`, `sms.too_many_recipients`, `sms.no_route`,
    /// `sms.invalid_body`.
    pub reason: &'static str,
}

#[derive(Debug, Default, Serialize, utoipa::ToSchema)]
pub struct Delivery {
    pub queued: usize,
    pub skipped: Vec<SkippedRecipient>,
}

impl From<sms_meetings::Delivery> for Delivery {
    fn from(d: sms_meetings::Delivery) -> Self {
        let skipped = |s: sms_meetings::SkippedRecipient| SkippedRecipient {
            user_id: s.user_id,
            reason: s.reason,
        };
        Self {
            queued: d.queued,
            skipped: d.skipped.into_iter().map(skipped).collect(),
        }
    }
}

/// O que o agendamento devolve sobre SMS.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct MeetingSmsReport {
    pub invite: Option<Delivery>,
    pub reminder_min: Option<i32>,
}

/// A pertença e o papel decidem-se em `org.rs`.
pub(crate) struct Hosts<'a>(&'a AppState);

#[async_trait::async_trait]
impl SmsHosts for Hosts<'_> {
    async fn host_org(&self, host: Uuid) -> Result<Option<Uuid>, DomainError> {
        let orgs = crate::org::orgs_of_user(self.0, host).await;
        Ok(orgs.first().copied())
    }

    async fn role(&self, org: Uuid, user: Uuid) -> Result<Option<Role>, DomainError> {
        let role = crate::org::role_in_org(self.0, org, user).await;
        let role = role.map_err(crate::sessions::to_domain)?;
        Ok(role.map(|r| match r.as_str() {
            "admin" => Role::Admin,
            _ => Role::Member,
        }))
    }
}

pub(crate) type MeetingSms<'a> = MeetingSmsService<
    PgSmsMessages,
    PgSmsSettings,
    Directory<'a>,
    Quota<'a>,
    AuditTrail,
    PgSmsMeetings,
    Hosts<'a>,
>;

pub(crate) fn meeting_sms(state: &AppState) -> MeetingSms<'_> {
    MeetingSmsService {
        sending: crate::sms::sending(state),
        meetings: PgSmsMeetings {
            db: state.db.clone(),
        },
        hosts: Hosts(state),
    }
}
