//! Contrato do telefone de um membro, da política de envio e do consentimento.

use crate::Caller;
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, Deserialize, ToSchema)]
pub struct PolicyBody {
    /// `admins` | `members`.
    pub send_policy: String,
}

#[derive(Deserialize, ToSchema)]
pub struct PhoneReq {
    /// Número (qualquer forma que `normalize_msisdn` aceite) ou `null` para apagar.
    #[serde(default)]
    pub phone: Option<String>,
    /// `true` apaga e devolve o campo à sincronização do directório.
    #[serde(default)]
    pub follow_directory: bool,
}

#[derive(Serialize, ToSchema)]
pub struct PhoneResp {
    pub user_id: Uuid,
    pub phone: Option<String>,
    pub phone_source: Option<&'static str>,
}

/// O telefone do próprio em cada org activa (para o perfil).
#[derive(Serialize, ToSchema)]
pub struct MemberPhone {
    pub org_id: Uuid,
    pub org_name: String,
    pub phone: Option<String>,
    pub phone_source: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct SmsPreferences {
    pub contact_opt_out: bool,
    pub meeting_opt_out: bool,
    /// O telefone do próprio em cada org activa (editável pela rota acima).
    pub phones: Vec<MemberPhone>,
}

#[derive(Deserialize, ToSchema)]
pub struct SmsPreferencesReq {
    pub contact_opt_out: Option<bool>,
    pub meeting_opt_out: Option<bool>,
}

#[facade(version = "v1")]
pub trait SmsContacts {
    #[requires("org.member")]
    async fn policy(&self, caller: &Caller) -> Result<PolicyBody, DomainError>;

    #[requires("org.administer")]
    async fn set_policy(&self, caller: &Caller, req: PolicyBody)
        -> Result<PolicyBody, DomainError>;

    #[requires("org.member")]
    async fn set_own_phone(&self, caller: &Caller, req: PhoneReq)
        -> Result<PhoneResp, DomainError>;

    #[requires("org.administer")]
    async fn set_member_phone(
        &self,
        caller: &Caller,
        member: Uuid,
        req: PhoneReq,
    ) -> Result<PhoneResp, DomainError>;

    /// `#[public]` quer dizer «sem permissão de organização»: o consentimento é
    /// da pessoa, e não há operação que receba o de outra.
    #[public]
    async fn preferences(&self, owner: Uuid) -> Result<SmsPreferences, DomainError>;

    #[public]
    async fn change_preferences(
        &self,
        owner: Uuid,
        req: SmsPreferencesReq,
    ) -> Result<SmsPreferences, DomainError>;
}
