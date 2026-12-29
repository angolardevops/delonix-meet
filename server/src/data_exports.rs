//! «Os meus dados» — exportação pessoal assíncrona. As regras (limite,
//! validade, link assinado) estão em `delonix_meet_domain::identity::data_export`.
//!
//! Contrato (BFF, sessão, sempre a própria conta):
//! - `POST /api/users/me/data-exports`                              pede → `202` + `Location` + o pedido (`queued`)
//! - `GET  /api/users/me/data-exports`                              os meus pedidos, mais recentes primeiro
//! - `GET  /api/users/me/data-exports/{export_id}`                  um pedido (estado, tamanho, validade)
//! - `POST /api/users/me/data-exports/{export_id}/download-link`    método personalizado: link temporário (15 min)
//! - `GET  /api/users/me/data-exports/{export_id}/content?exp&sig`  o ZIP, SEM sessão: a credencial é a assinatura
//!
//! **O que o ZIP leva** (tudo da própria pessoa, e só dela):
//! - `profile.json` — o perfil (como `GET /api/users/me/profile`);
//! - `preferences.json` — entrada nas sessões, notificações, guia;
//! - `recordings.json` — as gravações que CARREGOU, como links para
//!   `/api/recordings/{id}/content` (os bytes não vão: são o grosso da conta e a
//!   descarga continua sujeita às regras de acesso de sempre);
//! - `transcripts/<recording_id>.txt` — as transcrições dessas gravações;
//! - `activity.json` — o registo de auditoria em que a pessoa é o ACTOR. O
//!   `target` só vai nas acções sobre a própria conta (`auth.*`, `session.*`,
//!   `profile.*`, `security.*`, `personal_room.*`): nas outras (p.ex.
//!   `member.added`) o alvo é outra pessoa, e sai `target_redacted: true`;
//! - `storage_usage.json` — o uso de armazenamento (G3, `usage.rs`).
//!
//! **Limite honesto:** uma transcrição de uma reunião contém a fala de outras
//! pessoas. Vai, porque a gravação é da pessoa que a carregou e o ecrã promete
//! «gravações e transcrições»; fica escrito aqui e no relatório.
//!
//! **Trabalho:** uma tarefa reivindica um pedido `queued` com `FOR UPDATE SKIP
//! LOCKED` (várias réplicas não fazem o mesmo), escreve `<id>.zip.part` e muda o
//! nome no fim. Um `running` abandonado (processo morto) volta à fila ao fim de
//! `LEASE_SECS`. O ficheiro apaga-se ao fim de `FILE_TTL_HOURS` e o pedido fica
//! `expired`. O ficheiro está no disco do nó (`DATA_EXPORTS_DIR`), como as
//! gravações: com várias réplicas, o directório tem de ser partilhado.

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use delonix_meet_application::data_export::{DataExportService, ExportWorker};
use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::identity::data_export::{
    not_found, AccountSnapshot, AccountSource, ExportFiles, ExportWaker, KEY_PURPOSE,
};
use delonix_meet_facade::data_export::{
    DataExport, DataExportPage, DataExports, DownloadLink, ListQuery,
};
use delonix_meet_store::identity::data_export::PgDataExports;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    auth::AuthUser, error::ApiError, seiva_ports::AuditTrail, sessions::to_domain, AppState,
};

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ContentQuery {
    pub exp: Option<String>,
    pub sig: Option<String>,
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(create, list, get_one, download_link, content),
    components(schemas(DataExport, DataExportPage, DownloadLink))
)]
pub struct ApiDoc;

/// Os ficheiros, no disco do nó.
struct Disk(PathBuf);

impl Disk {
    fn path(&self, id: Uuid) -> PathBuf {
        self.0.join(format!("{id}.zip"))
    }
}

/// Fica `.part` até estar inteiro.
fn write_zip(path: &std::path::Path, files: Vec<(String, Vec<u8>)>) -> anyhow::Result<i64> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let part = path.with_extension("zip.part");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&part)?);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .unix_permissions(0o600);
    for (name, bytes) in files {
        zip.start_file(name, opts)?;
        zip.write_all(&bytes)?;
    }
    zip.finish()?;
    std::fs::rename(&part, path)?;
    Ok(i64::try_from(std::fs::metadata(path)?.len())?)
}

#[async_trait::async_trait]
impl ExportFiles for Disk {
    async fn write(&self, id: Uuid, files: Vec<(String, Vec<u8>)>) -> Result<i64, DomainError> {
        let path = self.path(id);
        tokio::task::spawn_blocking(move || write_zip(&path, files))
            .await
            .map_err(DomainError::internal)?
            .map_err(DomainError::internal)
    }

    // Em memória: o ZIP não leva os bytes das gravações, fica em kilobytes ou
    // poucos megabytes.
    async fn read(&self, id: Uuid) -> Option<Vec<u8>> {
        tokio::fs::read(self.path(id)).await.ok()
    }

    async fn drop_partial(&self, id: Uuid) {
        let _ = tokio::fs::remove_file(self.path(id).with_extension("zip.part")).await;
    }

    async fn remove(&self, id: Uuid) {
        let _ = tokio::fs::remove_file(self.path(id)).await;
    }
}

struct Account<'a>(&'a AppState);

fn to_json(value: impl Serialize) -> Result<serde_json::Value, DomainError> {
    serde_json::to_value(value).map_err(DomainError::internal)
}

#[async_trait::async_trait]
impl AccountSource for Account<'_> {
    async fn snapshot(&self, user_id: Uuid) -> Result<AccountSnapshot, DomainError> {
        use crate::account;
        let state = self.0;
        let profile = account::build_profile(state, user_id).await;
        let join = account::load_join_preferences(&state.db, user_id).await;
        let join = join.map_err(DomainError::internal)?;
        let notifications = account::load_notification_preferences(state, user_id).await;
        let tour = account::load_tour(&state.db, user_id).await;
        let usage = crate::usage::user_storage_usage(state, user_id).await;
        Ok(AccountSnapshot {
            profile: to_json(profile.map_err(to_domain)?)?,
            preferences: serde_json::json!({
                "join": account::JoinPreferencesBody::from(join),
                "notifications": notifications.map_err(to_domain)?,
                "tour": tour.map_err(to_domain)?,
            }),
            usage: to_json(usage.map_err(to_domain)?)?,
        })
    }
}

struct Waker(Arc<AppState>);

impl ExportWaker for Waker {
    fn wake(&self) {
        let state = self.0.clone();
        tokio::spawn(async move { run_queue(&state).await });
    }
}

fn service(state: &Arc<AppState>) -> DataExportService<PgDataExports, Disk, Waker, AuditTrail> {
    DataExportService {
        exports: PgDataExports::new(state.db.clone()),
        files: Disk(state.config.data_exports_dir.clone()),
        waker: Waker(state.clone()),
        audit: AuditTrail::new(state.db.clone()),
        signing_key: crypto::derive_key(&state.config.jwt_secret, KEY_PURPOSE),
    }
}

fn worker(state: &AppState) -> ExportWorker<PgDataExports, Account<'_>, Disk, AuditTrail> {
    ExportWorker {
        queue: PgDataExports::new(state.db.clone()),
        account: Account(state),
        files: Disk(state.config.data_exports_dir.clone()),
        audit: AuditTrail::new(state.db.clone()),
    }
}

/// Trata a fila até não haver mais pedidos. Público para os testes.
pub async fn run_queue(state: &Arc<AppState>) {
    if let Err(e) = worker(state).run().await {
        tracing::warn!(error = %e.message, "a fila das exportações parou");
    }
}

/// Apaga os ficheiros vencidos e marca os pedidos `expired`. Devolve quantos.
pub async fn sweep_expired(state: &AppState) -> Result<usize, DomainError> {
    worker(state).sweep_expired().await
}

/// Pede uma exportação dos meus dados. Uma de cada vez e no máximo 3 por 24 h.
#[utoipa::path(
    post, path = "/api/users/me/data-exports", operation_id = "create_data_export", tag = "account",
    security(("session" = [])),
    responses(
        (status = 202, body = DataExport, headers(("Location" = String))),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 409, description = "Já há uma em curso (`data_export.already_running`).", body = crate::openapi::ErrorBody),
        (status = 429, description = "Três nas últimas 24 h (`data_export.rate_limited`).", body = crate::openapi::ErrorBody),
    )
)]
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> Result<Response, ApiError> {
    let service = service(&state);
    let export = service.create(auth.user_id).await?;
    let location = format!("/api/users/me/data-exports/{}", export.id);
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, location)],
        Json(export),
    )
        .into_response())
}

/// Os meus pedidos de exportação, mais recentes primeiro.
#[utoipa::path(
    get, path = "/api/users/me/data-exports", operation_id = "list_data_exports", tag = "account",
    security(("session" = [])),
    params(ListQuery),
    responses(
        (status = 200, body = DataExportPage),
        (status = 400, description = "page_token inválido", body = crate::openapi::ErrorBody),
        (status = 401, body = crate::openapi::ErrorBody),
    )
)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<ListQuery>,
) -> Result<Json<DataExportPage>, ApiError> {
    let service = service(&state);
    Ok(Json(service.list(auth.user_id, q).await?))
}

/// Um pedido meu.
#[utoipa::path(
    get, path = "/api/users/me/data-exports/{export_id}", operation_id = "get_data_export", tag = "account",
    security(("session" = [])),
    params(("export_id" = Uuid, Path)),
    responses(
        (status = 200, body = DataExport),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, description = "Não existe ou é de outra pessoa (`data_export.not_found`).", body = crate::openapi::ErrorBody),
    )
)]
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(export_id): Path<Uuid>,
) -> Result<Json<DataExport>, ApiError> {
    let service = service(&state);
    Ok(Json(service.one(auth.user_id, export_id).await?))
}

/// Método personalizado: link temporário (15 min) para descarregar o ZIP.
#[utoipa::path(
    post, path = "/api/users/me/data-exports/{export_id}/download-link", tag = "account",
    security(("session" = [])),
    params(("export_id" = Uuid, Path)),
    responses(
        (status = 200, body = DownloadLink),
        (status = 401, body = crate::openapi::ErrorBody),
        (status = 404, description = "`data_export.not_found`.", body = crate::openapi::ErrorBody),
        (status = 409, description = "Ainda não está pronta, falhou ou expirou (`data_export.not_ready`).", body = crate::openapi::ErrorBody),
    )
)]
pub async fn download_link(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(export_id): Path<Uuid>,
) -> Result<Json<DownloadLink>, ApiError> {
    let service = service(&state);
    Ok(Json(service.download_link(auth.user_id, export_id).await?))
}

/// O ZIP. Sem sessão: vale a assinatura. Assinatura errada, prazo expirado,
/// ficheiro apagado ou inexistente dão todos `404`.
#[utoipa::path(
    get, path = "/api/users/me/data-exports/{export_id}/content", operation_id = "download_data_export", tag = "account",
    security(()),
    params(("export_id" = Uuid, Path), ContentQuery),
    responses(
        (status = 200, description = "`application/zip`."),
        (status = 404, description = "`data_export.not_found`.", body = crate::openapi::ErrorBody),
    )
)]
pub async fn content(
    State(state): State<Arc<AppState>>,
    Path(export_id): Path<String>,
    Query(q): Query<ContentQuery>,
) -> Result<Response, ApiError> {
    let id = Uuid::parse_str(&export_id).map_err(|_| not_found())?;
    let (Some(exp), Some(sig)) = (q.exp, q.sig) else {
        return Err(not_found().into());
    };
    let service = service(&state);
    let bytes = service.content(id, &exp, &sig).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"delonix-meet-dados-{id}.zip\""),
            ),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
            (header::REFERRER_POLICY, "no-referrer".to_string()),
        ],
        Body::from(bytes),
    )
        .into_response())
}
