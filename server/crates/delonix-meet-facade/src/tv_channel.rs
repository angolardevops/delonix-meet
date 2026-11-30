//! Contrato do contexto `tv_channel` — canais de TV pela Internet (RFC-0001).
//!
//! O trait é a fonte única: a permissão de cada método está aqui, e o bordo
//! HTTP lê-a do descritor (`TvChannelsFacade::DESCRIPTOR`) em vez de a repetir.

use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva::facade;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::Caller;

// ============================================================================
//  DTOs de fio — a forma que entra e sai pela rede, e o esquema OpenAPI dela.
//  NÃO são a entidade (essa é `delonix_meet_domain::content::tv_channel`): um
//  campo novo no domínio não aparece no fio sem passar por aqui.
// ============================================================================

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TvChannel {
    pub id: Uuid,
    pub org_id: Uuid,
    /// Endereço público (único na organização).
    pub slug: String,
    pub name: String,
    pub description: String,
    /// Nome IANA, p. ex. `Africa/Luanda`.
    pub timezone: String,
    /// `public` | `private` | `restricted`.
    pub visibility: String,
    /// Só leitura: `draft` até haver motor de emissão.
    pub status: String,
    /// Dias de retenção das gravações do canal; ausente = a política da organização.
    pub recording_retention_days: Option<i32>,
    /// Sobe a cada alteração; o PATCH tem de a trazer (concorrência optimista).
    pub version: i32,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TvChannelPage {
    pub items: Vec<TvChannel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateTvChannelReq {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Omissão `Africa/Luanda`.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Omissão `private`.
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub recording_retention_days: Option<i32>,
}

/// `null` explícito limpa o campo; ausente deixa-o como está.
fn some_nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::deserialize(d)?))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct UpdateTvChannelReq {
    /// A versão que o cliente viu. Se já não for a actual, `409`.
    pub version: i32,
    pub name: Option<String>,
    pub description: Option<String>,
    pub timezone: Option<String>,
    pub visibility: Option<String>,
    /// Um número define; `null` limpa (volta à política da organização).
    #[serde(default, deserialize_with = "some_nullable")]
    #[schema(value_type = Option<i32>)]
    pub recording_retention_days: Option<Option<i32>>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// 1-100, omissão 50.
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
}

impl From<ListQuery> for PageRequest {
    fn from(q: ListQuery) -> Self {
        PageRequest {
            page_size: q.page_size,
            page_token: q.page_token,
        }
    }
}

// ============================================================================
//  A facade
// ============================================================================

/// Canais de TV de uma organização: preparar, ler, alterar e apagar.
///
/// **Uma permissão para tudo, e é deliberado:** `broadcast.manage_channels`
/// prepara o canal; pôr no ar é `broadcast.go_live`, que não vive aqui
/// (ADR-0008 §4). Como o `#[requires(..)]` é obrigatório, um método novo sem
/// permissão declarada não compila.
///
/// Todos os métodos recebem um [`Caller`] já verificado e trabalham SÓ na
/// organização dele: nenhum leva um `org_id` à parte que pudesse vir do corpo
/// do pedido.
#[facade(version = "v1")]
pub trait TvChannels {
    /// Canais da organização, paginados por data de criação.
    #[requires("broadcast.manage_channels")]
    async fn list(
        &self,
        caller: &Caller,
        page: PageRequest,
    ) -> Result<TvChannelPage, DomainError>;

    /// Cria um canal (em `draft`).
    #[requires("broadcast.manage_channels")]
    async fn create(
        &self,
        caller: &Caller,
        cmd: CreateTvChannelReq,
    ) -> Result<TvChannel, DomainError>;

    /// Um canal.
    #[requires("broadcast.manage_channels")]
    async fn get(&self, caller: &Caller, channel_id: Uuid) -> Result<TvChannel, DomainError>;

    /// Altera um canal, recusando (`409`) se a versão que o cliente viu já não
    /// for a actual.
    #[requires("broadcast.manage_channels")]
    async fn update(
        &self,
        caller: &Caller,
        channel_id: Uuid,
        cmd: UpdateTvChannelReq,
    ) -> Result<TvChannel, DomainError>;

    /// Apaga um canal que não esteja em emissão.
    #[requires("broadcast.manage_channels")]
    async fn delete(&self, caller: &Caller, channel_id: Uuid) -> Result<(), DomainError>;
}

/// O código do erro «este canal não existe (ou é de outra organização)». O
/// bordo HTTP reconhece-o para responder `404` com o envelope de sempre.
pub const NOT_FOUND: &str = "tv.channel.not_found";

#[cfg(test)]
mod tests {
    use super::*;
    use seiva::contract::Facade;

    /// O descritor é o que o bordo HTTP lê: se uma permissão mudar aqui, muda
    /// no guarda sem ninguém ter de se lembrar do segundo sítio.
    #[test]
    fn o_descritor_declara_a_permissao_de_cada_metodo() {
        let d = <TvChannelsFacade as Facade>::DESCRIPTOR;
        assert_eq!(d.name, "TvChannels");
        assert_eq!(d.version, "v1");
        assert_eq!(d.methods.len(), 5);
        for m in d.methods {
            assert_eq!(
                m.requires, "broadcast.manage_channels",
                "o método «{}» declara outra permissão",
                m.name
            );
        }
    }
}
