//! Contrato da configuração do armazenamento, do operador da plataforma.

use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};

/// Leitura da configuração de armazenamento, com a password WebDAV substituída
/// por `webdav_password_set`.
#[derive(Serialize, utoipa::ToSchema)]
pub struct StorageConfigView {
    /// `local` | `nfs` | `webdav` (`local` quando nunca foi configurado).
    pub storage_type: String,
    pub nfs_server: Option<String>,
    pub nfs_path: Option<String>,
    pub webdav_url: Option<String>,
    pub webdav_user: Option<String>,
    /// Há password WebDAV guardada? (a password nunca é devolvida).
    pub webdav_password_set: bool,
    pub webdav_path: String,
    /// Armazenamento de objectos visto pelo AMBIENTE do servidor, quando existe.
    /// Não é um `storage_type`: ver `ObjectStoreView`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_store: Option<ObjectStoreView>,
}

/// O armazenamento de objectos, como o operador o pode ver: endereço e bucket,
/// **nunca** as chaves. Vem do ambiente (Secret do cluster), não da tabela.
#[derive(Serialize, utoipa::ToSchema)]
pub struct ObjectStoreView {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    /// Hoje é sempre `false`: as gravações continuam a ser escritas em disco e
    /// servidas de lá. O ADR-0020 diz porquê — ligar o gravador sem um MinIO
    /// real onde medir deixaria o produto num estado que ninguém exercitou.
    pub used_for_recordings: bool,
}

/// Resultado do teste de ligação ao armazenamento.
#[derive(Serialize, utoipa::ToSchema)]
pub struct StorageTestResult {
    /// Sempre `true` (as falhas são erros HTTP).
    pub ok: bool,
    /// `local` | `nfs` | `webdav`.
    #[serde(rename = "type")]
    pub kind: String,
    pub message: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct StorageConfigReq {
    /// `local` | `nfs` | `webdav`.
    pub storage_type: String,
    pub nfs_server: Option<String>,
    pub nfs_path: Option<String>,
    pub webdav_url: Option<String>,
    pub webdav_user: Option<String>,
    /// Novo valor; se omitido ou vazio mantém o valor actual (nunca apaga por engano).
    /// Guarda-se cifrado; não vazio sem `DATA_ENCRYPTION_KEYS` → `422`.
    pub webdav_password: Option<String>,
    pub webdav_path: Option<String>,
}

/// `#[public]` quer dizer «sem permissão de organização»: quem chama já provou
/// ser administrador da PLATAFORMA (`PLATFORM_ADMIN_USER_IDS`).
#[facade(version = "v1")]
pub trait StorageSettings {
    #[public]
    async fn show(&self) -> Result<StorageConfigView, DomainError>;

    /// Uma password em branco mantém a guardada.
    #[public]
    async fn save(&self, wanted: StorageConfigReq) -> Result<StorageConfigView, DomainError>;

    /// `local` e `nfs` só confirmam a configuração; `webdav` liga mesmo. Os
    /// objectos testam-se sempre que o ambiente os tiver.
    #[public]
    async fn test(&self) -> Result<StorageTestResult, DomainError>;

    #[public]
    async fn volume_manifest(&self) -> Result<String, DomainError>;
}
