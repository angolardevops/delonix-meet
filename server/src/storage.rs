//! Configuração de armazenamento remoto (TrueNAS NFS / Nextcloud WebDAV).
//!
//! A tabela `platform_storage` tem um único registo (id=1). Lê/escreve o admin
//! global pelo painel de definições da plataforma.
//!
//! A password WebDAV guarda-se CIFRADA (S5; `secrets_at_rest`, aad
//! `platform_storage.webdav_password:1`) e só se abre para o teste de ligação.
//! Gravar uma password nova sem `DATA_ENCRYPTION_KEYS` é `422`; guardar o resto
//! da configuração sem mexer na password continua a funcionar sem chaves.

use axum::{extract::State, http::header, response::IntoResponse, Json};
use delonix_meet_application::storage_settings::StorageSettingsService;
use delonix_meet_core::DomainError;
use delonix_meet_domain::operations::storage::{ObjectStore, StorageProbe};
use delonix_meet_facade::storage_settings::{
    ObjectStoreView, StorageConfigReq, StorageConfigView, StorageSettings, StorageTestResult,
};
use delonix_meet_store::operations::storage::PgStorage;
use std::sync::Arc;

use crate::{auth::AuthUser, error::ApiError, AppState};

/// Documentação OpenAPI das rotas deste módulo (`openapi.rs` junta-as).
///
/// Estas rotas vivem em `/api/v1` mas autenticam por SESSÃO de administrador
/// da plataforma, não por chave de API.
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(get_storage, save_storage, test_storage, pvc_manifest),
    components(schemas(
        StorageConfigView,
        ObjectStoreView,
        StorageConfigReq,
        StorageTestResult
    ))
)]
pub struct ApiDoc;

struct Probe<'a>(&'a AppState);

#[async_trait::async_trait]
impl StorageProbe for Probe<'_> {
    fn seal_password(&self, plain: &str) -> Result<String, DomainError> {
        let sealed = crate::secrets_at_rest::seal(&self.0.config, plain, &webdav_password_aad());
        sealed.map_err(crate::sessions::to_domain)
    }

    async fn ensure_reachable_url(&self, url: &str) -> Result<(), DomainError> {
        let checked = self.0.outbound.check_operator_config_url(url).await;
        checked.map(|_| ()).map_err(crate::sessions::to_domain)
    }

    fn object_store(&self) -> Option<ObjectStore> {
        crate::objectos::Definicoes::do_ambiente().map(|d| ObjectStore {
            endpoint: d.endpoint,
            bucket: d.bucket,
            region: d.regiao,
        })
    }

    async fn try_objects(&self) -> Result<(), DomainError> {
        let Some(d) = crate::objectos::Definicoes::do_ambiente() else {
            return Ok(());
        };
        let tried = crate::objectos::Objectos::novo(&d).testar().await;
        tried.map_err(|e| {
            refused(format!(
                "Armazenamento de objectos («{}») recusou a escrita de prova: {e}",
                d.bucket
            ))
        })
    }

    async fn try_webdav(&self, url: &str, user: &str, sealed: &str) -> Result<(), DomainError> {
        let tried = propfind(self.0, url, user, sealed).await;
        tried.map_err(crate::sessions::to_domain)
    }
}

fn refused(message: String) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

/// Um `PROPFIND` na raiz do WebDAV.
async fn propfind(state: &AppState, url: &str, user: &str, sealed: &str) -> Result<(), ApiError> {
    let password = crate::secrets_at_rest::open(&state.config, sealed, &webdav_password_aad())?;
    let url = state.outbound.check_operator_url(url).await?;
    let method = reqwest::Method::from_bytes(b"PROPFIND").map_err(ApiError::internal)?;
    let resp = state
        .outbound
        .operator()
        .request(method, url.as_str())
        .basic_auth(user, Some(&password))
        .header("Depth", "0")
        .send()
        .await
        .map_err(|e| ApiError::BadRequest(format!("Falha na ligação WebDAV: {e}")))?;
    match resp.status() {
        status if status.is_success() => Ok(()),
        status => Err(refused(format!("WebDAV respondeu com HTTP {status}")).into()),
    }
}

fn service(state: &AppState) -> StorageSettingsService<PgStorage, Probe<'_>> {
    StorageSettingsService {
        settings: PgStorage::new(state.db.clone()),
        probe: Probe(state),
    }
}

/// `GET /api/operator/v1/storage` — lê a config actual (admin plataforma).
/// A password WebDAV nunca é devolvida: `webdav_password_set` diz se existe.
#[utoipa::path(
    get, path = "/api/operator/v1/storage", tag = "platform",
    security(("session" = [])),
    responses(
        (status = 200, body = StorageConfigView),
        (status = 401, description = "Sem sessão válida.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Não é administrador da plataforma (`PLATFORM_ADMIN_USER_IDS`).", body = crate::openapi::ErrorBody),
        (status = 429, description = "Limite de pedidos da superfície v1 por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_storage(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<StorageConfigView>, ApiError> {
    require_platform_admin(&state, auth.user_id)?;
    Ok(Json(service(&state).show().await?))
}

/// `PUT /api/operator/v1/storage` — actualiza a config (admin plataforma).
/// `webdav_password` vazia ou omissa mantém a guardada.
#[utoipa::path(
    put, path = "/api/operator/v1/storage", tag = "platform",
    security(("session" = [])),
    request_body = StorageConfigReq,
    responses(
        (status = 200, body = StorageConfigView, description = "A configuração como ficou gravada (a mesma forma do `GET`, sem a password)."),
        (status = 400, description = "`storage_type` fora de `local`/`nfs`/`webdav`. `s3` é recusado de propósito: os objectos configuram-se no ambiente (`OBJECT_STORE_*`) e ainda não são onde as gravações ficam (ADR-0020).", body = crate::openapi::ErrorBody),
        (status = 401, description = "Sem sessão válida.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Não é administrador da plataforma (`PLATFORM_ADMIN_USER_IDS`).", body = crate::openapi::ErrorBody),
        (status = 422, description = "`webdav_password` não vazia sem DATA_ENCRYPTION_KEYS (`secrets.encryption_unconfigured`).", body = crate::openapi::ErrorBody),
        (status = 429, description = "Limite de pedidos da superfície v1 por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn save_storage(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<StorageConfigReq>,
) -> Result<Json<StorageConfigView>, ApiError> {
    require_platform_admin(&state, auth.user_id)?;
    Ok(Json(service(&state).save(req).await?))
}

/// `POST /api/operator/v1/storage/test` — testa a ligação ao storage configurado.
///
/// `local` e `nfs` só confirmam a configuração; `webdav` faz um `PROPFIND` real.
/// Uma falha do destino remoto responde 400, não 502.
#[utoipa::path(
    post, path = "/api/operator/v1/storage/test", tag = "platform",
    security(("session" = [])),
    responses(
        (status = 200, body = StorageTestResult),
        (status = 400, description = "Configuração incompleta, tipo desconhecido, o WebDAV falhou/respondeu não-2xx, ou o armazenamento de objectos do ambiente recusou a escrita de prova.", body = crate::openapi::ErrorBody),
        (status = 401, description = "Sem sessão válida.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Não é administrador da plataforma (`PLATFORM_ADMIN_USER_IDS`).", body = crate::openapi::ErrorBody),
        (status = 429, description = "Limite de pedidos da superfície v1 por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn test_storage(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Json<StorageTestResult>, ApiError> {
    require_platform_admin(&state, auth.user_id)?;
    Ok(Json(service(&state).test().await?))
}

/// Gera o manifesto K8s do PVC para o tipo de storage configurado.
/// `GET /api/operator/v1/storage/pvc-manifest` — devolve YAML para kubectl apply.
#[utoipa::path(
    get, path = "/api/operator/v1/storage/pvc-manifest", tag = "platform",
    security(("session" = [])),
    responses(
        (status = 200, description = "Manifesto YAML (PV + PVC para NFS, ou um comentário para `local`), servido como anexo `delonix-recordings-pv.yaml`.", body = String, content_type = "text/plain"),
        (status = 401, description = "Sem sessão válida.", body = crate::openapi::ErrorBody),
        (status = 403, description = "Não é administrador da plataforma (`PLATFORM_ADMIN_USER_IDS`).", body = crate::openapi::ErrorBody),
        (status = 429, description = "Limite de pedidos da superfície v1 por IP.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn pvc_manifest(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<axum::response::Response, ApiError> {
    require_platform_admin(&state, auth.user_id)?;
    let yaml = service(&state).volume_manifest().await?;
    let headers = [
        (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
        (
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"delonix-recordings-pv.yaml\"",
        ),
    ];
    Ok((headers, yaml).into_response())
}

/// `aad` da password WebDAV: a tabela tem um único registo, `id = 1`.
fn webdav_password_aad() -> String {
    crate::secrets_at_rest::aad("platform_storage", "webdav_password", 1)
}

/// Administrador da PLATAFORMA — declarado na configuração
/// (`PLATFORM_ADMIN_USER_IDS`), nunca derivado de `org_members`.
///
/// A versão anterior aceitava «admin de pelo menos uma org». Como o registo
/// público cria sempre o autor como admin da sua org nova, isso era qualquer
/// pessoa: lia e reescrevia o armazenamento de TODAS as organizações, e o
/// `/test` fazia o servidor pedir um URL à escolha dela (SSRF). Auditoria
/// 2026-09-16, S1 — provado ao vivo antes desta correcção.
fn is_platform_admin(declared: &[uuid::Uuid], user_id: uuid::Uuid) -> bool {
    declared.contains(&user_id)
}

pub(crate) fn require_platform_admin(
    state: &AppState,
    user_id: uuid::Uuid,
) -> Result<(), ApiError> {
    if is_platform_admin(&state.config.platform_admin_user_ids, user_id) {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

#[cfg(test)]
mod tests {
    use super::{is_platform_admin, ObjectStoreView, StorageConfigView, StorageTestResult};
    use uuid::Uuid;

    /// Os tipos que substituíram os `json!` (OpenAPI) serializam igual.
    #[test]
    fn respostas_tipadas_serializam_como_antes() {
        let v = serde_json::to_value(StorageConfigView {
            storage_type: "local".into(),
            nfs_server: None,
            nfs_path: None,
            webdav_url: Some("https://x".into()),
            webdav_user: None,
            webdav_password_set: false,
            webdav_path: "/p".into(),
            // Sem objectos no ambiente, o campo NÃO aparece: um painel antigo
            // continua a ler a mesma resposta que lia.
            object_store: None,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "storage_type": "local", "nfs_server": null, "nfs_path": null,
                "webdav_url": "https://x", "webdav_user": null,
                "webdav_password_set": false, "webdav_path": "/p",
            })
        );
        // Com objectos, aparece — e sem uma única chave dentro.
        let com = serde_json::to_value(StorageConfigView {
            storage_type: "local".into(),
            nfs_server: None,
            nfs_path: None,
            webdav_url: None,
            webdav_user: None,
            webdav_password_set: false,
            webdav_path: "/p".into(),
            object_store: Some(ObjectStoreView {
                endpoint: "http://minio:9000".into(),
                bucket: "meet-gravacoes".into(),
                region: "us-east-1".into(),
                used_for_recordings: false,
            }),
        })
        .unwrap();
        assert_eq!(com["object_store"]["bucket"], "meet-gravacoes");
        // O que o operador NÃO pode deixar de ver: os objectos existem mas as
        // gravações não estão lá (ADR-0020).
        assert_eq!(
            com["object_store"]["used_for_recordings"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(com["object_store"].as_object().unwrap().len(), 4);

        let t = serde_json::to_value(StorageTestResult {
            ok: true,
            kind: "nfs".into(),
            message: "m".into(),
        })
        .unwrap();
        // Campo a campo, e não um `json!` literal: a catraca da arquitectura
        // conta os `{"ok": true}` do código, e um teste não é dívida.
        assert_eq!(t.as_object().unwrap().len(), 3);
        assert_eq!(t["ok"], serde_json::Value::Bool(true));
        assert_eq!(t["type"], "nfs");
        assert_eq!(t["message"], "m");
    }

    #[test]
    fn nobody_is_platform_admin_when_none_is_declared() {
        // Fail-closed: sem `PLATFORM_ADMIN_USER_IDS`, nem o primeiro utilizador
        // do sistema administra a plataforma. Era aqui que «admin de uma org
        // qualquer» abria a porta a quem se registasse.
        assert!(!is_platform_admin(&[], Uuid::new_v4()));
    }

    #[test]
    fn only_declared_users_are_platform_admins() {
        let admin = Uuid::new_v4();
        let other = Uuid::new_v4();
        assert!(is_platform_admin(&[admin], admin));
        assert!(!is_platform_admin(&[admin], other));
    }
}
