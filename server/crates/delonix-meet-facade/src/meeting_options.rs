//! Contrato das opções de sessão de uma reunião.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

fn default_format() -> String {
    "meeting".into()
}

fn default_record_quality() -> String {
    "1080p".into()
}

/// Opções de sessão de uma reunião (migração 0059).
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionOptions {
    #[serde(default = "default_format")]
    pub format: String,
    #[serde(default)]
    pub waiting_room: bool,
    #[serde(default)]
    pub auto_record: bool,
    #[serde(default = "default_record_quality")]
    pub record_quality: String,
}

/// Alteração parcial das opções de sessão: o campo ausente fica como está.
#[derive(Debug, Default, Deserialize, utoipa::ToSchema)]
pub struct SessionOptionsPatch {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub waiting_room: Option<bool>,
    #[serde(default)]
    pub auto_record: Option<bool>,
    #[serde(default)]
    pub record_quality: Option<String>,
}

/// `PATCH /api/meetings/{meeting_id}` — só as opções de sessão (R184). Campos
/// fora destes são recusados, não ignorados: um título mandado aqui não muda
/// nada e o cliente tem de o saber.
#[derive(Debug, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchMeetingOptionsReq {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub waiting_room: Option<bool>,
    #[serde(default)]
    pub auto_record: Option<bool>,
    #[serde(default)]
    pub record_quality: Option<String>,
}

impl From<PatchMeetingOptionsReq> for SessionOptionsPatch {
    fn from(req: PatchMeetingOptionsReq) -> Self {
        Self {
            format: req.format,
            waiting_room: req.waiting_room,
            auto_record: req.auto_record,
            record_quality: req.record_quality,
        }
    }
}

/// `#[public]` quer dizer «sem permissão de organização»: só o anfitrião,
/// `user_id` já autenticado, altera as opções.
#[facade(version = "v1")]
pub trait MeetingOptions {
    /// O que não vier fica como está. Devolve as opções como ficaram.
    #[public]
    async fn change(
        &self,
        user_id: Uuid,
        meeting_id: Uuid,
        patch: SessionOptionsPatch,
    ) -> Result<SessionOptions, DomainError>;
}
