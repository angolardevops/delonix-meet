//! A verificação do PIN de um ramal, pedida por uma chamada (R276, R279).

use delonix_meet_core::DomainError;
use delonix_meet_domain::telephony::extension_pin::{
    CallOrigin, ExtensionPeople, OriginCharge, PinAttempt, PinCheck, PinCheckRepository,
    PinVerifier, EXTENSION_THROTTLE,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct PinCheckService<R, P, V, A> {
    pub pins: R,
    pub people: P,
    pub verifier: V,
    pub audit: A,
}

impl<R, P, V, A> PinCheckService<R, P, V, A>
where
    R: PinCheckRepository,
    P: ExtensionPeople,
    V: PinVerifier,
    A: AuditSink,
{
    /// O actor é o de SISTEMA (`Uuid::nil()`): quem falhou é quem ligou, e esse
    /// não se conhece. Atribuir a falha à pessoa do ramal punha a VÍTIMA como
    /// autora na trilha. O ramal e a origem vão no texto; o PIN tentado, NUNCA.
    async fn record(&self, org: Option<Uuid>, operation: &str, summary: String) {
        let entry = AuditEntry::new(Uuid::nil().to_string(), operation, "extension")
            .in_tenant(org.map(|o| o.to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }

    fn refuse_like_a_wrong_pin(&self, pin: &str) -> PinCheck {
        self.verifier.burn(pin);
        PinCheck::Invalid
    }

    /// A verificação vinda de uma chamada: o travão por ORIGEM primeiro, depois o
    /// ramal (R279).
    ///
    /// 1. Cobra-se uma falha à origem (`charge_origin`). Travada, a resposta é
    ///    `OriginLocked` e nem a organização nem o ramal são lidos: uma origem
    ///    abusiva não gasta tentativas de ninguém.
    /// 2. A organização é a do domínio; um domínio que não é de ninguém é um PIN
    ///    errado (e a falha fica cobrada à origem).
    /// 3. O ramal ([`Self::verify`]), com o seu próprio contador.
    /// 4. Um acerto devolve à origem a falha cobrada.
    ///
    /// Como a origem trava à terceira falha e o ramal à quinta, a mesma origem
    /// não bloqueia o ramal de ninguém — nem falhando em muitos ramais.
    pub async fn verify_from_call(
        &self,
        org: Option<Uuid>,
        extension: &str,
        pin: &str,
        origin: &CallOrigin,
    ) -> Result<PinCheck, DomainError> {
        let key = origin.key();
        if let Err(e) = self.pins.forget_stale_origins().await {
            tracing::warn!(error = %e, "limpeza das origens de PIN falhou");
        }
        let lock = match self.pins.charge_origin(&key).await? {
            OriginCharge::Locked(retry_after_secs) => {
                tracing::warn!(origem = %origin.describe(), "PIN de ramal: origem travada — nada verificado");
                return Ok(PinCheck::OriginLocked { retry_after_secs });
            }
            OriginCharge::Charged { lock } => lock,
        };
        let check = match org {
            Some(org) => self.verify(org, extension, pin, origin).await?,
            None => self.refuse_like_a_wrong_pin(pin),
        };
        if matches!(check, PinCheck::Valid { .. }) {
            self.pins.refund_origin(&key, lock.as_ref()).await?;
        } else if let Some(lock) = lock {
            tracing::warn!(origem = %origin.describe(), "PIN de ramal: origem travada por falhas");
            let summary = format!(
                "{} — {} min (bloqueio n.º {}) — ramal {extension}",
                origin.describe(),
                lock.secs / 60,
                lock.level
            );
            self.record(org, "ramal.origem_travada", summary).await;
        }
        Ok(check)
    }

    /// Verifica o PIN de um ramal ACTIVO. As falhas contam-se numa janela e
    /// bloqueiam à quinta, com duração crescente (`EXTENSION_THROTTLE`).
    async fn verify(
        &self,
        org: Uuid,
        extension: &str,
        pin: &str,
        origin: &CallOrigin,
    ) -> Result<PinCheck, DomainError> {
        // O ramal de uma pessoa arquivada não identifica ninguém. Vê-se ANTES
        // de prender a linha, para não segurar duas ligações à base.
        let Some(owner) = self.pins.owner(org, extension).await? else {
            return Ok(self.refuse_like_a_wrong_pin(pin));
        };
        if let Some(member) = owner {
            if !self.people.is_active(org, member).await? {
                return Ok(self.refuse_like_a_wrong_pin(pin));
            }
        }
        let matches = |hash: &str| self.verifier.matches(pin, hash);
        let failed = match self.pins.attempt(org, extension, &matches).await? {
            PinAttempt::Gone => return Ok(self.refuse_like_a_wrong_pin(pin)),
            PinAttempt::Locked(retry_after_secs) => {
                self.verifier.burn(pin);
                return Ok(PinCheck::Locked { retry_after_secs });
            }
            PinAttempt::NotSet => {
                self.verifier.burn(pin);
                return Ok(PinCheck::NotSet);
            }
            PinAttempt::Valid {
                extension_id,
                member_id,
                display_name,
            } => {
                return Ok(PinCheck::Valid {
                    extension_id,
                    member_id,
                    display_name,
                })
            }
            PinAttempt::Failed(after) => after,
        };
        let from = origin.describe();
        let summary = format!(
            "ramal {extension} — tentativa {} de {} — {from}",
            failed.attempt, EXTENSION_THROTTLE.max_failures
        );
        self.record(Some(org), "ramal.pin_falhado", summary).await;
        let Some(retry_after_secs) = failed.lock_secs else {
            return Ok(PinCheck::Invalid);
        };
        tracing::warn!(org_id = %org, ramal = %extension, nivel = failed.lock_level, "PIN de ramal bloqueado por falhas");
        let summary = format!(
            "ramal {extension} — {} min (bloqueio n.º {}) — {from}",
            retry_after_secs / 60,
            failed.lock_level
        );
        self.record(Some(org), "ramal.pin_bloqueado", summary).await;
        Ok(PinCheck::Locked { retry_after_secs })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::telephony::extension_pin::{
        AfterFailure, Counter, OriginLock, PinMatcher, ORIGIN_THROTTLE,
    };
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };

    const ORG: Uuid = Uuid::from_u128(1);
    const EXT: Uuid = Uuid::from_u128(5);
    const ANA: Uuid = Uuid::from_u128(7);
    const GONE: Uuid = Uuid::from_u128(8);

    /// Dois ramais (1001 da Ana, 1002 de quem saiu), com o relógio parado.
    #[derive(Default)]
    struct Switchboard {
        origin: Mutex<Counter>,
        extension: Mutex<Counter>,
        burnt: AtomicUsize,
        touched: AtomicUsize,
    }

    fn apply(counter: &mut Counter, after: &AfterFailure) {
        counter.failures = after.failures;
        counter.window_age_secs = Some(0);
        counter.lock_level = after.lock_level;
        counter.lock_ended_secs_ago = after.lock_secs.map(|s| -s);
    }

    #[async_trait::async_trait]
    impl PinCheckRepository for &Switchboard {
        async fn forget_stale_origins(&self) -> Result<(), DomainError> {
            Err(DomainError::internal("não é preciso para verificar"))
        }
        async fn charge_origin(&self, _: &str) -> Result<OriginCharge, DomainError> {
            let mut counter = self.origin.lock().unwrap();
            if let Some(secs) = ORIGIN_THROTTLE.locked_for(&counter) {
                return Ok(OriginCharge::Locked(secs));
            }
            let after = ORIGIN_THROTTLE.after_failure(&counter);
            apply(&mut counter, &after);
            let lock = after.lock_secs.map(|secs| OriginLock {
                secs,
                level: after.lock_level,
                prev_window_started_at: None,
                prev_locked_until: None,
            });
            Ok(OriginCharge::Charged { lock })
        }
        async fn refund_origin(
            &self,
            _: &str,
            lock: Option<&OriginLock>,
        ) -> Result<(), DomainError> {
            let mut counter = self.origin.lock().unwrap();
            match lock {
                None => counter.failures -= 1,
                Some(_) => {
                    counter.failures = ORIGIN_THROTTLE.max_failures - 1;
                    counter.lock_level -= 1;
                    counter.lock_ended_secs_ago = None;
                }
            }
            Ok(())
        }
        async fn owner(&self, _: Uuid, ext: &str) -> Result<Option<Option<Uuid>>, DomainError> {
            Ok(match ext {
                "1001" => Some(Some(ANA)),
                "1002" => Some(Some(GONE)),
                _ => None,
            })
        }
        async fn attempt(
            &self,
            _: Uuid,
            _: &str,
            matches: PinMatcher<'_>,
        ) -> Result<PinAttempt, DomainError> {
            self.touched.fetch_add(1, Ordering::SeqCst);
            let mut counter = self.extension.lock().unwrap();
            if let Some(secs) = EXTENSION_THROTTLE.locked_for(&counter) {
                return Ok(PinAttempt::Locked(secs));
            }
            if matches("482913") {
                return Ok(PinAttempt::Valid {
                    extension_id: EXT,
                    member_id: Some(ANA),
                    display_name: "Ana".into(),
                });
            }
            let after = EXTENSION_THROTTLE.after_failure(&counter);
            apply(&mut counter, &after);
            Ok(PinAttempt::Failed(after))
        }
    }

    #[async_trait::async_trait]
    impl ExtensionPeople for &Switchboard {
        async fn is_active(&self, _: Uuid, member: Uuid) -> Result<bool, DomainError> {
            Ok(member == ANA)
        }
    }

    impl PinVerifier for &Switchboard {
        fn matches(&self, pin: &str, hash: &str) -> bool {
            pin == hash
        }
        fn burn(&self, _: &str) {
            self.burnt.fetch_add(1, Ordering::SeqCst);
        }
    }

    type Service<'a> =
        PinCheckService<&'a Switchboard, &'a Switchboard, &'a Switchboard, RecordingAuditSink>;

    fn service(board: &Switchboard) -> Service<'_> {
        PinCheckService {
            pins: board,
            people: board,
            verifier: board,
            audit: RecordingAuditSink::default(),
        }
    }

    async fn call(svc: &Service<'_>, org: Option<Uuid>, ext: &str, pin: &str) -> PinCheck {
        let origin = CallOrigin {
            caller_number: "+244923000111".into(),
            network_ip: "10.0.0.9".into(),
        };
        let check = svc.verify_from_call(org, ext, pin, &origin).await;
        check.unwrap()
    }

    #[tokio::test]
    async fn a_right_pin_gives_back_the_failure_it_was_charged() {
        let board = Switchboard::default();
        let svc = service(&board);
        call(&svc, Some(ORG), "1001", "739105").await;
        call(&svc, Some(ORG), "1001", "739106").await;
        let ok = call(&svc, Some(ORG), "1001", "482913").await;
        assert!(matches!(ok, PinCheck::Valid { member_id, .. } if member_id == Some(ANA)));
        // Só devolve a SUA: a falha seguinte trava na mesma.
        assert_eq!(board.origin.lock().unwrap().failures, 2);
        call(&svc, Some(ORG), "1001", "739107").await;
        let locked = call(&svc, Some(ORG), "1001", "482913").await;
        assert!(matches!(locked, PinCheck::OriginLocked { .. }));
    }

    #[tokio::test]
    async fn a_locked_origin_never_reaches_an_extension() {
        let board = Switchboard::default();
        let svc = service(&board);
        for _ in 0..3 {
            let wrong = call(&svc, Some(ORG), "1001", "739105").await;
            assert_eq!(wrong, PinCheck::Invalid);
        }
        let touched = board.touched.load(Ordering::SeqCst);
        let burnt = board.burnt.load(Ordering::SeqCst);
        let locked = call(&svc, Some(ORG), "1001", "482913").await;
        assert!(matches!(locked, PinCheck::OriginLocked { .. }));
        assert_eq!(board.touched.load(Ordering::SeqCst), touched);
        assert_eq!(board.burnt.load(Ordering::SeqCst), burnt);
        let trail = format!("{:?}", svc.audit.entries());
        assert!(trail.contains("ramal.origem_travada") && trail.contains("+244923000111"));
        assert!(!trail.contains("739105"), "o PIN tentado nunca entra");
        assert!(!trail.contains(&ANA.to_string()), "a vítima não é a autora");
    }

    #[tokio::test]
    async fn what_does_not_exist_costs_and_answers_like_a_wrong_pin() {
        for (org, ext) in [(None, "1001"), (Some(ORG), "1999"), (Some(ORG), "1002")] {
            let board = Switchboard::default();
            let check = call(&service(&board), org, ext, "482913").await;
            assert_eq!(check, PinCheck::Invalid, "{ext}");
            assert_eq!(board.burnt.load(Ordering::SeqCst), 1, "{ext}");
            assert_eq!(board.touched.load(Ordering::SeqCst), 0, "{ext}");
        }
    }

    #[tokio::test]
    async fn the_fifth_failure_locks_the_extension_even_for_its_owner() {
        let board = Switchboard::default();
        let svc = service(&board);
        for n in 1..=5 {
            *board.origin.lock().unwrap() = Counter::default();
            let check = call(&svc, Some(ORG), "1001", "739105").await;
            assert_eq!(matches!(check, PinCheck::Locked { .. }), n == 5);
        }
        *board.origin.lock().unwrap() = Counter::default();
        let burnt = board.burnt.load(Ordering::SeqCst);
        let check = call(&svc, Some(ORG), "1001", "482913").await;
        assert!(matches!(check, PinCheck::Locked { .. }));
        assert_eq!(board.burnt.load(Ordering::SeqCst), burnt + 1);
        let trail = format!("{:?}", svc.audit.entries());
        assert!(trail.contains("tentativa 5 de 5") && trail.contains("ramal.pin_bloqueado"));
    }
}
