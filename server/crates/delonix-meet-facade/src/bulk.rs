//! O resultado de uma acção sobre muitas pessoas ou convites, item a item.

use serde::Serialize;
use uuid::Uuid;

#[derive(Serialize, utoipa::ToSchema)]
pub struct BulkItemResult {
    /// `member` | `invitation`.
    pub kind: &'static str,
    pub id: Uuid,
    pub ok: bool,
    /// Houve mudança (um item já no estado pedido dá `ok` sem mudança).
    pub changed: bool,
    pub code: Option<String>,
    pub message: Option<String>,
    /// Só em `resend_invitation`: o token novo, esta única vez.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl BulkItemResult {
    #[must_use]
    pub fn done(kind: &'static str, id: Uuid, changed: bool, token: Option<String>) -> Self {
        Self {
            kind,
            id,
            ok: true,
            changed,
            code: None,
            message: None,
            token,
        }
    }

    #[must_use]
    pub fn failed(kind: &'static str, id: Uuid, code: String, message: String) -> Self {
        Self {
            kind,
            id,
            ok: false,
            changed: false,
            code: Some(code),
            message: Some(message),
            token: None,
        }
    }
}
