//! A recusa da base em apagar o que está retido por ordem legal (A-08).

use delonix_meet_core::DomainError;

/// `Some` quando foi um gatilho da migração 0134 a recusar: a mensagem dele
/// começa por `legal_hold:`.
#[must_use]
pub fn refusal(e: &sqlx::Error) -> Option<DomainError> {
    let by_trigger = e
        .as_database_error()
        .is_some_and(|db| db.message().starts_with("legal_hold:"));
    by_trigger.then(|| {
        DomainError::conflict(
            "legal_hold.active",
            "estes dados estão retidos por ordem legal (legal hold) e não podem ser apagados",
        )
    })
}

/// Para qualquer `DELETE` que apague, ou arraste em cascata, salas, gravações
/// ou chat: sem isto, a ordem legal sairia como um erro interno.
pub(crate) fn delete_error(e: sqlx::Error) -> DomainError {
    refusal(&e).unwrap_or_else(|| DomainError::internal(e))
}
