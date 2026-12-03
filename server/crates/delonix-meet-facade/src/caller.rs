//! Quem está a chamar — já autenticado e já autorizado.
//!
//! É o equivalente, neste produto, ao `seiva_http::Ctx`: o contexto que o
//! transporte injecta num método de facade. Não usamos o do framework por uma
//! razão medida: o `Ctx` do Seiva traz um `Principal` com UM inquilino
//! (`tenant: Option<String>`), e aqui uma pessoa pertence a VÁRIAS
//! organizações — a organização de um pedido vem do caminho e decide-se em
//! `org.rs`, nunca do corpo (invariante 2 do `AGENTS.md`). Além disso o `Ctx`
//! vive no `seiva-http`, que arrasta o axum: um contrato não deve conhecer o
//! transporte.
//!
//! **Fecha-se do lado de fora.** Um `Caller` só existe depois de o bordo HTTP
//! ter verificado a sessão E a capacidade que o descritor da facade exige. A
//! camada `application` recebe-o já verificado e nunca o verifica outra vez —
//! e, por não haver construtor que o dispense, também não consegue inventá-lo.

use uuid::Uuid;

/// O autor de um pedido, dentro de uma organização.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    user_id: Uuid,
    org_id: Uuid,
}

impl Caller {
    /// Constrói o contexto. Só o bordo HTTP (camada `interface`) chama isto, e
    /// só DEPOIS de `org::require_capability` ter deixado passar a capacidade
    /// que o descritor declara.
    #[must_use]
    pub fn verified(user_id: Uuid, org_id: Uuid) -> Self {
        Self { user_id, org_id }
    }

    /// Quem pediu.
    #[must_use]
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    /// A organização em cujo nome pediu — a única que o caso de uso vai tocar.
    #[must_use]
    pub fn org_id(&self) -> Uuid {
        self.org_id
    }
}
