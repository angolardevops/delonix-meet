//! Prova de posse do domínio de email de uma organização (A3, revisão de
//! segurança de 2026-10-09).
//!
//! O registo não verifica o email de quem cria uma organização, e
//! `organizations_email_domain_uidx` dá o domínio a quem chegar primeiro --
//! inofensivo enquanto o domínio só identifica a org, perigoso a partir do
//! momento em que activa `enforce_sso` (bloqueia login por password de toda
//! a gente desse domínio) ou o JIT de SSO (cria contas novas a partir dele).
//! Este módulo é o que falta entre as duas coisas: um registo DNS TXT, no
//! mesmo espírito do `_acme-challenge` do Let's Encrypt -- quem controla a
//! zona DNS do domínio é quem o pode activar.
use delonix_meet_core::DomainError;
use delonix_meet_domain::organization::domain_proof::TxtLookup;
use hickory_resolver::proto::rr::{RData, RecordType};
use hickory_resolver::TokioResolver;

/// O DNS a sério. A regra (nome do registo, valor, quando se consulta) vive no
/// domínio.
pub struct Dns;

fn resolver_error(e: impl std::fmt::Display) -> DomainError {
    DomainError::internal(format!("resolvedor DNS: {e}"))
}

#[async_trait::async_trait]
impl TxtLookup for Dns {
    async fn publishes(&self, name: &str, expected: &str) -> Result<bool, DomainError> {
        let resolver = TokioResolver::builder_tokio()
            .map_err(resolver_error)?
            .build()
            .map_err(resolver_error)?;
        // NXDOMAIN é o caso normal de "ainda não publicou". Qualquer outro erro
        // de rede também dá `false` de propósito: um resolvedor instável não
        // pode ficar a dar 500 a um admin que só está a tentar verificar o
        // domínio -- `false` só atrasa, nunca verifica o que não está lá.
        let Ok(lookup) = resolver.lookup(name, RecordType::TXT).await else {
            return Ok(false);
        };
        Ok(lookup.answers().iter().any(|record| {
            let RData::TXT(txt) = &record.data else {
                return false;
            };
            txt.txt_data
                .iter()
                .any(|chunk| chunk.as_ref() == expected.as_bytes())
        }))
    }
}
