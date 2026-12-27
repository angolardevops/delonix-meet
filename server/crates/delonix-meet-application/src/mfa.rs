//! Casos de uso do segundo factor por TOTP e dos códigos de recuperação.

use chrono::Utc;
use delonix_meet_core::{crypto, DomainError, ErrorKind};
use delonix_meet_domain::identity::factors::{check_removal, Factor, FactorSource};
use delonix_meet_domain::identity::mfa as rules;
use delonix_meet_facade::mfa::{CodigoReq, CodigosRecuperacao, EstadoMfa, Inscricao, Mfa};
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::account_mail::record;

const ISSUER: &str = "Delonix Meet";

pub struct MfaService<R, G, P, A> {
    pub repository: R,
    pub attempts: G,
    pub policy: P,
    pub audit: A,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn bad_request(message: &str) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

fn unauthorized() -> DomainError {
    DomainError::new(
        ErrorKind::Unauthenticated,
        "auth.unauthenticated",
        "unauthorized",
    )
}

fn too_many_attempts() -> DomainError {
    DomainError::new(
        ErrorKind::ResourceExhausted,
        "rate_limited",
        "too many requests",
    )
}

fn now() -> u64 {
    u64::try_from(Utc::now().timestamp()).unwrap_or(0)
}

/// Códigos novos e os seus hashes. Só os hashes se gravam.
fn new_backup_codes() -> Result<(Vec<String>, Vec<String>), DomainError> {
    let codes = rules::codigos_de_recuperacao();
    let hashes = codes
        .iter()
        .map(|c| crypto::hash_password(c).map_err(DomainError::internal))
        .collect::<Result<_, _>>()?;
    Ok((codes, hashes))
}

impl<R, G, P, A> MfaService<R, G, P, A>
where
    R: rules::MfaRepository,
    G: rules::AttemptGuard,
{
    /// Recusa já se a conta esgotou as falhas da janela (R131). Corre ANTES de
    /// verificar o código: um código certo durante o bloqueio também é
    /// recusado, senão o travão só atrasava quem adivinha e acertava.
    fn ensure_not_blocked(&self, user_id: Uuid) -> Result<(), DomainError> {
        if self.attempts.is_blocked(user_id) {
            return Err(too_many_attempts());
        }
        Ok(())
    }

    /// Regista a falha e devolve o erro a responder.
    fn wrong_code(&self, user_id: Uuid) -> DomainError {
        if self.attempts.record_failure(user_id) {
            unauthorized()
        } else {
            too_many_attempts()
        }
    }

    /// Consome um código — TOTP ou de recuperação. `true` se era válido.
    ///
    /// Chama-se «consome» de propósito: um código válido NÃO serve duas vezes.
    pub async fn consume_code(&self, user_id: Uuid, code: &str) -> Result<bool, DomainError> {
        let Some(enrollment) = self.repository.enrollment(user_id).await.map_err(boom)? else {
            return Ok(false);
        };
        let step = rules::base32_decode(&enrollment.secret)
            .and_then(|secret| rules::passo_do_codigo(&secret, code, now()));
        if let Some(step) = step {
            // `false`: já foi usado um código deste passo, ou de um mais recente.
            return self
                .repository
                .advance_step(user_id, step)
                .await
                .map_err(boom);
        }
        // Código de recuperação. O argon2 é lento de propósito, e são no
        // máximo dez.
        let normalized = code.trim().to_uppercase();
        let unused = self
            .repository
            .unused_backup_codes(user_id)
            .await
            .map_err(boom)?;
        for candidate in unused {
            if crypto::verify_password(&normalized, &candidate.hash) {
                return self
                    .repository
                    .use_backup_code(candidate.id)
                    .await
                    .map_err(boom);
            }
        }
        Ok(false)
    }
}

impl<R, G, P, A> Mfa for MfaService<R, G, P, A>
where
    R: rules::MfaRepository + FactorSource,
    G: rules::AttemptGuard,
    P: rules::MfaPolicy,
    A: AuditSink,
{
    async fn status(&self, user_id: Uuid) -> Result<EstadoMfa, DomainError> {
        let enrollment = self.repository.enrollment(user_id).await.map_err(boom)?;
        let unused = self
            .repository
            .unused_backup_codes(user_id)
            .await
            .map_err(boom)?;
        Ok(EstadoMfa {
            enabled: enrollment.as_ref().is_some_and(|e| e.enabled),
            pending: enrollment.as_ref().is_some_and(|e| !e.enabled),
            backup_codes_left: unused.len() as i64,
        })
    }

    async fn enroll(&self, user_id: Uuid) -> Result<Inscricao, DomainError> {
        let current = self.repository.enrollment(user_id).await.map_err(boom)?;
        if current.is_some_and(|e| e.enabled) {
            return Err(bad_request(
                "O MFA já está activo nesta conta. Desactiva-o primeiro (com um código válido) para voltar a inscrever.",
            ));
        }
        let email = self
            .repository
            .account_email(user_id)
            .await
            .map_err(boom)?
            .ok_or_else(|| DomainError::new(ErrorKind::NotFound, "not_found", "not found"))?;
        let secret = rules::segredo_novo();
        let encoded = rules::base32_encode(&secret);
        self.repository
            .enroll(user_id, &encoded)
            .await
            .map_err(boom)?;
        Ok(Inscricao {
            otpauth_uri: rules::otpauth_uri(ISSUER, &email, &secret),
            secret: encoded,
        })
    }

    async fn activate(
        &self,
        user_id: Uuid,
        cmd: CodigoReq,
    ) -> Result<CodigosRecuperacao, DomainError> {
        let enrollment = self
            .repository
            .enrollment(user_id)
            .await
            .map_err(boom)?
            .ok_or_else(|| bad_request("Não há inscrição em curso."))?;
        if enrollment.enabled {
            return Err(bad_request("O MFA já está activo."));
        }
        self.ensure_not_blocked(user_id)?;
        let secret = rules::base32_decode(&enrollment.secret).ok_or_else(unauthorized)?;
        // O passo do CÓDIGO, não o do relógio: é o que impede o mesmo código de
        // servir outra vez na janela seguinte (R117).
        let Some(step) = rules::passo_do_codigo(&secret, &cmd.code, now()) else {
            return Err(self.wrong_code(user_id));
        };
        let (backup_codes, hashes) = new_backup_codes()?;
        self.repository
            .activate(user_id, step, &hashes)
            .await
            .map_err(boom)?;
        record(&self.audit, user_id, "auth.mfa_enabled", "").await;
        Ok(CodigosRecuperacao { backup_codes })
    }

    async fn disable(&self, user_id: Uuid, cmd: CodigoReq) -> Result<(), DomainError> {
        self.ensure_not_blocked(user_id)?;
        // Numa organização que exige 2FA, o TOTP não sai se for o único factor.
        // Verifica-se ANTES de consumir o código: a recusa não gasta um código.
        check_removal(
            self.policy.is_required(user_id).await.map_err(boom)?,
            self.repository.factors(user_id).await.map_err(boom)?,
            Factor::Totp,
        )?;
        if !self.consume_code(user_id, &cmd.code).await? {
            return Err(self.wrong_code(user_id));
        }
        self.repository.disable(user_id).await.map_err(boom)?;
        record(&self.audit, user_id, "auth.mfa_disabled", "").await;
        Ok(())
    }

    async fn regenerate_backup_codes(
        &self,
        user_id: Uuid,
    ) -> Result<CodigosRecuperacao, DomainError> {
        let factors = self.repository.factors(user_id).await.map_err(boom)?;
        if !factors.totp_enabled {
            return Err(DomainError::conflict(
                "mfa.not_enabled",
                "os códigos de recuperação são do TOTP, que não está activo",
            ));
        }
        let (backup_codes, hashes) = new_backup_codes()?;
        self.repository
            .replace_backup_codes(user_id, &hashes)
            .await
            .map_err(boom)?;
        record(
            &self.audit,
            user_id,
            "auth.mfa_backup_codes_regenerated",
            "",
        )
        .await;
        Ok(CodigosRecuperacao { backup_codes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::identity::factors::Factors;
    use rules::{BackupCode, Enrollment, RepositoryError};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    #[derive(Default)]
    struct State {
        enrollment: Option<Enrollment>,
        last_step: Option<i64>,
        codes: Vec<(BackupCode, bool)>,
    }

    #[derive(Default)]
    struct FakeRepo(Mutex<State>);

    impl FakeRepo {
        fn set_codes(&self, hashes: &[String]) {
            self.0.lock().unwrap().codes = (1i64..)
                .zip(hashes)
                .map(|(id, h)| {
                    (
                        BackupCode {
                            id,
                            hash: h.clone(),
                        },
                        false,
                    )
                })
                .collect();
        }
    }

    #[async_trait::async_trait]
    impl FactorSource for FakeRepo {
        async fn factors(&self, _: Uuid) -> Result<Factors, RepositoryError> {
            let s = self.0.lock().unwrap();
            Ok(Factors {
                totp_enabled: s.enrollment.as_ref().is_some_and(|e| e.enabled),
                passkeys: 0,
            })
        }
    }

    #[async_trait::async_trait]
    impl rules::MfaRepository for FakeRepo {
        async fn enrollment(&self, _: Uuid) -> Result<Option<Enrollment>, RepositoryError> {
            Ok(self.0.lock().unwrap().enrollment.clone())
        }
        async fn account_email(&self, _: Uuid) -> Result<Option<String>, RepositoryError> {
            Ok(Some("a@exemplo.ao".into()))
        }
        async fn enroll(&self, _: Uuid, secret: &str) -> Result<(), RepositoryError> {
            self.0.lock().unwrap().enrollment = Some(Enrollment {
                secret: secret.into(),
                enabled: false,
            });
            Ok(())
        }
        async fn activate(
            &self,
            _: Uuid,
            step: i64,
            hashes: &[String],
        ) -> Result<(), RepositoryError> {
            self.set_codes(hashes);
            let mut s = self.0.lock().unwrap();
            s.last_step = Some(step);
            if let Some(e) = s.enrollment.as_mut() {
                e.enabled = true;
            }
            Ok(())
        }
        async fn disable(&self, _: Uuid) -> Result<(), RepositoryError> {
            *self.0.lock().unwrap() = State::default();
            Ok(())
        }
        async fn replace_backup_codes(
            &self,
            _: Uuid,
            hashes: &[String],
        ) -> Result<(), RepositoryError> {
            self.set_codes(hashes);
            Ok(())
        }
        async fn unused_backup_codes(&self, _: Uuid) -> Result<Vec<BackupCode>, RepositoryError> {
            let s = self.0.lock().unwrap();
            Ok(s.codes
                .iter()
                .filter(|(_, used)| !used)
                .map(|(c, _)| c.clone())
                .collect())
        }
        async fn advance_step(&self, _: Uuid, step: i64) -> Result<bool, RepositoryError> {
            let mut s = self.0.lock().unwrap();
            let advances = s.last_step.is_none_or(|last| last < step);
            if advances {
                s.last_step = Some(step);
            }
            Ok(advances)
        }
        async fn use_backup_code(&self, id: i64) -> Result<bool, RepositoryError> {
            let mut s = self.0.lock().unwrap();
            let code = s.codes.iter_mut().find(|(c, used)| c.id == id && !used);
            Ok(code.map(|c| c.1 = true).is_some())
        }
    }

    /// Cinco falhas por conta, como o servidor.
    #[derive(Default)]
    struct FakeGuard(Mutex<u32>);

    impl rules::AttemptGuard for FakeGuard {
        fn is_blocked(&self, _: Uuid) -> bool {
            *self.0.lock().unwrap() >= 5
        }
        fn record_failure(&self, _: Uuid) -> bool {
            let mut n = self.0.lock().unwrap();
            *n += 1;
            *n <= 5
        }
    }

    struct Policy(bool);

    #[async_trait::async_trait]
    impl rules::MfaPolicy for Policy {
        async fn is_required(&self, _: Uuid) -> Result<bool, RepositoryError> {
            Ok(self.0)
        }
    }

    type Service = MfaService<FakeRepo, FakeGuard, Policy, RecordingAuditSink>;

    fn service(org_requires_mfa: bool) -> Service {
        MfaService {
            repository: FakeRepo::default(),
            attempts: FakeGuard::default(),
            policy: Policy(org_requires_mfa),
            audit: RecordingAuditSink::default(),
        }
    }

    fn code(code: impl Into<String>) -> CodigoReq {
        CodigoReq { code: code.into() }
    }

    fn totp_of(secret: &str) -> String {
        let secret = rules::base32_decode(secret).unwrap();
        rules::totp(&secret, now(), rules::STEP_SECS, rules::DIGITS)
    }

    /// (segredo, código usado para activar, códigos de recuperação)
    async fn activated(s: &Service, who: Uuid) -> (String, Vec<String>) {
        let secret = s.enroll(who).await.unwrap().secret;
        let totp = totp_of(&secret);
        let codes = s.activate(who, code(totp.clone())).await.ok().unwrap();
        (totp, codes.backup_codes)
    }

    #[tokio::test]
    async fn no_code_works_twice() {
        let (s, who) = (service(false), Uuid::nil());
        let (totp, backup) = activated(&s, who).await;
        assert!(!s.consume_code(who, &totp).await.unwrap());
        assert!(s
            .consume_code(who, &backup[0].to_lowercase())
            .await
            .unwrap());
        assert!(!s.consume_code(who, &backup[0]).await.unwrap());
        assert_eq!(s.status(who).await.unwrap().backup_codes_left, 9);
    }

    #[tokio::test]
    async fn after_five_failures_even_the_right_code_is_refused() {
        let (s, who) = (service(false), Uuid::nil());
        let secret = s.enroll(who).await.unwrap().secret;
        for _ in 0..5 {
            let e = s.activate(who, code("abc")).await.err().unwrap();
            assert_eq!(e.code, "auth.unauthenticated");
        }
        let e = s.activate(who, code(totp_of(&secret))).await.err().unwrap();
        assert_eq!(e.code, "rate_limited");
        assert!(s.audit.entries().is_empty());
    }

    #[tokio::test]
    async fn the_last_factor_stays_and_the_refusal_spends_no_code() {
        let (s, who) = (service(true), Uuid::nil());
        let (_, backup) = activated(&s, who).await;
        let e = s.disable(who, code(&backup[0])).await.unwrap_err();
        assert_eq!(e.code, "security.last_factor_required");
        assert_eq!(s.status(who).await.unwrap().backup_codes_left, 10);
        assert!(
            s.enroll(who).await.is_err(),
            "não se troca um segredo activo"
        );
    }

    #[tokio::test]
    async fn regenerating_replaces_the_old_codes() {
        let (s, who) = (service(false), Uuid::nil());
        let e = s.regenerate_backup_codes(who).await.err().unwrap();
        assert_eq!(e.code, "mfa.not_enabled");
        let (_, old) = activated(&s, who).await;
        let new = s.regenerate_backup_codes(who).await.ok().unwrap();
        assert!(!s.consume_code(who, &old[0]).await.unwrap());
        s.disable(who, code(&new.backup_codes[0])).await.unwrap();
        assert!(!s.status(who).await.unwrap().enabled);
    }
}
