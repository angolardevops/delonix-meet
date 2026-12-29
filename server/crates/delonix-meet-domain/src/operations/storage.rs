//! Onde ficam as gravações, segundo o operador da plataforma. É configuração:
//! nada aqui move ficheiros.

use async_trait::async_trait;
use delonix_meet_core::DomainError;

const DEFAULT_WEBDAV_PATH: &str = "/remote.php/dav/files/{user}/Delonix";
const DEFAULT_NFS_PATH: &str = "/mnt/delonix/recordings";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Local,
    Nfs,
    Webdav,
}

impl Kind {
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
            "local" => Ok(Self::Local),
            "nfs" => Ok(Self::Nfs),
            "webdav" => Ok(Self::Webdav),
            // Aceitar isto em silêncio seria a pior resposta possível: o operador
            // ficava a acreditar que as gravações iam para os objectos e elas
            // continuavam em disco.
            "s3" => Err(bad(
                "o armazenamento de objectos configura-se no ambiente do servidor \
                 (OBJECT_STORE_*), não aqui; e as gravações ainda são escritas em \
                 disco — ver ADR-0020",
            )),
            _ => Err(bad("storage_type inválido")),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Nfs => "nfs",
            Self::Webdav => "webdav",
        }
    }
}

fn bad(message: impl Into<String>) -> DomainError {
    DomainError::invalid("invalid_argument", message.into())
}

/// Um campo em branco é um campo por preencher.
#[must_use]
pub fn filled(raw: Option<String>) -> Option<String> {
    raw.filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// Como está gravado: pode ser um valor que [`Kind`] já não conheça.
    pub kind: String,
    pub nfs_server: Option<String>,
    pub nfs_path: Option<String>,
    pub webdav_url: Option<String>,
    pub webdav_user: Option<String>,
    pub webdav_path: Option<String>,
    /// Sempre CIFRADA (S5). Ao gravar, `None` mantém a que lá está.
    pub webdav_password: Option<String>,
}

impl Settings {
    /// Nunca foi configurado.
    #[must_use]
    pub fn local() -> Self {
        Self {
            kind: Kind::Local.as_str().into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn webdav_path(&self) -> &str {
        self.webdav_path.as_deref().unwrap_or(DEFAULT_WEBDAV_PATH)
    }

    /// O que testar numa ligação a este armazenamento.
    pub fn target(&self) -> Result<Target<'_>, DomainError> {
        let text = |field: &'_ Option<String>| field.as_deref().unwrap_or_default().to_owned();
        match Kind::parse(&self.kind) {
            Ok(Kind::Local) => Ok(Target::Local),
            Ok(Kind::Nfs) => match self.nfs_server.as_deref().unwrap_or_default() {
                "" => Err(bad("nfs_server não configurado")),
                server => Ok(Target::Nfs { server }),
            },
            Ok(Kind::Webdav) => {
                let (url, user) = (text(&self.webdav_url), text(&self.webdav_user));
                if url.is_empty() || user.is_empty() {
                    return Err(bad("webdav_url e webdav_user são obrigatórios"));
                }
                Ok(Target::Webdav {
                    url,
                    user,
                    password: text(&self.webdav_password),
                })
            }
            Err(_) => Err(bad("storage_type desconhecido")),
        }
    }

    /// O manifesto Kubernetes do volume, para `kubectl apply`.
    #[must_use]
    pub fn volume_manifest(&self) -> String {
        if self.kind != Kind::Nfs.as_str() {
            return r#"# Armazenamento local (default) — nenhum PV externo necessário.
# Para NFS ou WebDAV, configura primeiro em Settings > Armazenamento.
"#
            .to_owned();
        }
        let srv = self.nfs_server.as_deref().unwrap_or_default();
        let path = self.nfs_path.as_deref().unwrap_or(DEFAULT_NFS_PATH);
        format!(
            r#"# PersistentVolume + PVC para gravações em TrueNAS NFS
# kubectl apply -f delonix-recordings-pv.yaml
apiVersion: v1
kind: PersistentVolume
metadata:
  name: delonix-recordings-nfs
spec:
  capacity:
    storage: 100Gi
  accessModes: [ReadWriteMany]
  nfs:
    server: {srv}
    path: {path}
  persistentVolumeReclaimPolicy: Retain
---
apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: delonix-recordings
  namespace: delonix
spec:
  accessModes: [ReadWriteMany]
  resources:
    requests:
      storage: 100Gi
  volumeName: delonix-recordings-nfs
  storageClassName: ""
"#
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Target<'a> {
    Local,
    /// O volume é montado pelo Kubernetes: não há ligação a testar daqui.
    Nfs {
        server: &'a str,
    },
    Webdav {
        url: String,
        user: String,
        /// Cifrada.
        password: String,
    },
}

/// O armazenamento de objectos do AMBIENTE. As chaves são um Secret do cluster e
/// não passam por aqui.
#[derive(Debug, Clone)]
pub struct ObjectStore {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
}

#[async_trait]
pub trait StorageRepository: Send + Sync {
    /// `None` = nunca foi configurado.
    async fn load(&self) -> Result<Option<Settings>, DomainError>;
    async fn save(&self, settings: &Settings) -> Result<(), DomainError>;
}

#[async_trait]
pub trait StorageProbe: Send + Sync {
    fn seal_password(&self, plain: &str) -> Result<String, DomainError>;
    /// Recusa os endereços a que o servidor não pode ligar.
    async fn ensure_reachable_url(&self, url: &str) -> Result<(), DomainError>;
    fn object_store(&self) -> Option<ObjectStore>;
    /// Escreve e apaga um objecto de prova.
    async fn try_objects(&self) -> Result<(), DomainError>;
    async fn try_webdav(
        &self,
        url: &str,
        user: &str,
        sealed_password: &str,
    ) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_are_not_a_choice_here() {
        assert_eq!(Kind::parse("nfs").unwrap(), Kind::Nfs);
        let refused = Kind::parse("s3").unwrap_err().message;
        assert!(refused.contains("OBJECT_STORE_*"), "{refused}");
        assert!(Kind::parse("ftp").is_err());
    }

    #[test]
    fn what_can_be_tested() {
        let of = |kind: &str| Settings {
            kind: kind.into(),
            ..Settings::default()
        };
        assert_eq!(Settings::local().target().unwrap(), Target::Local);
        assert!(of("nfs").target().is_err(), "sem servidor");
        assert!(of("webdav").target().is_err(), "sem endereço");
        assert!(of("velho").target().is_err());
    }

    #[test]
    fn the_manifest_names_the_configured_server() {
        assert!(Settings::local()
            .volume_manifest()
            .starts_with("# Armazenamento local"));
        let nfs = Settings {
            kind: "nfs".into(),
            nfs_server: Some("10.0.0.5".into()),
            ..Settings::default()
        };
        let manifest = nfs.volume_manifest();
        assert!(manifest.contains("    server: 10.0.0.5\n    path: /mnt/delonix/recordings\n"));
    }
}
