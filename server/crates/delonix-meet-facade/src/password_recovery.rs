//! Contrato da reposição da palavra-passe pedida pela própria pessoa.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PasswordRecoveryReq {
    pub email: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PasswordRecoveryAccepted {
    /// Sempre `accepted`, exista a conta ou não.
    pub status: &'static str,
}

/// Dois passos, e a separação é segurança: o `ready` corre antes da resposta e
/// só fala do SERVIDOR; o `issue` corre depois dela, para o tempo de resposta
/// não dizer quem tem conta.
#[facade(version = "v1")]
pub trait PasswordRecovery {
    /// O servidor consegue mandar um link?
    #[public]
    async fn ready(&self) -> Result<(), DomainError>;

    /// `false`: não havia nada a enviar. É o caso normal, não um erro.
    #[public]
    async fn issue(&self, email: String) -> Result<bool, DomainError>;
}
