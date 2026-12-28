//! Casos de uso de «Os meus dados»: pedir, consultar e descarregar, e a fila que
//! gera os ficheiros.

use chrono::{DateTime, Utc};
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::identity::data_export::{
    self as rules, not_found, AccountSource, Export, ExportFiles, ExportQueue, ExportRepository,
    ExportWaker, Job, PersonalData,
};
use delonix_meet_facade::data_export::{
    DataExport, DataExportPage, DataExports, DownloadLink, ListQuery,
};
use seiva_core::ports::AuditSink;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::account_mail::record;

pub struct DataExportService<R, F, W, A> {
    pub exports: R,
    pub files: F,
    pub waker: W,
    pub audit: A,
    pub signing_key: [u8; 32],
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    at: DateTime<Utc>,
    id: Uuid,
}

fn dto(e: Export) -> DataExport {
    DataExport {
        id: e.id,
        status: e.status,
        error: e.error,
        size_bytes: e.size_bytes,
        summary: e.summary,
        created_at: e.created_at,
        completed_at: e.completed_at,
        expires_at: e.expires_at,
    }
}

impl<R: ExportRepository, F, W, A> DataExportService<R, F, W, A> {
    async fn own(&self, user_id: Uuid, id: Uuid) -> Result<Export, DomainError> {
        self.exports.one(user_id, id).await?.ok_or_else(not_found)
    }
}

impl<R: ExportRepository, F: ExportFiles, W: ExportWaker, A: AuditSink> DataExports
    for DataExportService<R, F, W, A>
{
    async fn create(&self, user_id: Uuid) -> Result<DataExport, DomainError> {
        let recent = self.exports.recent(user_id).await?;
        rules::check_rate(recent.active, recent.last_24h, recent.oldest, Utc::now())?;
        let export = self.exports.request(user_id).await?;
        let id = export.id.to_string();
        record(&self.audit, user_id, "data_export.requested", &id).await;
        self.waker.wake();
        Ok(dto(export))
    }

    async fn list(&self, user_id: Uuid, q: ListQuery) -> Result<DataExportPage, DomainError> {
        let page = PageRequest {
            page_size: q.page_size,
            page_token: q.page_token,
        };
        let size = page.size();
        let before = page.cursor()?.map(|c: Cursor| (c.at, c.id));
        let rows = self
            .exports
            .list(user_id, before, i64::from(size) + 1)
            .await?;
        let page = Page::from_overfetch(rows, size, |e| Cursor {
            at: e.created_at,
            id: e.id,
        });
        Ok(DataExportPage {
            items: page.items.into_iter().map(dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn one(&self, user_id: Uuid, id: Uuid) -> Result<DataExport, DomainError> {
        self.own(user_id, id).await.map(dto)
    }

    async fn download_link(&self, user_id: Uuid, id: Uuid) -> Result<DownloadLink, DomainError> {
        let now = Utc::now();
        let exp = self.own(user_id, id).await?.link_expiry(now)?;
        let target = id.to_string();
        record(&self.audit, user_id, "data_export.link_issued", &target).await;
        Ok(DownloadLink {
            url: rules::signed_path(&self.signing_key, id, exp),
            expires_at: DateTime::from_timestamp(exp, 0).unwrap_or(now),
        })
    }

    async fn content(&self, id: Uuid, exp: &str, sig: &str) -> Result<Vec<u8>, DomainError> {
        let now = Utc::now().timestamp();
        if !rules::verify(&self.signing_key, id, exp, sig, now)
            || !self.exports.is_ready(id).await?
        {
            return Err(not_found());
        }
        self.files.read(id).await.ok_or_else(not_found)
    }
}

/// A fila que gera os ficheiros.
pub struct ExportWorker<Q, S, F, A> {
    pub queue: Q,
    pub account: S,
    pub files: F,
    pub audit: A,
}

impl<Q: ExportQueue, S: AccountSource, F: ExportFiles, A: AuditSink> ExportWorker<Q, S, F, A> {
    /// Trata a fila até não haver mais pedidos prontos.
    pub async fn run(&self) -> Result<(), DomainError> {
        self.queue.recover().await?;
        while let Some(job) = self.queue.claim().await? {
            let id = job.id;
            if let Err(e) = self.export(job).await {
                tracing::error!(%id, error = %e.message, "exportação falhou");
                self.files.drop_partial(id).await;
                self.queue.fail(id).await?;
            }
        }
        Ok(())
    }

    async fn export(&self, Job { id, user_id }: Job) -> Result<(), DomainError> {
        let data = PersonalData {
            account: self.account.snapshot(user_id).await?,
            recordings: self.queue.recordings(user_id).await?,
            activity: self.queue.activity(user_id).await?,
        };
        let contents = rules::compose(user_id, data, Utc::now()).map_err(DomainError::internal)?;
        let size = self.files.write(id, contents.files).await?;
        self.queue.complete(id, size, &contents.summary).await?;
        record(&self.audit, user_id, "data_export.ready", &id.to_string()).await;
        Ok(())
    }

    /// Apaga os ficheiros vencidos. Devolve quantos.
    pub async fn sweep_expired(&self) -> Result<usize, DomainError> {
        let expired = self.queue.expire().await?;
        for id in &expired {
            self.files.remove(*id).await;
        }
        Ok(expired.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rules::{AccountSnapshot, OwnAction, OwnRecording, Recent};
    use seiva_core::testing::RecordingAuditSink;
    use serde_json::{json, Value};
    use std::sync::Mutex;

    const ANA: Uuid = Uuid::from_u128(1);
    const BENTO: Uuid = Uuid::from_u128(2);
    const EXPORT: Uuid = Uuid::from_u128(9);

    /// Uma exportação pronta, da Ana. O que se fez, por ordem.
    #[derive(Default)]
    struct World {
        disk_full: bool,
        pending: Mutex<Vec<Job>>,
        log: Mutex<Vec<&'static str>>,
    }

    impl World {
        fn add(&self, what: &'static str) {
            self.log.lock().unwrap().push(what);
        }
        fn done(&self) -> Vec<&'static str> {
            self.log.lock().unwrap().clone()
        }
    }

    fn ready() -> Export {
        Export {
            id: EXPORT,
            status: "ready".into(),
            error: None,
            size_bytes: Some(3),
            summary: json!({}),
            created_at: Utc::now(),
            completed_at: None,
            expires_at: Some(Utc::now() + chrono::Duration::hours(1)),
        }
    }

    #[async_trait::async_trait]
    impl ExportRepository for &World {
        async fn recent(&self, _: Uuid) -> Result<Recent, DomainError> {
            Ok(Recent::default())
        }
        async fn request(&self, _: Uuid) -> Result<Export, DomainError> {
            self.add("request");
            Ok(ready())
        }
        async fn list(
            &self,
            _: Uuid,
            _: Option<(DateTime<Utc>, Uuid)>,
            _: i64,
        ) -> Result<Vec<Export>, DomainError> {
            Ok(vec![ready()])
        }
        async fn one(&self, user_id: Uuid, id: Uuid) -> Result<Option<Export>, DomainError> {
            Ok((user_id == ANA && id == EXPORT).then(ready))
        }
        async fn is_ready(&self, id: Uuid) -> Result<bool, DomainError> {
            Ok(id == EXPORT)
        }
    }

    #[async_trait::async_trait]
    impl ExportQueue for &World {
        async fn recover(&self) -> Result<(), DomainError> {
            Ok(())
        }
        async fn claim(&self) -> Result<Option<Job>, DomainError> {
            Ok(self.pending.lock().unwrap().pop())
        }
        async fn recordings(&self, _: Uuid) -> Result<Vec<OwnRecording>, DomainError> {
            Ok(vec![])
        }
        async fn activity(&self, _: Uuid) -> Result<Vec<OwnAction>, DomainError> {
            Ok(vec![])
        }
        async fn complete(&self, _: Uuid, _: i64, _: &Value) -> Result<(), DomainError> {
            self.add("complete");
            Ok(())
        }
        async fn fail(&self, _: Uuid) -> Result<(), DomainError> {
            self.add("fail");
            Ok(())
        }
        async fn expire(&self) -> Result<Vec<Uuid>, DomainError> {
            Ok(vec![EXPORT])
        }
    }

    #[async_trait::async_trait]
    impl AccountSource for &World {
        async fn snapshot(&self, _: Uuid) -> Result<AccountSnapshot, DomainError> {
            Ok(AccountSnapshot {
                profile: json!({}),
                preferences: json!({}),
                usage: json!({}),
            })
        }
    }

    #[async_trait::async_trait]
    impl ExportFiles for &World {
        async fn write(&self, _: Uuid, _: Vec<(String, Vec<u8>)>) -> Result<i64, DomainError> {
            if self.disk_full {
                return Err(DomainError::internal("disco cheio"));
            }
            self.add("write");
            Ok(3)
        }
        async fn read(&self, _: Uuid) -> Option<Vec<u8>> {
            Some(b"zip".to_vec())
        }
        async fn drop_partial(&self, _: Uuid) {
            self.add("drop partial");
        }
        async fn remove(&self, _: Uuid) {
            self.add("remove");
        }
    }

    impl ExportWaker for &World {
        fn wake(&self) {
            self.add("wake");
        }
    }

    fn service(w: &World) -> DataExportService<&World, &World, &World, RecordingAuditSink> {
        DataExportService {
            exports: w,
            files: w,
            waker: w,
            audit: RecordingAuditSink::default(),
            signing_key: [7; 32],
        }
    }

    fn worker(w: &World) -> ExportWorker<&World, &World, &World, RecordingAuditSink> {
        ExportWorker {
            queue: w,
            account: w,
            files: w,
            audit: RecordingAuditSink::default(),
        }
    }

    #[tokio::test]
    async fn asking_starts_the_work_at_once() {
        let w = World::default();
        service(&w).create(ANA).await.unwrap();
        assert_eq!(w.done(), ["request", "wake"]);
    }

    #[tokio::test]
    async fn an_export_and_its_link_belong_to_one_person() {
        let w = World::default();
        let s = service(&w);
        let e = s.one(BENTO, EXPORT).await.unwrap_err();
        assert_eq!(e.code, "data_export.not_found");
        let e = s.download_link(BENTO, EXPORT).await.err().unwrap();
        assert_eq!(e.code, "data_export.not_found");
        let link = s.download_link(ANA, EXPORT).await.unwrap();
        let (_, query) = link.url.split_once("?exp=").unwrap();
        let (exp, sig) = query.split_once("&sig=").unwrap();
        assert_eq!(s.content(EXPORT, exp, sig).await.unwrap(), b"zip");
        // A assinatura é daquele pedido: não abre outro.
        assert!(s.content(ANA, exp, sig).await.is_err());
        assert!(s.content(EXPORT, exp, "00").await.is_err());
    }

    #[tokio::test]
    async fn a_failure_leaves_no_partial_file_and_goes_to_the_queue() {
        let job = || {
            Mutex::new(vec![Job {
                id: EXPORT,
                user_id: ANA,
            }])
        };
        let ok = World {
            pending: job(),
            ..World::default()
        };
        worker(&ok).run().await.unwrap();
        assert_eq!(ok.done(), ["write", "complete"]);
        let full = World {
            pending: job(),
            disk_full: true,
            ..World::default()
        };
        worker(&full).run().await.unwrap();
        assert_eq!(full.done(), ["drop partial", "fail"]);
    }

    #[tokio::test]
    async fn an_expired_export_loses_its_file() {
        let w = World::default();
        assert_eq!(worker(&w).sweep_expired().await.unwrap(), 1);
        assert_eq!(w.done(), ["remove"]);
    }
}
