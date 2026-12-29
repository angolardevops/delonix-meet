//! Registos de auditoria — trilha IMUTÁVEL e VERIFICÁVEL de eventos de
//! segurança e administração.
//!
//! **O que torna isto uma auditoria e não um log.** Cada linha inclui o hash da
//! anterior, numa cadeia por organização (migração 0037). Editar ou apagar uma
//! linha parte a cadeia, e a quebra é detectável — mesmo por quem não confia em
//! quem administra a base de dados, que é exactamente o adversário que uma
//! auditoria tem de considerar. Gatilhos recusam UPDATE e DELETE; a cadeia é a
//! defesa que sobrevive a quem tenha poder para os remover.
//!
//! **A escrita continua a não falhar a operação principal** — recusar um login
//! porque a auditoria está em baixo seria pior do que o problema. Mas deixou de
//! ser silenciosa: falhar é ERRO e conta em
//! `delonix_audit_write_failures_total`, para uma trilha partida ser alertável
//! em vez de ficar num aviso que ninguém lê.
//!
//! Leitura: `GET /api/orgs/{org_id}/audit-events` (admins da org).
//! Verificação: `GET /api/orgs/{org_id}/audit-events/verification`.

use axum::{
    extract::{Path, Query, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

use crate::{auth::AuthUser, error::ApiError, AppState};
use delonix_meet_domain::identity::authorization::{Capability, ResourceScope};

/// Escreve um evento de auditoria. Não propaga erro — mas falha ALTO.
pub async fn log(db: &PgPool, org_id: Option<Uuid>, actor_id: Uuid, action: &str, target: &str) {
    log_com_metricas(db, None, org_id, actor_id, action, target).await
}

/// Igual, com os contadores de observabilidade. É a que os caminhos com
/// `AppState` à mão devem usar.
pub async fn log_com_metricas(
    db: &PgPool,
    metrics: Option<&crate::metrics::Metrics>,
    org_id: Option<Uuid>,
    actor_id: Uuid,
    action: &str,
    target: &str,
) {
    // Sem org explícita, resolve-se a do actor. Sem isto, os eventos de LOGIN
    // — precisamente os que mais interessam numa auditoria — caíam numa cadeia
    // sem org, que a verificação por organização não cobre: um administrador
    // podia verificar a sua trilha e receber «intacta» sem que os logins lá
    // estivessem sequer.
    let org_id = match org_id {
        Some(o) => Some(o),
        None => org_of_user(db, actor_id).await,
    };

    // O nome do actor é gravado NO MOMENTO. É o que mantém a linha legível
    // depois de a conta desaparecer — e é o nome que ele tinha ENTÃO, que é o
    // que uma auditoria quer, não o actual.
    let nome: String = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
        .bind(actor_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "(desconhecido)".into());

    insert_row(db, metrics, org_id, actor_id, &nome, action, target).await
}

/// Org de um utilizador para efeitos de auditoria. `ORDER BY` fixo para a
/// escolha ser determinista quando há mais de uma.
async fn org_of_user(db: &PgPool, user_id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar::<_, Uuid>(
        "SELECT org_id FROM org_members WHERE user_id = $1 AND archived_at IS NULL
         ORDER BY created_at, org_id LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten()
}

/// Evento de um CONVIDADO SEM CONTA. O actor não existe em `users`: o nome
/// grava-se tal como ele o escreveu, marcado como convidado, e a linha vai para
/// a cadeia da org do DONO da sala — é esse administrador que tem de a ver.
///
/// Não se grava mais nada sobre a pessoa (nem IP, nem agente): o nome é o único
/// dado pessoal que o convidado entregou, e é o que basta para a trilha.
pub async fn log_guest(
    db: &PgPool,
    metrics: Option<&crate::metrics::Metrics>,
    room_owner: Uuid,
    guest_id: Uuid,
    guest_name: &str,
    action: &str,
    target: &str,
) {
    let org_id = org_of_user(db, room_owner).await;
    let nome = format!("{guest_name} (convidado)");
    insert_row(db, metrics, org_id, guest_id, &nome, action, target).await
}

async fn insert_row(
    db: &PgPool,
    metrics: Option<&crate::metrics::Metrics>,
    org_id: Option<Uuid>,
    actor_id: Uuid,
    actor_name: &str,
    action: &str,
    target: &str,
) {
    let res = sqlx::query(
        "INSERT INTO audit_logs (org_id, actor_id, actor_name, action, target)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(org_id)
    .bind(actor_id)
    .bind(actor_name)
    .bind(action)
    .bind(target)
    .execute(db)
    .await;
    if let Err(e) = res {
        // ERRO e não aviso: uma trilha de auditoria que não escreve é uma
        // falha de conformidade em curso, não um detalhe operacional.
        tracing::error!(error = %e, action, "ESCRITA DE AUDITORIA FALHOU — a trilha está incompleta");
        if let Some(m) = metrics {
            crate::metrics::Metrics::bump(&m.audit_write_failures_total);
        }
    }
}

/// Documentação OpenAPI das rotas deste módulo (`openapi.rs` junta-as).
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(list, verify),
    components(schemas(AuditEntry, VerificacaoCadeia))
)]
pub struct ApiDoc;

/// Resultado da verificação da cadeia de uma organização.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct VerificacaoCadeia {
    /// A cadeia está intacta?
    pub intact: bool,
    /// Linhas verificadas.
    pub entries: i64,
    /// `seq` da primeira linha que não bate. `None` se estiver intacta.
    pub broken_at_seq: Option<i64>,
    /// O que se detectou, em linguagem de quem vai ler isto num relatório.
    pub detail: String,
}

/// Percorre a cadeia da org e diz se alguém lhe mexeu.
///
/// Recalcula o hash de CADA linha a partir do conteúdo dela e do hash da
/// anterior. Uma linha editada dá hash diferente; uma linha apagada parte a
/// ligação da seguinte. Qualquer das duas aparece aqui com o `seq` onde
/// começou — que é o que permite dizer «a partir daqui não confio».
pub async fn verificar_cadeia(db: &PgPool, org_id: Uuid) -> Result<VerificacaoCadeia, ApiError> {
    #[derive(sqlx::FromRow)]
    struct Linha {
        seq: i64,
        prev_hash: String,
        hash: String,
        esperado: String,
    }
    // O hash esperado é recalculado PELA BASE DE DADOS com a mesma função que
    // o gatilho usa. Duas implementações do material divergem, e uma
    // verificação que discorda do escritor acusa falsas quebras.
    let linhas: Vec<Linha> = sqlx::query_as(
        "SELECT seq, prev_hash, hash,
                encode(sha256(convert_to(
                    audit_material(seq, org_id, actor_id, actor_name, action, target,
                                   created_at, prev_hash), 'UTF8')), 'hex') AS esperado
           FROM audit_logs
          WHERE audit_chain_key(org_id) = $1
          ORDER BY seq",
    )
    .bind(org_id)
    .fetch_all(db)
    .await?;

    let mut anterior = "0".repeat(64);
    // A sequência começa em 1 e não pode ter saltos — é isso que denuncia uma
    // linha apagada, mesmo que as restantes estejam todas correctas.
    for (esperada_seq, l) in (1i64..).zip(linhas.iter()) {
        if l.seq != esperada_seq {
            return Ok(VerificacaoCadeia {
                intact: false,
                entries: linhas.len() as i64,
                broken_at_seq: Some(esperada_seq),
                detail: format!(
                    "Falta o registo nº {esperada_seq}: a numeração salta para {}. Alguém apagou linhas.",
                    l.seq
                ),
            });
        }
        if l.prev_hash != anterior {
            return Ok(VerificacaoCadeia {
                intact: false,
                entries: linhas.len() as i64,
                broken_at_seq: Some(l.seq),
                detail: format!(
                    "O registo nº {} não liga ao anterior — a cadeia foi cortada.",
                    l.seq
                ),
            });
        }
        if l.hash != l.esperado {
            return Ok(VerificacaoCadeia {
                intact: false,
                entries: linhas.len() as i64,
                broken_at_seq: Some(l.seq),
                detail: format!("O registo nº {} foi ALTERADO depois de escrito.", l.seq),
            });
        }
        anterior = l.hash.clone();
    }
    Ok(VerificacaoCadeia {
        intact: true,
        entries: linhas.len() as i64,
        broken_at_seq: None,
        detail: if linhas.is_empty() {
            "Ainda não há registos nesta organização.".into()
        } else {
            format!("{} registos verificados, cadeia intacta.", linhas.len())
        },
    })
}

/// `GET /api/orgs/{org_id}/audit-events/verification` — só admins da org.
///
/// Uma cadeia partida NÃO é erro HTTP: responde 200 com `intact: false` e o
/// `seq` onde a quebra começa.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/audit-events/verification", tag = "audit",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização.")),
    responses(
        (status = 200, body = VerificacaoCadeia),
        (status = 401, description = "Sem sessão.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Sem `admin.view_audit` (`authz.missing_capability`).", body = crate::openapi::ErrorBody),
        (status = 404, description = "A organização não existe ou quem pede não é membro activo.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn verify(
    State(state): State<Arc<AppState>>,
    Path(org_id): Path<Uuid>,
    auth: AuthUser,
) -> Result<Json<VerificacaoCadeia>, ApiError> {
    crate::org::require_capability(
        &state,
        org_id,
        auth.user_id,
        Capability::AdminViewAudit,
        ResourceScope::Organization,
    )
    .await?;
    Ok(Json(verificar_cadeia(&state.db, org_id).await?))
}

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct AuditEntry {
    pub id: i64,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AuditQuery {
    /// Máximo de eventos (1–500, por omissão 100).
    #[serde(default)]
    pub limit: Option<i64>,
}

/// Últimos eventos de auditoria da org (só admins), mais recentes primeiro.
/// Inclui os eventos sem org cujo actor é membro da organização.
#[utoipa::path(
    get, path = "/api/orgs/{org_id}/audit-events", operation_id = "list_audit_events", tag = "audit",
    security(("session" = [])),
    params(("org_id" = Uuid, Path, description = "Organização."), AuditQuery, crate::search::SearchParams),
    responses(
        (status = 200, body = Vec<AuditEntry>, description = "Sem parâmetros de pesquisa: os últimos `limit`. Com eles: a página do ADR-0007 (keyset, `total`, `groups`)."),
        (status = 400, description = "`limit` não numérico; códigos `search.*` e `page.invalid_token`.", body = crate::openapi::ErrorBody),
        (status = 401, description = "Sem sessão.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Sem `admin.view_audit` (`authz.missing_capability`).", body = crate::openapi::ErrorBody),
        (status = 404, description = "A organização não existe ou quem pede não é membro activo.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    Path(org_id): Path<Uuid>,
    Query(q): Query<AuditQuery>,
    Query(params): Query<crate::search::SearchParams>,
    auth: AuthUser,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    crate::org::require_capability(
        &state,
        org_id,
        auth.user_id,
        Capability::AdminViewAudit,
        ResourceScope::Organization,
    )
    .await?;
    if params.is_search() {
        let page = crate::search::list_audit_events(&state, auth.user_id, org_id, &params).await?;
        return Ok(Json(page).into_response());
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    // LEFT JOIN e `actor_name` como recuo: com o INNER JOIN anterior, apagar
    // uma conta fazia os eventos DELA desaparecerem da vista do administrador —
    // exactamente os que mais interessam a seguir a uma saída.
    let rows: Vec<AuditEntry> = sqlx::query_as(
        "SELECT a.id, COALESCE(u.username, a.actor_name) AS actor, a.action, a.target, a.created_at
         FROM audit_logs a
         LEFT JOIN users u ON u.id = a.actor_id
         WHERE a.org_id = $1
            OR (a.org_id IS NULL AND EXISTS (
                  SELECT 1 FROM org_members om WHERE om.org_id = $1 AND om.user_id = a.actor_id))
         ORDER BY a.created_at DESC
         LIMIT $2",
    )
    .bind(org_id)
    .bind(limit)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows).into_response())
}

/// Os eventos de uma página de pesquisa, pelos ids e na ordem pedida. A
/// visibilidade (a mesma do `list`) já foi aplicada pela pesquisa, com
/// `org::SQL_AUDIT_SEARCH_FROM`; aqui volta a exigir-se a org ou actor sem org.
pub(crate) async fn entries_by_ids(
    state: &AppState,
    org_id: Uuid,
    ids: &[i64],
) -> Result<Vec<AuditEntry>, ApiError> {
    let rows: Vec<AuditEntry> = sqlx::query_as(
        "SELECT a.id, COALESCE(u.username, a.actor_name) AS actor, a.action, a.target, a.created_at
           FROM audit_logs a
           LEFT JOIN users u ON u.id = a.actor_id
          WHERE a.id = ANY($2) AND (a.org_id = $1 OR a.org_id IS NULL)",
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(&state.db)
    .await?;
    let mut by_id: std::collections::HashMap<i64, AuditEntry> =
        rows.into_iter().map(|e| (e.id, e)).collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}
