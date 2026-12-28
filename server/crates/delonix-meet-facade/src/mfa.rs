//! Contrato do segundo factor por TOTP e dos códigos de recuperação.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, utoipa::ToSchema)]
pub struct EstadoMfa {
    pub enabled: bool,
    /// Inscrito mas por confirmar — o autenticador já tem o segredo, falta a prova.
    pub pending: bool,
    pub backup_codes_left: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Inscricao {
    /// Segredo em base32, para quem escreve à mão em vez de ler o QR.
    pub secret: String,
    /// URI `otpauth://` — é isto que vira código QR.
    pub otpauth_uri: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CodigoReq {
    /// Código TOTP de 6 dígitos (ou, na desactivação, também um código de recuperação).
    pub code: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CodigosRecuperacao {
    /// Mostrados UMA vez. Só o hash fica guardado.
    pub backup_codes: Vec<String>,
}

/// `#[public]` aqui quer dizer «sem permissão de organização»: tudo isto é da
/// própria pessoa, e o `user_id` vem da sessão, nunca do pedido.
#[facade(version = "v1")]
pub trait Mfa {
    #[public]
    async fn status(&self, user_id: Uuid) -> Result<EstadoMfa, DomainError>;

    /// Gera um segredo novo e devolve-o UMA vez.
    #[public]
    async fn enroll(&self, user_id: Uuid) -> Result<Inscricao, DomainError>;

    /// Confirma a inscrição e devolve os códigos de recuperação.
    #[public]
    async fn activate(
        &self,
        user_id: Uuid,
        cmd: CodigoReq,
    ) -> Result<CodigosRecuperacao, DomainError>;

    /// Exige um código válido: uma sessão roubada não chega.
    #[public]
    async fn disable(&self, user_id: Uuid, cmd: CodigoReq) -> Result<(), DomainError>;

    /// Quem chama já provou uma reautenticação recente.
    #[public]
    async fn regenerate_backup_codes(
        &self,
        user_id: Uuid,
    ) -> Result<CodigosRecuperacao, DomainError>;
}
