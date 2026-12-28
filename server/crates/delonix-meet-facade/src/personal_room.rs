//! Contrato de «a minha sala».

use crate::rooms::Room;
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Como ligar para uma sala de conferência por telefone.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DialIn {
    /// Número em +E.164.
    pub number: String,
    /// PIN de 6 dígitos.
    pub pin: String,
}

/// A sala pessoal, o link para a partilhar e o dial-in, se houver.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct PersonalRoom {
    #[serde(flatten)]
    pub room: Room,
    /// Link partilhável (`https://<domínio da org>/#/r/<código>`, ou relativo
    /// se a organização não tem domínio).
    pub join_url: String,
    /// Número e PIN, se uma organização do dono tiver uma sala de voz ACTIVA
    /// ligada a este código. Só leitura: esta rota não cria DIDs.
    pub dial_in: Option<DialIn>,
}

/// Campos alteráveis. Um campo desconhecido é recusado (`422`): um campo que o
/// cliente escreve e o servidor ignora é pior do que não existir.
#[derive(Debug, Deserialize, Default, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdatePersonalRoomReq {
    /// 1–100 caracteres (depois de `trim`).
    pub name: Option<String>,
    pub waiting_room: Option<bool>,
}

/// `#[public]` quer dizer «sem permissão de organização»: cada pessoa só chega à
/// sua, e nenhuma operação recebe o id de outra. A sala nasce na primeira.
#[facade(version = "v1")]
pub trait MyRoom {
    #[public]
    async fn show(&self, owner: Uuid) -> Result<PersonalRoom, DomainError>;

    #[public]
    async fn change(
        &self,
        owner: Uuid,
        change: UpdatePersonalRoomReq,
    ) -> Result<PersonalRoom, DomainError>;

    /// O link antigo deixa de abrir, e o dial-in fica no código antigo.
    #[public]
    async fn rotate_code(&self, owner: Uuid) -> Result<PersonalRoom, DomainError>;

    /// `personal_room.no_dial_in` se a sala não tiver número.
    #[public]
    async fn rotate_pin(&self, owner: Uuid) -> Result<PersonalRoom, DomainError>;
}
