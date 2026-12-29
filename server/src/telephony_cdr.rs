//! Registos de chamada do FreeSWITCH: `mod_json_cdr` → `POST
//! /internal/v1/telephony/call-records` (ADR-0009 §6).
//!
//! **Porquê `mod_json_cdr` e não ler o ESL.** O CDR por HTTP chega no fim de
//! CADA chamada, com todas as variáveis do canal, e o módulo guarda-o em disco
//! e volta a tentar se o servidor não responder `2xx` (`retries`,
//! `log-dir`). Um subscritor ESL perde os eventos enquanto estiver desligado —
//! e um CDR perdido é uma chamada que não se cobra nem se audita.
//!
//! **Autenticação:** o segredo interno (`VOICE_INTERNAL_SECRET`) por HTTP Basic
//! (`cred` do `mod_json_cdr`) ou `X-Voice-Secret`, só no listener interno quando
//! `INTERNAL_BIND_ADDR` está definido.
//!
//! **Idempotência:** `(source, source_call_id)` é único. O reenvio do mesmo
//! CDR (o `mod_json_cdr` reenvia em falha, e um `2xx` perdido na rede também)
//! devolve `200` com o registo que já existe, sem duplicar custo.

use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use delonix_meet_application::cdr::CallIntake;
use delonix_meet_core::DomainError;
use delonix_meet_store::telephony::cdr::PgCallLedger;
use serde::Serialize;
use uuid::Uuid;

use crate::{error::ApiError, seiva_ports::RandomIds, AppState};

/// Máximo de um CDR JSON (um canal com muitas variáveis e callflow longo).
pub const MAX_CDR_BYTES: usize = 512 * 1024;

#[derive(Serialize)]
pub struct IngestResult {
    pub id: Uuid,
    /// `true` quando este CDR já tinha sido ingerido (reenvio).
    pub duplicate: bool,
}

/// `POST /internal/v1/telephony/call-records` — o `mod_json_cdr` do FreeSWITCH.
/// `201` novo, `200` reenvio, `204` se não é da telefonia, `422` sem organização
/// (o FreeSWITCH guarda-o no `log-dir` e volta a tentar; um operador vê-o no log
/// de erros).
pub async fn ingest_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    crate::voice::check_media_secret(&state, &headers)?;
    if body.len() > MAX_CDR_BYTES {
        return Err(DomainError::invalid("telephony.cdr_too_large", "CDR demasiado grande").into());
    }
    let intake = CallIntake {
        ledger: PgCallLedger {
            db: state.db.clone(),
        },
        routing: crate::telephony_service::routing(&state),
        ids: RandomIds,
    };
    let Some(stored) = intake.receive(&body).await? else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let status = match stored.duplicate {
        true => StatusCode::OK,
        false => StatusCode::CREATED,
    };
    let result = IngestResult {
        id: stored.id,
        duplicate: stored.duplicate,
    };
    Ok((status, Json(result)).into_response())
}
