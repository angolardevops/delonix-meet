//! Quem liga por telefone, IDENTIFICADO (plano de produção, item 3.8, lote 2
//! — R279).
//!
//! O IVR sabe quem liga em dois casos: a chamada vem de um ramal registado
//! (o FreeSWITCH autenticou-o por digest), ou quem liga de fora marcou o seu
//! ramal e o PIN (`extension_pin::verify_from_call`). Em ambos é o SERVIDOR
//! que conclui a identidade — o Lua não é fonte de verdade de quem é quem.
//!
//! O que viaja até à ponte telefone↔sala não é o nome nem a pessoa: é um
//! bilhete opaco, de uso único e de vida curta, num cabeçalho SIP da perna
//! que o FreeSWITCH origina (`X-Delonix-Caller-Ticket`). A ponte troca-o pela
//! identidade ao sentar a chamada no censo. Só o hash fica na base.
//!
//! O bilhete vale para UMA sala (`room_code`): apresentado noutra, não
//! identifica ninguém. Sem bilhete, ou com um bilhete gasto, expirado ou de
//! outra sala, a chamada entra como sempre entrou — «Telefone», anónimo.

pub use delonix_meet_domain::telephony::caller_ticket::CallerIdentity;
use delonix_meet_domain::telephony::caller_ticket::{CallerTickets, NewTicket};
use delonix_meet_store::telephony::caller_ticket::PgCallerTickets;
use uuid::Uuid;

use crate::{error::ApiError, AppState};

/// Quanto tempo o bilhete vale. Entre o IVR o receber e a ponte atender o
/// `INVITE` passam as frases de boas-vindas — segundos. Quarenta e cinco
/// cobrem um FreeSWITCH lento; mais do que isso era só tempo em que um
/// bilhete que não chegou à ponte (ela em baixo, a chamada caída na
/// conferência local) continuava a valer, escrito no log e no CDR do
/// FreeSWITCH. Se a ponte RECUSAR o `INVITE`, o bilhete é invalidado na hora
/// ([`discard`]).
const TICKET_TTL_SECS: f64 = 45.0;

/// A variável de canal que faz o FreeSWITCH pôr o cabeçalho na perna para a
/// ponte (`sip_h_<Cabeçalho>`). O Lua copia as `channel_vars` que o servidor
/// lhe dá sem as conhecer pelo nome.
pub(crate) fn channel_var() -> String {
    format!("sip_h_{}", crate::phone_bridge::sip::CALLER_TICKET_HEADER)
}

fn tickets(db: &sqlx::PgPool) -> PgCallerTickets {
    PgCallerTickets { db: db.clone() }
}

/// Emite um bilhete para `room_code`. Devolve o valor em claro — sai UMA vez,
/// para o IVR.
pub(crate) async fn issue(
    state: &AppState,
    org_id: Uuid,
    room_code: &str,
    extension_id: Uuid,
    who: &CallerIdentity,
) -> Result<String, ApiError> {
    let token = delonix_meet_core::crypto::random_hex(32);
    let ticket = NewTicket {
        token_hash: delonix_meet_core::crypto::sha256_hex(&token),
        org_id,
        room_code,
        extension_id,
        who,
        ttl_secs: TICKET_TTL_SECS,
    };
    tickets(&state.db).issue(&ticket).await?;
    Ok(token)
}

/// Troca o bilhete pela identidade, UMA vez, e só para a sala dele.
pub(crate) async fn redeem(
    db: &sqlx::PgPool,
    token: &str,
    room_code: &str,
) -> Option<CallerIdentity> {
    let hash = delonix_meet_core::crypto::sha256_hex(token);
    let found = tickets(db).redeem(&hash, room_code).await;
    found
        .map_err(|e| tracing::warn!(error = %e, "bilhete de identidade da chamada: leitura falhou"))
        .ok()
        .flatten()
}

/// Invalida um bilhete que não entrou em sala nenhuma (a ponte recusou o
/// `INVITE` que o trazia). Idempotente; um bilhete que não existe não é erro.
pub(crate) async fn discard(db: &sqlx::PgPool, token: &str) {
    let hash = delonix_meet_core::crypto::sha256_hex(token);
    if let Err(e) = tickets(db).discard(&hash).await {
        tracing::warn!(error = %e, "bilhete de identidade da chamada: invalidação falhou");
    }
}
