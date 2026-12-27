//! Casos de uso das chaves de acesso como segundo factor (ADR-0011).

use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::identity::factors::{check_removal, Factor, FactorSource};
use delonix_meet_domain::identity::mfa::MfaPolicy;
use delonix_meet_domain::identity::passkeys as rules;
use delonix_meet_facade::passkeys::{
    FinishRegistrationReq, PasskeyInfo, PasskeyList, Passkeys, WebauthnOptions,
};
use rules::{AuthenticatorError, CeremonyKind};
use seiva_core::ports::AuditSink;
use serde_json::Value;
use uuid::Uuid;

use crate::account_mail::record;

pub struct PasskeyService<R, F, W, P, A> {
    pub repository: R,
    /// Os outros factores da conta: o último não se remove.
    pub factors: F,
    /// `None`: esta instalação não tem RP ID nem origem.
    pub authenticator: Option<W>,
    pub policy: P,
    pub audit: A,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn not_found() -> DomainError {
    DomainError::not_found("passkeys.not_found")
}

/// O detalhe da recusa não sai para o cliente.
fn rejected(code: &'static str, e: AuthenticatorError) -> DomainError {
    match e {
        AuthenticatorError::Broken(detail) => DomainError::internal(detail),
        AuthenticatorError::Malformed(_) | AuthenticatorError::Refused(_) => DomainError::new(
            ErrorKind::Unauthenticated,
            code,
            "a chave de acesso não foi aceite",
        ),
    }
}

fn info(p: rules::Passkey) -> PasskeyInfo {
    PasskeyInfo {
        id: p.id,
        name: p.name,
        created_at: p.created_at,
        last_used_at: p.last_used_at,
    }
}

impl<R, F, W, P, A> PasskeyService<R, F, W, P, A>
where
    R: rules::PasskeyRepository,
    W: rules::Authenticator,
{
    fn authenticator(&self) -> Result<&W, DomainError> {
        self.authenticator.as_ref().ok_or_else(|| {
            DomainError::new(
                ErrorKind::Unavailable,
                "passkeys.not_configured",
                "as chaves de acesso não estão configuradas nesta instalação (WEBAUTHN_RP_ID / WEBAUTHN_RP_ORIGIN)",
            )
        })
    }

    async fn open(
        &self,
        user_id: Uuid,
        kind: CeremonyKind,
        challenge: Result<rules::Challenge, AuthenticatorError>,
    ) -> Result<WebauthnOptions, DomainError> {
        let challenge = challenge.map_err(DomainError::internal)?;
        let (ceremony_id, expires_at) = self
            .repository
            .save_ceremony(user_id, kind, challenge.state)
            .await
            .map_err(boom)?;
        Ok(WebauthnOptions {
            ceremony_id,
            options: challenge.options,
            expires_at,
        })
    }

    async fn take(
        &self,
        ceremony_id: Uuid,
        user_id: Uuid,
        kind: CeremonyKind,
    ) -> Result<Value, DomainError> {
        self.repository
            .take_ceremony(ceremony_id, user_id, kind)
            .await
            .map_err(boom)?
            .ok_or_else(|| {
                DomainError::not_found("passkeys.ceremony_not_found")
                    .with_message("a cerimónia não existe, já foi usada ou expirou: comece de novo")
            })
    }
}

impl<R, F, W, P, A> Passkeys for PasskeyService<R, F, W, P, A>
where
    R: rules::PasskeyRepository,
    F: FactorSource,
    W: rules::Authenticator,
    P: MfaPolicy,
    A: AuditSink,
{
    async fn ready(&self) -> Result<(), DomainError> {
        self.authenticator().map(|_| ())
    }

    async fn list(&self, user_id: Uuid) -> Result<PasskeyList, DomainError> {
        let items = self.repository.list(user_id).await.map_err(boom)?;
        Ok(PasskeyList {
            items: items.into_iter().map(info).collect(),
        })
    }

    async fn get(&self, user_id: Uuid, passkey_id: Uuid) -> Result<PasskeyInfo, DomainError> {
        self.repository
            .find(user_id, passkey_id)
            .await
            .map_err(boom)?
            .map(info)
            .ok_or_else(not_found)
    }

    async fn begin_registration(&self, user_id: Uuid) -> Result<WebauthnOptions, DomainError> {
        let authenticator = self.authenticator()?;
        let existing = self.repository.credentials(user_id).await.map_err(boom)?;
        if existing.len() as i64 >= rules::MAX_PASSKEYS {
            return Err(DomainError::conflict(
                "passkeys.limit_reached",
                format!(
                    "no máximo {} chaves de acesso por conta",
                    rules::MAX_PASSKEYS
                ),
            ));
        }
        let account = self
            .repository
            .account_label(user_id)
            .await
            .map_err(boom)?
            .ok_or_else(|| DomainError::new(ErrorKind::NotFound, "not_found", "not found"))?;
        let challenge = authenticator.start_registration(user_id, &account, &existing);
        self.open(user_id, CeremonyKind::Registration, challenge)
            .await
    }

    async fn finish_registration(
        &self,
        user_id: Uuid,
        cmd: FinishRegistrationReq,
    ) -> Result<PasskeyInfo, DomainError> {
        let authenticator = self.authenticator()?;
        let name = rules::validate_name(&cmd.name)?.to_string();
        let state = self
            .take(cmd.ceremony_id, user_id, CeremonyKind::Registration)
            .await?;
        let (credential_id, credential) = authenticator
            .finish_registration(state, cmd.credential)
            .map_err(|e| rejected("passkeys.registration_failed", e))?;
        let new = rules::NewPasskey {
            user_id,
            credential_id,
            credential,
            name,
        };
        let passkey = self.repository.insert(&new).await.map_err(|e| match e {
            rules::InsertError::AlreadyRegistered => DomainError::conflict(
                "passkeys.already_registered",
                "esta chave de acesso já está registada",
            ),
            rules::InsertError::Repository(e) => boom(e),
        })?;
        let id = passkey.id.to_string();
        record(&self.audit, user_id, "security.passkey_added", &id).await;
        Ok(info(passkey))
    }

    async fn delete(&self, user_id: Uuid, passkey_id: Uuid) -> Result<(), DomainError> {
        self.get(user_id, passkey_id).await?;
        // Com uma só chave, remover ESTA é remover o factor «chave de acesso»;
        // com duas ou mais, o factor continua.
        let factors = self.factors.factors(user_id).await.map_err(boom)?;
        if factors.passkeys == 1 {
            let required = self.policy.is_required(user_id).await.map_err(boom)?;
            check_removal(required, factors, Factor::Passkey)?;
        }
        self.repository
            .delete(user_id, passkey_id)
            .await
            .map_err(boom)?;
        let id = passkey_id.to_string();
        record(&self.audit, user_id, "security.passkey_removed", &id).await;
        Ok(())
    }

    async fn begin_authentication(&self, user_id: Uuid) -> Result<WebauthnOptions, DomainError> {
        let authenticator = self.authenticator()?;
        let existing = self.repository.credentials(user_id).await.map_err(boom)?;
        if existing.is_empty() {
            return Err(DomainError::precondition(
                "passkeys.none_registered",
                "esta conta não tem chaves de acesso: use o código do autenticador",
            ));
        }
        let challenge = authenticator.start_authentication(&existing);
        self.open(user_id, CeremonyKind::Authentication, challenge)
            .await
    }

    async fn authenticate(
        &self,
        user_id: Uuid,
        ceremony_id: Uuid,
        credential: Value,
    ) -> Result<(), DomainError> {
        let authenticator = self.authenticator()?;
        let state = self
            .take(ceremony_id, user_id, CeremonyKind::Authentication)
            .await?;
        let existing = self.repository.credentials(user_id).await.map_err(boom)?;
        let used = match authenticator.finish_authentication(state, credential, &existing) {
            Ok(used) => used,
            Err(e) => {
                if matches!(e, AuthenticatorError::Refused(_)) {
                    record(&self.audit, user_id, "auth.passkey_failed", "").await;
                }
                return Err(rejected("passkeys.authentication_failed", e));
            }
        };
        for credential in &used {
            self.repository
                .record_use(user_id, credential)
                .await
                .map_err(boom)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use delonix_meet_domain::identity::factors::Factors;
    use rules::{AccountLabel, Challenge, NewPasskey, Passkey, RepositoryError, StoredCredential};
    use seiva_core::testing::RecordingAuditSink;
    use serde_json::json;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeRepo {
        keys: Mutex<Vec<(Uuid, NewPasskey)>>,
        ceremonies: Mutex<Vec<(Uuid, Uuid, CeremonyKind, Value)>>,
        used: Mutex<Vec<Uuid>>,
    }

    fn passkey(id: Uuid, new: &NewPasskey) -> Passkey {
        Passkey {
            id,
            name: new.name.clone(),
            created_at: Utc::now(),
            last_used_at: None,
        }
    }

    #[async_trait::async_trait]
    impl rules::PasskeyRepository for FakeRepo {
        async fn list(&self, user_id: Uuid) -> Result<Vec<Passkey>, RepositoryError> {
            let keys = self.keys.lock().unwrap();
            let mine = keys.iter().filter(|(_, k)| k.user_id == user_id);
            Ok(mine.map(|(id, k)| passkey(*id, k)).collect())
        }
        async fn find(&self, user_id: Uuid, id: Uuid) -> Result<Option<Passkey>, RepositoryError> {
            Ok(self.list(user_id).await?.into_iter().find(|p| p.id == id))
        }
        async fn credentials(
            &self,
            user_id: Uuid,
        ) -> Result<Vec<StoredCredential>, RepositoryError> {
            let keys = self.keys.lock().unwrap();
            let mine = keys.iter().filter(|(_, k)| k.user_id == user_id);
            Ok(mine
                .map(|(id, k)| StoredCredential {
                    id: *id,
                    credential: k.credential.clone(),
                })
                .collect())
        }
        async fn account_label(&self, _: Uuid) -> Result<Option<AccountLabel>, RepositoryError> {
            Ok(Some(AccountLabel {
                email: "a@exemplo.ao".into(),
                name: "Ana".into(),
            }))
        }
        async fn insert(&self, new: &NewPasskey) -> Result<Passkey, rules::InsertError> {
            let mut keys = self.keys.lock().unwrap();
            if keys
                .iter()
                .any(|(_, k)| k.credential_id == new.credential_id)
            {
                return Err(rules::InsertError::AlreadyRegistered);
            }
            let id = Uuid::new_v4();
            keys.push((id, new.clone()));
            Ok(passkey(id, new))
        }
        async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<(), RepositoryError> {
            let mut keys = self.keys.lock().unwrap();
            keys.retain(|(k_id, k)| !(*k_id == id && k.user_id == user_id));
            Ok(())
        }
        async fn record_use(&self, _: Uuid, c: &StoredCredential) -> Result<(), RepositoryError> {
            self.used.lock().unwrap().push(c.id);
            Ok(())
        }
        async fn save_ceremony(
            &self,
            user_id: Uuid,
            kind: CeremonyKind,
            state: Value,
        ) -> Result<(Uuid, DateTime<Utc>), RepositoryError> {
            let id = Uuid::new_v4();
            let mut all = self.ceremonies.lock().unwrap();
            all.push((id, user_id, kind, state));
            Ok((id, Utc::now()))
        }
        async fn take_ceremony(
            &self,
            id: Uuid,
            user_id: Uuid,
            kind: CeremonyKind,
        ) -> Result<Option<Value>, RepositoryError> {
            let mut all = self.ceremonies.lock().unwrap();
            let at = all
                .iter()
                .position(|c| (c.0, c.1, c.2) == (id, user_id, kind));
            Ok(at.map(|at| all.remove(at).3))
        }
    }

    struct Counted(i64);

    #[async_trait::async_trait]
    impl FactorSource for Counted {
        async fn factors(&self, _: Uuid) -> Result<Factors, RepositoryError> {
            Ok(Factors {
                totp_enabled: false,
                passkeys: self.0,
            })
        }
    }

    struct Policy(bool);

    #[async_trait::async_trait]
    impl MfaPolicy for Policy {
        async fn is_required(&self, _: Uuid) -> Result<bool, RepositoryError> {
            Ok(self.0)
        }
    }

    /// Aceita a resposta «ok:<credencial>» e recusa o resto.
    struct FakeAuthenticator;

    fn answer(response: &Value) -> Result<String, AuthenticatorError> {
        let text = response
            .as_str()
            .ok_or_else(|| AuthenticatorError::Malformed("não é texto".into()))?;
        text.strip_prefix("ok:")
            .map(str::to_string)
            .ok_or_else(|| AuthenticatorError::Refused("segredo interno".into()))
    }

    impl rules::Authenticator for FakeAuthenticator {
        fn start_registration(
            &self,
            _: Uuid,
            _: &AccountLabel,
            _: &[StoredCredential],
        ) -> Result<Challenge, AuthenticatorError> {
            self.start_authentication(&[])
        }
        fn finish_registration(
            &self,
            _: Value,
            response: Value,
        ) -> Result<(String, Value), AuthenticatorError> {
            answer(&response).map(|c| (c.clone(), json!(c)))
        }
        fn start_authentication(
            &self,
            _: &[StoredCredential],
        ) -> Result<Challenge, AuthenticatorError> {
            Ok(Challenge {
                options: json!({}),
                state: json!({}),
            })
        }
        fn finish_authentication(
            &self,
            _: Value,
            response: Value,
            existing: &[StoredCredential],
        ) -> Result<Vec<StoredCredential>, AuthenticatorError> {
            let id = json!(answer(&response)?);
            let used = existing.iter().filter(|c| c.credential == id);
            Ok(used.cloned().collect())
        }
    }

    type Service = PasskeyService<FakeRepo, Counted, FakeAuthenticator, Policy, RecordingAuditSink>;

    fn service(org_requires_mfa: bool) -> Service {
        PasskeyService {
            repository: FakeRepo::default(),
            factors: Counted(1),
            authenticator: Some(FakeAuthenticator),
            policy: Policy(org_requires_mfa),
            audit: RecordingAuditSink::default(),
        }
    }

    async fn register(s: &Service, who: Uuid, response: &str) -> Result<PasskeyInfo, DomainError> {
        let ceremony_id = s.begin_registration(who).await?.ceremony_id;
        let cmd = FinishRegistrationReq {
            ceremony_id,
            name: "Telemóvel".into(),
            credential: json!(response),
        };
        s.finish_registration(who, cmd).await
    }

    fn actions(s: &Service) -> Vec<String> {
        let entries = s.audit.entries();
        entries.iter().map(|e| e.operation.clone()).collect()
    }

    #[tokio::test]
    async fn a_ceremony_serves_once_and_only_its_owner() {
        let (s, who) = (service(false), Uuid::new_v4());
        register(&s, who, "ok:k1").await.unwrap();
        let ceremony = s.begin_authentication(who).await.ok().unwrap().ceremony_id;
        let other = s
            .authenticate(Uuid::new_v4(), ceremony, json!("ok:k1"))
            .await;
        assert_eq!(other.unwrap_err().code, "passkeys.ceremony_not_found");
        s.authenticate(who, ceremony, json!("ok:k1")).await.unwrap();
        assert_eq!(s.repository.used.lock().unwrap().len(), 1);
        let again = s.authenticate(who, ceremony, json!("ok:k1")).await;
        assert_eq!(again.unwrap_err().code, "passkeys.ceremony_not_found");
    }

    #[tokio::test]
    async fn a_refused_key_proves_nothing_and_hides_why() {
        let (s, who) = (service(false), Uuid::new_v4());
        register(&s, who, "ok:k1").await.unwrap();
        let ceremony = s.begin_authentication(who).await.ok().unwrap().ceremony_id;
        let e = s
            .authenticate(who, ceremony, json!("falsa"))
            .await
            .unwrap_err();
        assert_eq!(e.code, "passkeys.authentication_failed");
        assert!(!e.message.contains("segredo interno"));
        assert!(s.repository.used.lock().unwrap().is_empty());
        assert_eq!(
            actions(&s),
            ["security.passkey_added", "auth.passkey_failed"]
        );
    }

    #[tokio::test]
    async fn the_same_key_does_not_register_twice() {
        let (s, who) = (service(false), Uuid::new_v4());
        register(&s, who, "ok:k1").await.unwrap();
        let e = register(&s, who, "ok:k1").await.unwrap_err();
        assert_eq!(e.code, "passkeys.already_registered");
    }

    #[tokio::test]
    async fn the_last_factor_and_the_keys_of_others_stay() {
        let (s, who) = (service(true), Uuid::new_v4());
        let key = register(&s, who, "ok:k1").await.unwrap();
        let e = s.delete(Uuid::new_v4(), key.id).await.unwrap_err();
        assert_eq!(e.code, "passkeys.not_found");
        let e = s.delete(who, key.id).await.unwrap_err();
        assert_eq!(e.code, "security.last_factor_required");
        assert_eq!(s.list(who).await.ok().unwrap().items.len(), 1);
    }

    #[tokio::test]
    async fn without_configuration_nothing_starts() {
        let mut s = service(false);
        s.authenticator = None;
        assert_eq!(s.ready().await.unwrap_err().code, "passkeys.not_configured");
        let e = s.begin_registration(Uuid::nil()).await.err().unwrap();
        assert_eq!(e.code, "passkeys.not_configured");
    }
}
