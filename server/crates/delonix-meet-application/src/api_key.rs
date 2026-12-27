//! Casos de uso das chaves de API: emitir, listar, revogar, e reconhecer a chave
//! de um pedido.

use chrono::{DateTime, Utc};
use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::identity::api_key as rules;
use delonix_meet_facade::api_key::{ApiKeyInfo, ApiKeys, CreateKeyReq, CreatedKey};
use delonix_meet_facade::Caller;
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

const MAX_NAME: usize = 60;
const PREFIX_LEN: usize = 12;

pub struct ApiKeyService<R, A> {
    pub repository: R,
    pub audit: A,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

impl<R, A> ApiKeyService<R, A>
where
    R: rules::ApiKeyRepository,
    A: AuditSink,
{
    /// A chave gravada que corresponde à apresentada. Não decide nada: a
    /// expiração e os escopos são de quem chama.
    pub async fn find(&self, raw: &str) -> Result<Option<rules::StoredKey>, DomainError> {
        self.repository
            .find_by_hash(&crypto::sha256_hex(raw))
            .await
            .map_err(boom)
    }

    /// Regista o uso, no máximo uma escrita por minuto por chave.
    pub async fn record_use(
        &self,
        key: &rules::StoredKey,
        now: DateTime<Utc>,
    ) -> Result<(), DomainError> {
        if !rules::should_record_use(key.last_used_at, now) {
            return Ok(());
        }
        self.repository
            .touch_last_used(key.id, rules::LAST_USED_THROTTLE_SECS)
            .await
            .map_err(boom)
    }

    /// Gera e grava uma chave. O único sítio que o faz: a gestão e a provisão
    /// pelo operador passam por aqui. A chave só existe nesta resposta.
    pub async fn issue(
        &self,
        org_id: Uuid,
        created_by: Uuid,
        name: &str,
        scopes: Vec<rules::Scope>,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<CreatedKey, DomainError> {
        let key = crypto::prefixed_token("dlx_"); // 256 bits de entropia
        let new = rules::NewKey {
            org_id,
            created_by,
            name: name.trim().chars().take(MAX_NAME).collect(),
            prefix: key.chars().take(PREFIX_LEN).collect(),
            key_hash: crypto::sha256_hex(&key),
            scopes,
            expires_at,
        };
        let id = self.repository.insert(&new).await.map_err(boom)?;
        Ok(CreatedKey {
            id,
            name: new.name,
            prefix: new.prefix,
            key,
            scopes: new.scopes.iter().map(|s| s.as_str().to_string()).collect(),
            expires_at,
        })
    }

    async fn record(&self, caller: &Caller, action: &str, summary: String) {
        let entry = AuditEntry::new(caller.user_id().to_string(), action, "ok")
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R, A> ApiKeys for ApiKeyService<R, A>
where
    R: rules::ApiKeyRepository,
    A: AuditSink,
{
    async fn list(&self, caller: &Caller) -> Result<Vec<ApiKeyInfo>, DomainError> {
        let keys = self.repository.list(caller.org_id()).await.map_err(boom)?;
        Ok(keys
            .into_iter()
            .map(|k| ApiKeyInfo {
                id: k.id,
                name: k.name,
                prefix: k.prefix,
                created_at: k.created_at,
                last_used_at: k.last_used_at,
                scopes: k.scopes,
                expires_at: k.expires_at,
            })
            .collect())
    }

    async fn create(&self, caller: &Caller, cmd: CreateKeyReq) -> Result<CreatedKey, DomainError> {
        let scopes = rules::scopes_for_new_key(cmd.scopes.as_deref())?;
        rules::validate_expiry(cmd.expires_at, Utc::now())?;
        let created = self
            .issue(
                caller.org_id(),
                caller.user_id(),
                &cmd.name,
                scopes,
                cmd.expires_at,
            )
            .await?;
        self.record(caller, "apikey.created", created.name.clone())
            .await;
        Ok(created)
    }

    async fn revoke(&self, caller: &Caller, key_id: Uuid) -> Result<(), DomainError> {
        if !self
            .repository
            .delete(caller.org_id(), key_id)
            .await
            .map_err(boom)?
        {
            return Err(DomainError::not_found("api_key.not_found"));
        }
        self.record(caller, "apikey.revoked", key_id.to_string())
            .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeRepo {
        keys: Mutex<Vec<(Uuid, rules::NewKey)>>,
        touched: Mutex<Vec<(Uuid, i64)>>,
    }

    #[async_trait::async_trait]
    impl rules::ApiKeyRepository for FakeRepo {
        async fn find_by_hash(
            &self,
            key_hash: &str,
        ) -> Result<Option<rules::StoredKey>, rules::RepositoryError> {
            let all = self.keys.lock().unwrap();
            Ok(all
                .iter()
                .find(|(_, k)| k.key_hash == key_hash)
                .map(|(id, k)| rules::StoredKey {
                    id: *id,
                    org_id: k.org_id,
                    created_by: k.created_by,
                    scopes: k.scopes.iter().map(|s| s.as_str().into()).collect(),
                    expires_at: k.expires_at,
                    last_used_at: None,
                }))
        }
        async fn touch_last_used(
            &self,
            id: Uuid,
            throttle_secs: i64,
        ) -> Result<(), rules::RepositoryError> {
            self.touched.lock().unwrap().push((id, throttle_secs));
            Ok(())
        }
        async fn list(
            &self,
            org_id: Uuid,
        ) -> Result<Vec<rules::KeySummary>, rules::RepositoryError> {
            let all = self.keys.lock().unwrap();
            Ok(all
                .iter()
                .filter(|(_, k)| k.org_id == org_id)
                .map(|(id, k)| rules::KeySummary {
                    id: *id,
                    name: k.name.clone(),
                    prefix: k.prefix.clone(),
                    created_at: Utc::now(),
                    last_used_at: None,
                    scopes: vec![],
                    expires_at: k.expires_at,
                })
                .collect())
        }
        async fn insert(&self, new: &rules::NewKey) -> Result<Uuid, rules::RepositoryError> {
            let id = Uuid::new_v4();
            self.keys.lock().unwrap().push((id, new.clone()));
            Ok(id)
        }
        async fn delete(&self, org_id: Uuid, key_id: Uuid) -> Result<bool, rules::RepositoryError> {
            let mut all = self.keys.lock().unwrap();
            let before = all.len();
            all.retain(|(id, k)| !(*id == key_id && k.org_id == org_id));
            Ok(all.len() < before)
        }
    }

    fn service() -> ApiKeyService<FakeRepo, RecordingAuditSink> {
        ApiKeyService {
            repository: FakeRepo::default(),
            audit: RecordingAuditSink::default(),
        }
    }

    fn admin() -> Caller {
        Caller::verified(Uuid::new_v4(), Uuid::new_v4())
    }

    fn req(name: &str) -> CreateKeyReq {
        CreateKeyReq {
            name: name.into(),
            scopes: None,
            expires_at: None,
        }
    }

    #[tokio::test]
    async fn the_key_is_shown_once_and_only_its_hash_is_stored() {
        let (s, who) = (service(), admin());
        let created = s.create(&who, req("  Odoo  ")).await.unwrap();
        assert_eq!(created.name, "Odoo");
        assert!(created.key.starts_with("dlx_"));
        assert_eq!(created.prefix, created.key[..PREFIX_LEN]);
        {
            let all = s.repository.keys.lock().unwrap();
            assert_eq!(all[0].1.key_hash, crypto::sha256_hex(&created.key));
            assert!(!format!("{:?}", all[0].1).contains(&created.key));
        }
        assert_eq!(s.find(&created.key).await.unwrap().unwrap().id, created.id);
        assert!(s.find("dlx_outra").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_refused_request_stores_nothing() {
        let (s, who) = (service(), admin());
        let mut bad = req("x");
        bad.scopes = Some(vec![]);
        assert_eq!(
            s.create(&who, bad).await.err().unwrap().code,
            "api_key.scopes_empty"
        );
        let mut late = req("x");
        late.expires_at = Some(Utc::now() - Duration::days(1));
        assert_eq!(
            s.create(&who, late).await.err().unwrap().code,
            "api_key.expiry_in_past"
        );
        assert!(s.repository.keys.lock().unwrap().is_empty());
        assert!(s.audit.entries().is_empty());
    }

    #[tokio::test]
    async fn another_organization_neither_sees_nor_revokes_the_key() {
        let (s, who, other) = (service(), admin(), admin());
        let key = s.create(&who, req("a")).await.unwrap();
        assert!(s.list(&other).await.unwrap().is_empty());
        assert_eq!(
            s.revoke(&other, key.id).await.unwrap_err().code,
            "api_key.not_found"
        );
        assert_eq!(s.list(&who).await.unwrap().len(), 1);
        s.revoke(&who, key.id).await.unwrap();
        assert!(s.find(&key.key).await.unwrap().is_none());
        let actions: Vec<_> = s
            .audit
            .entries()
            .iter()
            .map(|e| e.operation.clone())
            .collect();
        assert_eq!(actions, ["apikey.created", "apikey.revoked"]);
    }

    #[tokio::test]
    async fn use_is_recorded_at_most_once_a_minute() {
        let (s, who) = (service(), admin());
        let created = s.create(&who, req("a")).await.unwrap();
        let mut key = s.find(&created.key).await.unwrap().unwrap();
        let now = Utc::now();
        s.record_use(&key, now).await.unwrap();
        key.last_used_at = Some(now - Duration::seconds(30));
        s.record_use(&key, now).await.unwrap();
        assert_eq!(
            *s.repository.touched.lock().unwrap(),
            [(created.id, rules::LAST_USED_THROTTLE_SECS)]
        );
    }
}
