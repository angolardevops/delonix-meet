//! Contrato do contexto `live_page` — o link próprio de uma emissão ao vivo.

use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Caller;

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct LivePage {
    pub id: Uuid,
    pub org_id: Uuid,
    /// O fim do link: `#/live/{slug}`.
    pub slug: String,
    pub title: String,
    /// `link` (quem tiver o link) | `organization` (só membros, com sessão).
    pub visibility: String,
    /// `waiting` | `live` | `ended`.
    pub state: String,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct LivePagePage {
    pub items: Vec<LivePage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateLivePageReq {
    pub title: String,
    /// Omissão `link`.
    #[serde(default)]
    pub visibility: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct UpdateLivePageReq {
    pub title: Option<String>,
    pub visibility: Option<String>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// Só as páginas criadas por quem pede.
    #[serde(default)]
    pub mine: bool,
    /// 1-100, omissão 50.
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

impl ListQuery {
    pub fn page(self) -> PageRequest {
        PageRequest {
            page_size: self.page_size,
            page_token: self.page_token,
        }
    }
}

/// O que um espectador vê. Não leva quem criou, nem a organização: numa página
/// `link` quem lê isto não tem conta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct WatchLivePage {
    pub title: String,
    /// `waiting` | `live` | `ended`.
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// A playlist HLS, só com a emissão no ar. Muda a cada emissão.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist_url: Option<String>,
}

/// Uma emissão acabada de começar nesta página.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRun {
    pub page_id: Uuid,
    pub run_id: Uuid,
    pub title: String,
}

/// Páginas de emissão de uma organização.
///
/// Uma permissão para tudo, `broadcast.go_live`: criar a página, partilhá-la e
/// emitir nela é o mesmo acto de pôr a organização no ar. Ver é outra coisa —
/// é do espectador e decide-se pela visibilidade.
#[facade(version = "v1")]
pub trait LivePages {
    #[requires("broadcast.go_live")]
    async fn list(
        &self,
        caller: &Caller,
        mine: bool,
        page: PageRequest,
    ) -> Result<LivePagePage, DomainError>;

    #[requires("broadcast.go_live")]
    async fn create(
        &self,
        caller: &Caller,
        cmd: CreateLivePageReq,
    ) -> Result<LivePage, DomainError>;

    #[requires("broadcast.go_live")]
    async fn update(
        &self,
        caller: &Caller,
        page_id: Uuid,
        cmd: UpdateLivePageReq,
    ) -> Result<LivePage, DomainError>;

    /// Apaga uma página que não esteja no ar.
    #[requires("broadcast.go_live")]
    async fn delete(&self, caller: &Caller, page_id: Uuid) -> Result<(), DomainError>;

    /// Começa uma emissão nesta página, se não houver outra viva.
    #[requires("broadcast.go_live")]
    async fn begin(&self, caller: &Caller, page_id: Uuid) -> Result<LiveRun, DomainError>;
}

/// «Esta página não existe», ou é de outra organização, ou não é para ti.
pub const NOT_FOUND: &str = "live.page.not_found";
/// A página é da organização e quem pede não tem sessão.
pub const SIGN_IN_REQUIRED: &str = "live.page.sign_in_required";

#[cfg(test)]
mod tests {
    use super::*;
    use seiva_core::contract::Facade;

    #[test]
    fn every_method_requires_go_live() {
        let d = <LivePagesFacade as Facade>::DESCRIPTOR;
        assert_eq!(d.methods.len(), 5);
        for m in d.methods {
            assert_eq!(m.requires, "broadcast.go_live", "«{}»", m.name);
        }
    }
}
