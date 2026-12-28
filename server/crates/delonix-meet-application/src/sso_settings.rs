//! Casos de uso da configuração do SSO de uma organização.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{identity::own_account, organization::sso_settings as rules};
use delonix_meet_facade::sso_settings::{SsoConfigPublic, SsoConfigReq, SsoSettings};
use delonix_meet_facade::Caller;

pub struct SsoSettingsService<R, G> {
    pub repository: R,
    pub safeguards: G,
}

fn dto(s: rules::SsoSettings) -> SsoConfigPublic {
    SsoConfigPublic {
        org_id: s.org_id,
        issuer_url: s.issuer_url,
        client_id: s.client_id,
        enforce_sso: s.enforce_sso,
        has_client_secret: s.has_client_secret,
    }
}

impl<R, G> SsoSettings for SsoSettingsService<R, G>
where
    R: rules::SsoSettingsRepository,
    G: rules::SsoSafeguards,
{
    async fn get(&self, caller: &Caller) -> Result<Option<SsoConfigPublic>, DomainError> {
        let found = self.repository.find(caller.org_id()).await?;
        Ok(found.map(dto))
    }

    async fn save(
        &self,
        caller: &Caller,
        cmd: SsoConfigReq,
    ) -> Result<Option<SsoConfigPublic>, DomainError> {
        let org_id = caller.org_id();
        let (issuer_url, client_id) = rules::validate(&cmd.issuer_url, &cmd.client_id)?;
        self.safeguards.check_issuer(issuer_url).await?;
        let secret = cmd.client_secret.trim();
        let sealed_secret = match secret.is_empty() {
            true => None,
            false => Some(self.safeguards.seal(org_id, secret)?),
        };
        let change = rules::SsoChange {
            issuer_url: issuer_url.to_string(),
            client_id: client_id.to_string(),
            enforce_sso: cmd.enforce_sso,
            sealed_secret,
        };
        self.repository.save(org_id, &change).await?;
        self.get(caller).await
    }

    async fn delete(&self, caller: &Caller) -> Result<(), DomainError> {
        if !self.repository.delete(caller.org_id()).await? {
            return Err(own_account::not_found());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use uuid::Uuid;

    #[derive(Default)]
    struct World(Mutex<Vec<rules::SsoChange>>);

    #[async_trait::async_trait]
    impl rules::SsoSettingsRepository for &World {
        async fn find(&self, _: Uuid) -> Result<Option<rules::SsoSettings>, DomainError> {
            Ok(None)
        }
        async fn save(&self, _: Uuid, change: &rules::SsoChange) -> Result<(), DomainError> {
            self.0.lock().unwrap().push(change.clone());
            Ok(())
        }
        async fn delete(&self, _: Uuid) -> Result<bool, DomainError> {
            Ok(false)
        }
    }

    #[async_trait::async_trait]
    impl rules::SsoSafeguards for &World {
        async fn check_issuer(&self, url: &str) -> Result<(), DomainError> {
            if url.contains("127.0.0.1") {
                return Err(DomainError::invalid("outbound.blocked", ""));
            }
            Ok(())
        }
        fn seal(&self, _: Uuid, secret: &str) -> Result<String, DomainError> {
            Ok(format!("sealed({secret})"))
        }
    }

    fn ask(issuer_url: &str, client_id: &str, secret: &str) -> SsoConfigReq {
        SsoConfigReq {
            issuer_url: issuer_url.into(),
            client_id: client_id.into(),
            client_secret: secret.into(),
            enforce_sso: true,
        }
    }

    #[tokio::test]
    async fn the_secret_is_sealed_and_an_empty_one_keeps_what_is_there() {
        let world = World::default();
        let s = SsoSettingsService {
            repository: &world,
            safeguards: &world,
        };
        let who = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        for secret in [" abc ", "  "] {
            let cmd = ask(" https://idp.acme.ao ", " meet ", secret);
            assert!(s.save(&who, cmd).await.is_ok());
        }
        let saved = world.0.lock().unwrap().clone();
        assert_eq!(saved[0].issuer_url, "https://idp.acme.ao");
        assert_eq!(saved[0].client_id, "meet");
        assert_eq!(saved[0].sealed_secret.as_deref(), Some("sealed(abc)"));
        assert_eq!(saved[1].sealed_secret, None);
    }

    #[tokio::test]
    async fn an_unsafe_issuer_is_never_saved() {
        let world = World::default();
        let s = SsoSettingsService {
            repository: &world,
            safeguards: &world,
        };
        let who = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        for (issuer, client, code) in [
            ("", "meet", "invalid_argument"),
            ("https://idp.acme.ao", " ", "invalid_argument"),
            ("http://idp.acme.ao", "meet", "invalid_argument"),
            ("https://127.0.0.1", "meet", "outbound.blocked"),
        ] {
            let refused = s.save(&who, ask(issuer, client, "abc")).await;
            assert_eq!(refused.err().unwrap().code, code);
        }
        assert!(world.0.lock().unwrap().is_empty());
        assert_eq!(s.delete(&who).await.err().unwrap().code, "not_found");
    }
}
