//! Contrato das salas de cada pessoa.

use chrono::{DateTime, Utc};
use delonix_meet_core::{page::PageRequest, DomainError};
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Sala de conferência. O `code` (`abc-defg-hij`) é a credencial de acesso
/// por link, estilo Meet.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Room {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub owner_id: Uuid,
    /// `mesh` | `sfu`.
    pub topology: String,
    pub waiting_room: bool,
    pub e2ee: bool,
    /// `normal` (por defeito), `training` (só este permite salas de grupo),
    /// `broadcast` ou `hybrid`. Passa a `recordings.kind` das gravações da sala.
    pub format: String,
    /// A sala aceita convidados SEM conta (`POST /api/rooms/{code}/guest-join`).
    /// Mesmo aceitando, um convidado passa SEMPRE pela sala de espera.
    pub allow_guests: bool,
    pub created_at: DateTime<Utc>,
}

/// Uma página de salas, no formato de listagem do ADR-0004 §4.
#[derive(Serialize, utoipa::ToSchema)]
pub struct RoomPage {
    pub items: Vec<Room>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateRoomReq {
    /// 1–100 caracteres (depois de `trim`).
    pub name: String,
    /// `mesh` | `sfu` (omissão `sfu`).
    #[serde(default)]
    pub topology: Option<String>,
    #[serde(default)]
    pub waiting_room: bool,
    /// Encriptação ponta-a-ponta do media (a chave nunca passa pelo servidor).
    #[serde(default)]
    pub e2ee: bool,
    /// 'normal' (por defeito), 'training' (ativa salas de grupo), 'broadcast' ou 'hybrid'.
    #[serde(default)]
    pub format: Option<String>,
    /// Aceitar convidados sem conta. Ausente = sim (ver migração 0075).
    #[serde(default)]
    pub allow_guests: Option<bool>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchRoomReq {
    /// Único campo alterável hoje. `deny_unknown_fields`: um campo que o
    /// cliente escreve e o servidor ignora é pior do que um que não existe.
    pub allow_guests: bool,
}

/// O que a porta de uma sala mostra a quem chega com o link e ainda não tem
/// sessão nenhuma.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoomEntrance {
    pub code: String,
    /// Nome da sala — que numa sala de reunião é o título da reunião.
    pub name: String,
    pub allow_guests: bool,
    pub waiting_room: bool,
    pub e2ee: bool,
    /// Hora marcada, quando a sala pertence a uma reunião agendada. `null`
    /// numa sala ad-hoc, que não tem hora nenhuma e está sempre aberta.
    pub starts_at: Option<DateTime<Utc>>,
    pub duration_min: Option<i32>,
    /// `true` quando se pode entrar já: sala ad-hoc, anfitrião já arrancou, ou
    /// a hora marcada chegou. `false` é o que faz o cliente mostrar a contagem
    /// em vez da sala.
    pub open: bool,
}

/// `#[public]` quer dizer «sem permissão de organização»: a dona de uma sala é
/// uma pessoa, e o código é a credencial de quem a visita.
#[facade(version = "v1")]
pub trait Rooms {
    /// As salas de que a pessoa é dona, da mais recente para a mais antiga.
    #[public]
    async fn mine(&self, owner: Uuid, page: PageRequest) -> Result<RoomPage, DomainError>;

    #[public]
    async fn show(&self, room_code: &str) -> Result<Room, DomainError>;

    /// A porta da sala, antes de qualquer sessão.
    #[public]
    async fn entrance(&self, room_code: &str) -> Result<RoomEntrance, DomainError>;

    #[public]
    async fn create(&self, owner: Uuid, request: CreateRoomReq) -> Result<Room, DomainError>;

    /// Só a dona.
    #[public]
    async fn change(
        &self,
        user: Uuid,
        room_code: &str,
        change: PatchRoomReq,
    ) -> Result<Room, DomainError>;

    /// Só a dona, e só uma sala sem nada agarrado.
    #[public]
    async fn delete(&self, user: Uuid, room_code: &str) -> Result<(), DomainError>;
}
