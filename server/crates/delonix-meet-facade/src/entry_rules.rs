//! Contrato das regras de entrada numa organização.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};

use crate::Caller;

#[derive(Serialize, utoipa::ToSchema)]
pub struct AttendanceLog {
    pub enabled: bool,
    /// `false` enquanto não houver integração com `hr.attendance`.
    pub available: bool,
    pub reason: &'static str,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct EntryRules {
    /// Criar conta na primeira entrada pelo Odoo (só para `approved_domains`, se houver).
    pub create_account_on_first_login: bool,
    pub approved_domains: Vec<String>,
    /// Suspender (razão `odoo_exit`) quem deixa de estar activo no Odoo.
    pub suspend_on_odoo_exit: bool,
    pub external_guest_ttl_hours: i32,
    pub attendance_log: AttendanceLog,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct EntryRulesReq {
    pub create_account_on_first_login: bool,
    pub approved_domains: Vec<String>,
    pub suspend_on_odoo_exit: bool,
    pub external_guest_ttl_hours: i32,
    /// Recusado a `true` enquanto a integração não existir.
    #[serde(default)]
    pub attendance_log_enabled: bool,
}

#[facade(version = "v1")]
pub trait EntryRulesAdmin {
    #[requires("admin.manage_accounts")]
    async fn get(&self, caller: &Caller) -> Result<EntryRules, DomainError>;

    /// Substitui as regras todas.
    #[requires("admin.manage_accounts")]
    async fn replace(&self, caller: &Caller, cmd: EntryRulesReq)
        -> Result<EntryRules, DomainError>;
}
