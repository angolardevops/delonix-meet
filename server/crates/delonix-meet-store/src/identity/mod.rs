//! Contexto **identity**: contas, credenciais, sessões, chaves de API.
//!
//! Primeira fatia: chaves `dlx_` (`org_api_keys`). O resto do contexto
//! (`users`, `auth`, `mfa`) continua no monólito — sai depois, na mesma
//! ordem do ADR-0006 §6 linha D.

pub mod api_key;
pub mod data_export;
pub mod email_proof;
pub mod mfa;
pub mod oauth;
pub mod own_account;
pub mod passkeys;
pub mod password_recovery;
pub mod password_reset;
pub mod registration;
pub mod role;
pub mod role_conflict;
pub mod role_write;
pub mod segregation;
pub mod session;
pub mod session_tokens;
pub mod sign_in;
pub mod sso;
