//! Casos de uso de abrir uma gravação por um link público.

use chrono::Utc;
use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::{
    content::recording_public_link::{
        Grants, LinkGuard, LinkedRecording, LinkedRecordings, GRANT_SECS,
    },
    identity::own_account::not_found,
};
use delonix_meet_facade::recording_public_link::{PublicRecordings, PublicShareResp};
use uuid::Uuid;

pub struct PublicRecordingService<R, G> {
    pub recordings: R,
    pub guard: G,
    pub grants: Grants,
}

fn refused() -> DomainError {
    DomainError::unauthenticated().with_message("unauthorized")
}

fn too_many_attempts() -> DomainError {
    DomainError::new(
        ErrorKind::ResourceExhausted,
        "rate_limited",
        "too many requests",
    )
}

fn answer(found: LinkedRecording, download_url: String) -> PublicShareResp {
    PublicShareResp {
        recording_id: found.recording_id,
        filename: found.filename,
        size_bytes: found.size_bytes,
        created_at: found.created_at,
        download_url,
        has_password: found.password_hash.is_some(),
    }
}

fn content_url(token: &str) -> String {
    format!("/api/public/recordings/{token}/content")
}

impl<R: LinkedRecordings, G> PublicRecordingService<R, G> {
    async fn live(&self, token: &str) -> Result<LinkedRecording, DomainError> {
        let found = self.recordings.find(token).await?;
        found
            .filter(|l| l.is_live(Utc::now()))
            .ok_or_else(not_found)
    }
}

impl<R: LinkedRecordings, G: LinkGuard> PublicRecordings for PublicRecordingService<R, G> {
    async fn open(&self, token: &str) -> Result<PublicShareResp, DomainError> {
        let found = self.live(token).await?;
        if found.password_hash.is_some() {
            return Err(refused());
        }
        Ok(answer(found, content_url(token)))
    }

    async fn open_with_password(
        &self,
        token: &str,
        password: &str,
    ) -> Result<PublicShareResp, DomainError> {
        let found = self.live(token).await?;
        let mut url = content_url(token);
        if let Some(hash) = &found.password_hash {
            if self.guard.is_blocked(token) {
                return Err(too_many_attempts());
            }
            if !self.guard.matches(password, hash) {
                return Err(match self.guard.record_failure(token) {
                    true => refused(),
                    false => too_many_attempts(),
                });
            }
            let end = Utc::now().timestamp() + GRANT_SECS;
            url = format!("{url}?grant={}", self.grants.issue(token, hash, end));
        }
        Ok(answer(found, url))
    }

    async fn readable(
        &self,
        token: &str,
        grant: Option<String>,
    ) -> Result<(Uuid, String), DomainError> {
        let found = self.live(token).await?;
        if let Some(hash) = &found.password_hash {
            let now = Utc::now().timestamp();
            let grant = grant.unwrap_or_default();
            if !self.grants.accepts(token, hash, &grant, now) {
                return Err(refused());
            }
        }
        Ok((found.recording_id, found.filename))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// `livre` sem palavra-passe, `fechado` com ela, `velho` expirado.
    struct Links;

    #[async_trait::async_trait]
    impl LinkedRecordings for Links {
        async fn find(&self, token: &str) -> Result<Option<LinkedRecording>, DomainError> {
            let known = ["livre", "fechado", "velho"].contains(&token);
            Ok(known.then(|| LinkedRecording {
                recording_id: Uuid::from_u128(1),
                password_hash: (token == "fechado").then(|| "certa".into()),
                expires_at: (token == "velho").then(|| Utc::now() - chrono::Duration::days(1)),
                filename: "a.webm".into(),
                size_bytes: 4,
                created_at: Utc::now(),
                status: "ready".into(),
            }))
        }
    }

    /// Deixa falhar duas vezes.
    #[derive(Default)]
    struct Guard(AtomicU32);

    impl LinkGuard for Guard {
        fn matches(&self, password: &str, hash: &str) -> bool {
            password == hash
        }
        fn is_blocked(&self, _: &str) -> bool {
            self.0.load(Ordering::SeqCst) >= 2
        }
        fn record_failure(&self, _: &str) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst) < 2
        }
    }

    fn service() -> PublicRecordingService<Links, Guard> {
        PublicRecordingService {
            recordings: Links,
            guard: Guard::default(),
            grants: Grants::new([1; 32]),
        }
    }

    #[tokio::test]
    async fn a_password_link_only_reads_with_the_grant_it_gave() {
        let s = service();
        let code = "auth.unauthenticated";
        assert_eq!(s.open("fechado").await.err().unwrap().code, code);
        let locked = s.readable("fechado", None).await;
        assert_eq!(locked.unwrap_err().code, code);
        let opened = s.open_with_password("fechado", "certa").await.unwrap();
        assert!(opened.has_password && !opened.download_url.contains("certa"));
        let (_, grant) = opened.download_url.split_once("?grant=").unwrap();
        assert!(s.readable("fechado", Some(grant.into())).await.is_ok());
    }

    #[tokio::test]
    async fn wrong_passwords_lock_the_link_even_for_the_right_one() {
        let s = service();
        for _ in 0..2 {
            let wrong = s.open_with_password("fechado", "x").await;
            assert_eq!(wrong.err().unwrap().code, "auth.unauthenticated");
        }
        let right = s.open_with_password("fechado", "certa").await;
        assert_eq!(right.err().unwrap().code, "rate_limited");
        // Um link sem palavra-passe não tem nada a travar.
        assert!(s.open_with_password("livre", "").await.is_ok());
    }

    #[tokio::test]
    async fn an_open_link_reads_freely_and_a_dead_one_does_not_exist() {
        let s = service();
        let url = s.open("livre").await.unwrap().download_url;
        assert_eq!(url, "/api/public/recordings/livre/content");
        assert_eq!(s.readable("livre", None).await.unwrap().1, "a.webm");
        for token in ["velho", "inventado"] {
            assert_eq!(s.open(token).await.err().unwrap().code, "not_found");
            let access = s.open_with_password(token, "certa").await;
            assert_eq!(access.err().unwrap().code, "not_found");
            assert_eq!(s.readable(token, None).await.unwrap_err().code, "not_found");
        }
    }
}
