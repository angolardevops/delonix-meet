//! Casos de uso da prova de posse do domínio de email.

use chrono::Utc;
use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::{identity::own_account, organization::domain_proof as rules};
use delonix_meet_facade::domain_proof::{DomainProof, DomainVerificationStatus};
use delonix_meet_facade::Caller;
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::bulk::record_text;

const TOKEN_BYTES: usize = 16;

pub struct DomainProofService<R, L, A> {
    pub repository: R,
    pub lookup: L,
    pub audit: A,
}

impl<R: rules::ClaimRepository, L, A> DomainProofService<R, L, A> {
    /// O token nasce aqui, na primeira vez que alguém pede o estado.
    async fn load(&self, org_id: Uuid) -> Result<DomainVerificationStatus, DomainError> {
        let claim = self.repository.find(org_id).await?;
        let claim = claim.ok_or_else(own_account::not_found)?;
        if claim.domain.is_empty() {
            return Err(rules::no_domain());
        }
        let token = match claim.token.filter(|t| !t.is_empty()) {
            Some(token) => token,
            None => {
                let token = crypto::random_hex(TOKEN_BYTES);
                self.repository.save_token(org_id, &token).await?;
                token
            }
        };
        Ok(DomainVerificationStatus {
            record_name: rules::record_name(&claim.domain),
            record_value: rules::expected_value(&token),
            verified: claim.verified_at.is_some(),
            verified_at: claim.verified_at,
            domain: claim.domain,
        })
    }
}

impl<R, L, A> DomainProof for DomainProofService<R, L, A>
where
    R: rules::ClaimRepository,
    L: rules::TxtLookup,
    A: AuditSink,
{
    async fn status(&self, caller: &Caller) -> Result<DomainVerificationStatus, DomainError> {
        self.load(caller.org_id()).await
    }

    async fn check(&self, caller: &Caller) -> Result<DomainVerificationStatus, DomainError> {
        let org_id = caller.org_id();
        let mut status = self.load(org_id).await?;
        if status.verified {
            return Ok(status);
        }
        let (name, value) = (&status.record_name, &status.record_value);
        if self.lookup.publishes(name, value).await? {
            self.repository.mark_verified(org_id).await?;
            status.verified = true;
            status.verified_at = Some(Utc::now());
            record_text(&self.audit, caller, "org.domain_verified", &status.domain).await;
        }
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    struct World {
        claim: Mutex<rules::Claim>,
        published: bool,
    }

    #[async_trait::async_trait]
    impl rules::ClaimRepository for &World {
        async fn find(&self, _: Uuid) -> Result<Option<rules::Claim>, DomainError> {
            Ok(Some(self.claim.lock().unwrap().clone()))
        }
        async fn save_token(&self, _: Uuid, token: &str) -> Result<(), DomainError> {
            self.claim.lock().unwrap().token = Some(token.into());
            Ok(())
        }
        async fn mark_verified(&self, _: Uuid) -> Result<(), DomainError> {
            self.claim.lock().unwrap().verified_at = Some(Utc::now());
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl rules::TxtLookup for &World {
        async fn publishes(&self, _: &str, _: &str) -> Result<bool, DomainError> {
            Ok(self.published)
        }
    }

    fn world(domain: &str, published: bool) -> World {
        let claim = rules::Claim {
            domain: domain.into(),
            token: None,
            verified_at: None,
        };
        World {
            claim: Mutex::new(claim),
            published,
        }
    }

    fn service(world: &World) -> DomainProofService<&World, &World, RecordingAuditSink> {
        DomainProofService {
            repository: world,
            lookup: world,
            audit: RecordingAuditSink::default(),
        }
    }

    #[tokio::test]
    async fn the_token_is_created_once_and_stays() {
        let world = world("acme.ao", false);
        let s = service(&world);
        let who = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        let first = s.status(&who).await.unwrap();
        assert_eq!(first.record_name, "_delonix-challenge.acme.ao");
        let token = first.record_value.split('=').nth(1).unwrap();
        assert_eq!(token.len(), 32);
        let again = s.check(&who).await.unwrap();
        assert_eq!(again.record_value, first.record_value);
        assert!(!again.verified && again.verified_at.is_none());
        assert!(s.audit.entries().is_empty());
    }

    #[tokio::test]
    async fn a_published_record_proves_the_domain_once() {
        let world = world("acme.ao", true);
        let s = service(&world);
        let who = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        for _ in 0..2 {
            let status = s.check(&who).await.unwrap();
            assert!(status.verified && status.verified_at.is_some());
        }
        assert_eq!(s.audit.entries().len(), 1);
    }

    #[tokio::test]
    async fn without_a_domain_there_is_nothing_to_prove() {
        let world = world("", true);
        let who = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        let refused = service(&world).check(&who).await;
        assert_eq!(refused.err().unwrap().code, "org.no_email_domain");
        assert!(world.claim.lock().unwrap().token.is_none());
    }
}
