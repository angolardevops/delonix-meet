//! Casos de uso da configuração do armazenamento.

use delonix_meet_core::DomainError;
use delonix_meet_domain::operations::storage::{
    filled, Kind, Settings, StorageProbe, StorageRepository, Target,
};
use delonix_meet_facade::storage_settings::{
    ObjectStoreView, StorageConfigReq, StorageConfigView, StorageSettings, StorageTestResult,
};

pub struct StorageSettingsService<R, P> {
    pub settings: R,
    pub probe: P,
}

impl<R: StorageRepository, P: StorageProbe> StorageSettings for StorageSettingsService<R, P> {
    async fn show(&self) -> Result<StorageConfigView, DomainError> {
        let found = self.settings.load().await?;
        let s = found.unwrap_or_else(Settings::local);
        let webdav_path = s.webdav_path().into();
        Ok(StorageConfigView {
            storage_type: s.kind,
            nfs_server: s.nfs_server,
            nfs_path: s.nfs_path,
            webdav_url: s.webdav_url,
            webdav_user: s.webdav_user,
            webdav_password_set: filled(s.webdav_password).is_some(),
            webdav_path,
            object_store: self.probe.object_store().map(|o| ObjectStoreView {
                endpoint: o.endpoint,
                bucket: o.bucket,
                region: o.region,
                used_for_recordings: false,
            }),
        })
    }

    async fn save(&self, wanted: StorageConfigReq) -> Result<StorageConfigView, DomainError> {
        let kind = Kind::parse(&wanted.storage_type)?;
        let webdav_url = filled(wanted.webdav_url);
        if let Some(url) = &webdav_url {
            self.probe.ensure_reachable_url(url).await?;
        }
        let password = filled(wanted.webdav_password);
        let sealed = password.map(|p| self.probe.seal_password(&p)).transpose()?;
        let mut next = Settings {
            kind: kind.as_str().into(),
            nfs_server: filled(wanted.nfs_server),
            nfs_path: filled(wanted.nfs_path),
            webdav_url,
            webdav_user: filled(wanted.webdav_user),
            webdav_path: filled(wanted.webdav_path),
            webdav_password: sealed,
        };
        next.webdav_path = Some(next.webdav_path().into());
        self.settings.save(&next).await?;
        self.show().await
    }

    async fn test(&self) -> Result<StorageTestResult, DomainError> {
        // Um armazenamento de objectos que recusa escritas tem de aparecer a quem
        // carrega em «testar», e não na primeira gravação que se perder.
        let objects = match self.probe.object_store() {
            None => String::new(),
            Some(store) => {
                self.probe.try_objects().await?;
                format!(
                    " Armazenamento de objectos: escrita e remoção no bucket «{}» bem-sucedidas \
                     (ainda NÃO é onde as gravações ficam — ver ADR-0020).",
                    store.bucket
                )
            }
        };
        let saved = self.settings.load().await?;
        let configured = saved.is_some();
        let settings = saved.unwrap_or_else(Settings::local);
        let message = match settings.target()? {
            Target::Local if configured => "Armazenamento local activo.".into(),
            Target::Local => "Armazenamento local activo (sem configuração remota).".into(),
            Target::Nfs { server } => format!(
                "NFS configurado para {server}. O volume é montado pelo K8s — verificar o PVC."
            ),
            Target::Webdav {
                url,
                user,
                password,
            } => {
                self.probe.try_webdav(&url, &user, &password).await?;
                "Ligação WebDAV bem-sucedida.".into()
            }
        };
        Ok(StorageTestResult {
            ok: true,
            kind: settings.kind,
            message: message + &objects,
        })
    }

    async fn volume_manifest(&self) -> Result<String, DomainError> {
        let found = self.settings.load().await?;
        Ok(found.unwrap_or_else(Settings::local).volume_manifest())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::operations::storage::ObjectStore;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Platform {
        saved: Mutex<Option<Settings>>,
        objects_refuse: bool,
    }

    #[async_trait::async_trait]
    impl StorageRepository for &Platform {
        async fn load(&self) -> Result<Option<Settings>, DomainError> {
            Ok(self.saved.lock().unwrap().clone())
        }
        async fn save(&self, settings: &Settings) -> Result<(), DomainError> {
            *self.saved.lock().unwrap() = Some(settings.clone());
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl StorageProbe for &Platform {
        fn seal_password(&self, plain: &str) -> Result<String, DomainError> {
            Ok(format!("cifrada:{plain}"))
        }
        async fn ensure_reachable_url(&self, url: &str) -> Result<(), DomainError> {
            match url.contains("169.254") {
                true => Err(DomainError::invalid("invalid_argument", "endereço interno")),
                false => Ok(()),
            }
        }
        fn object_store(&self) -> Option<ObjectStore> {
            self.objects_refuse.then(|| ObjectStore {
                endpoint: "http://minio:9000".into(),
                bucket: "b".into(),
                region: "r".into(),
            })
        }
        async fn try_objects(&self) -> Result<(), DomainError> {
            Err(DomainError::invalid("invalid_argument", "recusou"))
        }
        async fn try_webdav(&self, _: &str, _: &str, password: &str) -> Result<(), DomainError> {
            assert_eq!(password, "cifrada:segredo");
            Ok(())
        }
    }

    fn webdav(url: &str) -> StorageConfigReq {
        StorageConfigReq {
            storage_type: "webdav".into(),
            nfs_server: None,
            nfs_path: Some(String::new()),
            webdav_url: Some(url.into()),
            webdav_user: Some("meet".into()),
            webdav_password: Some("segredo".into()),
            webdav_path: None,
        }
    }

    #[tokio::test]
    async fn the_password_is_sealed_and_never_shown() {
        let platform = Platform::default();
        let service = StorageSettingsService {
            settings: &platform,
            probe: &platform,
        };
        assert!(service
            .save(webdav("http://169.254.169.254"))
            .await
            .is_err());
        assert!(platform.saved.lock().unwrap().is_none());

        let shown = service.save(webdav("https://dav.ao")).await.unwrap();
        assert!(shown.webdav_password_set && shown.nfs_path.is_none());
        assert_eq!(shown.webdav_path, "/remote.php/dav/files/{user}/Delonix");
        let shown = serde_json::to_string(&shown).unwrap();
        assert!(!shown.contains("segredo") && !shown.contains("object_store"));
        assert_eq!(service.test().await.unwrap().kind, "webdav");
    }

    #[tokio::test]
    async fn an_object_store_that_refuses_fails_the_test() {
        let platform = Platform {
            objects_refuse: true,
            ..Platform::default()
        };
        let service = StorageSettingsService {
            settings: &platform,
            probe: &platform,
        };
        assert!(service.test().await.is_err());
        // Existem, mas as gravações não estão lá (ADR-0020).
        let store = service.show().await.unwrap().object_store.unwrap();
        assert!(!store.used_for_recordings);
    }
}
