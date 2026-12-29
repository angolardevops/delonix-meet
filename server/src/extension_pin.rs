//! O PIN de um ramal (plano de produção, item 3.8, lote 1 — R276).
//!
//! Três coisas separadas (decisão do dono, 2026-10-04): o NÚMERO do ramal é a
//! identidade e não é secreto; a PASSWORD SIP é a credencial do aparelho
//! (`ramais.rs`); o PIN é um código secreto de seis dígitos.
//!
//! O que este módulo garante:
//!
//! - o PIN é sorteado pelo servidor (aleatoriedade do SO, sem enviesamento) ou
//!   escolhido por quem tem direito a isso, e nos dois casos passa pelas mesmas
//!   recusas (`delonix_meet_domain::telephony::extension_pin::pin_refusal`);
//! - só o hash (Argon2, `auth::hash_password`) fica na base; o valor em claro
//!   existe UMA vez, na resposta que o gera, e nenhuma leitura o devolve — as
//!   leituras só dizem o estado (`unset` / `set` / `locked`);
//! - **quem vê o PIN de quem.** O PIN de um ramal de PESSOA é dela: só ela o
//!   gera ou escolhe, na sua área (`/my-extension`). O administrador não o vê
//!   nem o define — «forçar a regeneração» é LIMPAR o PIN
//!   (`DELETE …/extensions/{id}/pin`): fica «por definir» e a pessoa gera um
//!   novo. O PIN de um ramal da EMPRESA (sem pessoa) é do administrador: é ele
//!   que o gera ou escolhe, e o vê uma vez;
//! - cinco falhas numa janela de quinze minutos bloqueiam o PIN — quinze
//!   minutos no primeiro bloqueio, o dobro em cada reincidência —, e cada
//!   falha e cada bloqueio ficam na auditoria imutável (`audit::log`), com o
//!   actor de SISTEMA e o ramal no alvo — nunca em nome do dono do ramal, que
//!   é a vítima de quem anda a adivinhar.
//!
//! **A verificação (R279)** passa primeiro por um travão por ORIGEM da
//! chamada (número e rede, segundo o FreeSWITCH), que trava à terceira falha,
//! por vinte minutos — antes de a mesma origem poder juntar as cinco que
//! bloqueiam um ramal, e por mais tempo do que a janela dele. O
//! contador do ramal tem janela, e o bloqueio dobra a cada reincidência.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    seiva_ports::{AuditTrail, CountedAuditTrail},
    sessions::to_domain,
    voice::check_media_secret,
    AppState,
};
use delonix_meet_application::extension_access::ExtensionAccessService;
use delonix_meet_application::extension_pin_check::PinCheckService;
use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::{
    extension_access::{ExtensionSecrets, TicketToken},
    extension_pin::{self as rules, ExtensionPeople, PinVerifier},
    extension_provisioning::TICKET_BYTES,
};
use delonix_meet_facade::{
    extension_access::{ExtensionAccess, GeneratedPin, MyExtension, MyExtensionAccess, SetPinReq},
    Caller,
};
use delonix_meet_store::telephony::{
    extension_access::PgExtensionAccess, extension_pin_check::PgPinCheck,
};

// ---------- Gerar, validar e guardar ----------

/// Um PIN novo: seis dígitos da aleatoriedade do SO (`crate::crypto`, regra 4
/// do ADR-0004 §5), sorteados de novo enquanto caírem numa das recusas.
fn generate_pin(extension: &str) -> String {
    loop {
        let bytes = crate::crypto::random_bytes(4);
        let random = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if let Some(pin) = rules::pin_candidate(random) {
            if rules::pin_refusal(&pin, extension).is_none() {
                return pin;
            }
        }
    }
}

pub(crate) struct Secrets;

impl ExtensionSecrets for Secrets {
    fn new_pin(&self, extension: &str) -> String {
        generate_pin(extension)
    }

    fn hash_pin(&self, pin: &str) -> Result<String, DomainError> {
        crate::auth::hash_password(pin).map_err(to_domain)
    }

    fn new_ticket(&self) -> TicketToken {
        let plain = crate::crypto::random_hex(TICKET_BYTES);
        let hash = crate::crypto::sha256_hex(&plain);
        TicketToken { plain, hash }
    }
}

pub(crate) type AccessService = ExtensionAccessService<PgExtensionAccess, Secrets, AuditTrail>;

pub(crate) fn service(state: &AppState) -> AccessService {
    AccessService {
        extensions: PgExtensionAccess {
            db: state.db.clone(),
        },
        secrets: Secrets,
        targets: crate::extension_provisioning::targets(&state.config),
        meeting_access_number: state.config.voice_meeting_access_number.clone(),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Só um membro activo da organização passa daqui (`org.member`).
pub(crate) async fn member(state: &AppState, org: Uuid, user: Uuid) -> Result<Caller, ApiError> {
    crate::org::require_member_pub(state, org, user).await?;
    Ok(Caller::verified(user, org))
}

/// Só um administrador da organização passa daqui (`org.administer`).
pub(crate) async fn admin(state: &AppState, org: Uuid, user: Uuid) -> Result<Caller, ApiError> {
    crate::org::require_admin_pub(state, org, user).await?;
    Ok(Caller::verified(user, org))
}

// ============================================================
//  A própria pessoa — o seu ramal e o seu PIN
// ============================================================

/// O ramal de quem pede nesta organização (qualquer membro activo).
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/my-extension", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização.")),
    responses(
        (status = 200, body = MyExtension, description = "O número e o ESTADO do PIN — nunca o valor."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody, description = "Não é membro activo, ou ainda não tem ramal (`ramais.no_extension`)."),
    )
)]
pub async fn my_extension(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<MyExtension>, ApiError> {
    let caller = member(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).mine(&caller).await?))
}

/// A pessoa escolhe o PIN do seu ramal. Substitui o anterior e levanta o
/// bloqueio: quem chegou aqui autenticou-se com a sessão.
#[utoipa::path(
    put, path = "/api/orgs/{org_id}/my-extension/pin", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização.")),
    request_body = SetPinReq,
    responses(
        (status = 204, description = "PIN guardado (só o hash)."),
        (status = 400, body = crate::openapi::ErrorBody, description = "`ramais.pin_format`, `ramais.pin_repeated`, `ramais.pin_sequence` ou `ramais.pin_contains_extension`."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn set_my_pin(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
    Json(req): Json<SetPinReq>,
) -> Result<StatusCode, ApiError> {
    let caller = member(&state, org_id, auth.user_id).await?;
    service(&state).set_my_pin(&caller, req).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Gera um PIN novo para o ramal de quem pede e mostra-o UMA vez (*custom
/// method*). É também como a pessoa obtém o primeiro PIN, e o caminho depois
/// de o administrador o ter limpo.
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/my-extension/regenerate-pin", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização.")),
    responses(
        (status = 200, body = GeneratedPin, description = "O PIN sai UMA vez; o anterior deixa de servir."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn regenerate_my_pin(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(org_id): Path<Uuid>,
) -> Result<Json<GeneratedPin>, ApiError> {
    let caller = member(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).regenerate_my_pin(&caller).await?))
}

// ============================================================
//  O administrador
// ============================================================

/// O administrador escolhe o PIN de um ramal da EMPRESA.
#[utoipa::path(
    put, path = "/api/orgs/{org_id}/extensions/{id}/pin", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização."), ("id" = Uuid, Path, description = "Ramal.")),
    request_body = SetPinReq,
    responses(
        (status = 204, description = "PIN guardado (só o hash)."),
        (status = 400, body = crate::openapi::ErrorBody, description = "`ramais.pin_format`, `ramais.pin_repeated`, `ramais.pin_sequence` ou `ramais.pin_contains_extension`."),
        (status = 409, body = crate::openapi::ErrorBody, description = "O ramal é de uma pessoa (`ramais.pin_belongs_to_member`)."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn set_extension_pin(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<SetPinReq>,
) -> Result<StatusCode, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    service(&state).set_pin(&caller, id, req).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Gera o PIN de um ramal da EMPRESA e mostra-o UMA vez ao administrador
/// (*custom method*).
#[utoipa::path(
    post, path = "/api/orgs/{org_id}/extensions/{id}/regenerate-pin", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização."), ("id" = Uuid, Path, description = "Ramal.")),
    responses(
        (status = 200, body = GeneratedPin, description = "O PIN sai UMA vez; o anterior deixa de servir."),
        (status = 409, body = crate::openapi::ErrorBody, description = "O ramal é de uma pessoa (`ramais.pin_belongs_to_member`): o administrador não vê o PIN dela."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn regenerate_extension_pin(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<GeneratedPin>, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    Ok(Json(service(&state).regenerate_pin(&caller, id).await?))
}

/// Limpa o PIN de um ramal (admin): fica «por definir» e o bloqueio é
/// levantado. Num ramal de pessoa é assim que o administrador FORÇA a
/// regeneração sem ver o PIN — a pessoa gera um novo na sua área. Idempotente.
#[utoipa::path(
    delete, path = "/api/orgs/{org_id}/extensions/{id}/pin", tag = "voice",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização."), ("id" = Uuid, Path, description = "Ramal.")),
    responses(
        (status = 204, description = "PIN limpo; a resposta não traz PIN nenhum."),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 403, body = crate::openapi::ErrorBody),
        (status = 404, body = crate::openapi::ErrorBody),
    )
)]
pub async fn clear_extension_pin(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((org_id, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let caller = admin(&state, org_id, auth.user_id).await?;
    service(&state).clear_pin(&caller, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ============================================================
//  Verificação — para o IVR (R276, endurecida na R279)
// ============================================================

/// De onde vem a chamada, segundo o FreeSWITCH: o número de quem liga
/// (`caller_id_number`) e o endereço do par SIP que a entregou
/// (`sip_network_ip` — atrás do Kamailio, o do Kamailio). Nenhum dos dois é
/// uma prova de identidade: o número de quem liga pode ser forjado na rede
/// telefónica. Servem para TRAVAR, não para autenticar.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CallOrigin {
    #[serde(default)]
    pub caller_number: String,
    #[serde(default)]
    pub network_ip: String,
}

impl From<&CallOrigin> for rules::CallOrigin {
    fn from(o: &CallOrigin) -> Self {
        rules::CallOrigin {
            caller_number: o.caller_number.clone(),
            network_ip: o.network_ip.clone(),
        }
    }
}

/// Um Argon2 contra um hash que não é de ninguém: os caminhos que não têm PIN
/// para verificar (ramal inexistente, PIN por definir, ramal BLOQUEADO)
/// custam o mesmo tempo que um PIN errado. A resposta ao IVR distingue-os; o
/// tempo deixa de o fazer — senão «bloqueado» respondia mais depressa que
/// «não existe», e dava para enumerar ramais pelo relógio.
///
/// A única recusa que NÃO queima é a da origem travada (`OriginLocked`): não
/// leu ramal nenhum, por isso o tempo dela não diz nada sobre ramais; e é o
/// ramo que tem de ser barato, porque é o que responde a quem está a abusar.
fn burn_like_a_verification(pin: &str) {
    static DUMMY: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| crate::auth::hash_password("590317").unwrap_or_default());
    let _ = crate::auth::verify_password(pin, &DUMMY);
}

pub(crate) struct People<'a>(&'a AppState);

#[async_trait::async_trait]
impl ExtensionPeople for People<'_> {
    /// A pertença decide-se em `org.rs` (regra 1, ADR-0004 §5).
    async fn is_active(&self, org: Uuid, member: Uuid) -> Result<bool, DomainError> {
        let role = crate::org::role_in_org(self.0, org, member).await;
        Ok(role.map_err(to_domain)?.is_some())
    }
}

pub(crate) struct Verifier;

impl PinVerifier for Verifier {
    fn matches(&self, pin: &str, hash: &str) -> bool {
        crate::auth::verify_password(pin, hash)
    }

    fn burn(&self, pin: &str) {
        burn_like_a_verification(pin);
    }
}

pub(crate) type PinChecks<'a> =
    PinCheckService<PgPinCheck, People<'a>, Verifier, CountedAuditTrail<'a>>;

pub(crate) fn pin_checks(state: &AppState) -> PinChecks<'_> {
    PinCheckService {
        pins: PgPinCheck {
            db: state.db.clone(),
        },
        people: People(state),
        verifier: Verifier,
        audit: CountedAuditTrail(state),
    }
}

#[derive(Deserialize)]
pub struct VerifyExtensionPinReq {
    /// Domínio SIP da organização (`<slug>.<VOICE_RAMAIS_DOMAIN_SUFFIX>`).
    pub domain: String,
    pub extension: String,
    pub pin: String,
    /// De onde vem a chamada. Obrigatório: é a chave do travão por origem.
    pub origin: CallOrigin,
    /// A sala de voz em que quem liga vai entrar (a do `validate`). Com ela, um
    /// acerto traz em `channel_vars` o bilhete que identifica a pessoa na
    /// ponte. Não escolhe a organização — essa é a do `domain` —; uma sala
    /// que não é ACTIVA nessa organização responde como um PIN errado.
    #[serde(default)]
    pub voice_room_id: Option<Uuid>,
}

/// Contrato com o IVR. Sempre `200`: um PIN errado é uma resposta, não uma
/// falha HTTP. **As razões são para o IVR e para os testes, não para quem
/// liga:** o Lua dá UMA só recusa, igual para todas.
#[derive(Serialize)]
pub struct VerifyExtensionPinResp {
    pub valid: bool,
    /// `invalid`, `locked`, `not_set` ou `origin_locked`. Ausente quando `valid`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extension_id: Option<Uuid>,
    /// A pessoa identificada. Ausente num ramal da empresa.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_id: Option<Uuid>,
    /// Nome com que a pessoa (ou o ramal da empresa) entra.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Variáveis de canal a juntar às do `room_bridge` antes do `bridge`:
    /// trazem o bilhete de identidade para a ponte. Só com `voice_room_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_vars: Option<std::collections::BTreeMap<String, String>>,
}

impl VerifyExtensionPinResp {
    fn refused(reason: &'static str, retry_after_secs: Option<i64>) -> Self {
        Self {
            valid: false,
            reason: Some(reason),
            retry_after_secs,
            extension_id: None,
            member_id: None,
            display_name: None,
            channel_vars: None,
        }
    }

    fn from_check(check: rules::PinCheck) -> Self {
        match check {
            rules::PinCheck::Valid {
                extension_id,
                member_id,
                display_name,
            } => Self {
                valid: true,
                reason: None,
                retry_after_secs: None,
                extension_id: Some(extension_id),
                member_id,
                display_name: Some(display_name),
                channel_vars: None,
            },
            rules::PinCheck::Invalid => Self::refused("invalid", None),
            rules::PinCheck::NotSet => Self::refused("not_set", None),
            rules::PinCheck::Locked { retry_after_secs } => {
                Self::refused("locked", Some(retry_after_secs))
            }
            rules::PinCheck::OriginLocked { retry_after_secs } => {
                Self::refused("origin_locked", Some(retry_after_secs))
            }
        }
    }
}

/// `POST /internal/v1/voice/ivr/verify-extension-pin` — no listener interno,
/// com o segredo de voz (`X-Voice-Secret`), como as outras rotas do IVR.
pub async fn ivr_verify_extension_pin(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<VerifyExtensionPinReq>,
) -> Result<Json<VerifyExtensionPinResp>, ApiError> {
    check_media_secret(&state, &headers)?;
    // Um domínio que não é de nenhuma organização responde como um PIN errado
    // — e uma sala que não é dessa organização também: sem organização, a
    // verificação cobra a falha à origem e não lê ramal nenhum.
    let mut org_id = crate::ramais::org_id_by_sip_domain(&state, req.domain.trim()).await;
    if let (Some(org), Some(room)) = (org_id, req.voice_room_id) {
        if crate::voice::voice_room_code_in_org(&state, org, room)
            .await
            .is_none()
        {
            org_id = None;
        }
    }
    let check = pin_checks(&state)
        .verify_from_call(
            org_id,
            req.extension.trim(),
            req.pin.trim(),
            &(&req.origin).into(),
        )
        .await?;
    // Identificado, e a caminho de uma sala: o bilhete para a ponte.
    let ticket_vars = match (&check, org_id, req.voice_room_id) {
        (
            rules::PinCheck::Valid {
                extension_id,
                member_id,
                display_name,
            },
            Some(org),
            Some(room),
        ) => {
            let who = crate::voice_caller::CallerIdentity {
                display_name: display_name.clone(),
                member_id: *member_id,
            };
            crate::voice::caller_ticket_vars_for_voice_room(&state, org, room, *extension_id, &who)
                .await
        }
        _ => None,
    };
    let mut resp = VerifyExtensionPinResp::from_check(check);
    resp.channel_vars = ticket_vars;
    Ok(Json(resp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o_pin_gerado_tem_seis_digitos_e_passa_as_recusas() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..500 {
            let pin = generate_pin("1234");
            assert_eq!(pin.len(), 6);
            assert!(pin.bytes().all(|b| b.is_ascii_digit()));
            assert_eq!(rules::pin_refusal(&pin, "1234"), None, "{pin}");
            seen.insert(pin);
        }
        // 500 sorteios em 10⁶: mais de um punhado de repetições é um gerador
        // partido, não azar.
        assert!(seen.len() > 490, "só {} PIN distintos em 500", seen.len());
    }
}
