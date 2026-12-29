//! Casos de uso da conta SIP de uma organização e do registo dela.

use chrono::Utc;
use delonix_meet_core::{crypto::ct_eq, DomainError, ErrorKind};
use delonix_meet_domain::telephony::{
    ports::{gateway_name, PortError},
    routing::RoutingRepository,
    sip_account::{
        known_codecs, AccountUpdate, Observed, Reauthentication, Reauthenticator, SipAccount,
        SipAccountRepository, SipPlane, SipSecrets,
    },
    trunk as rules,
};
use delonix_meet_facade::{
    telephony_sip::{
        Channels, ComponentStatus, PutSipSettingsReq, Quality, RestartResp, RevealReq,
        RevealedCredentials, SipRegistration, SipSettings, TelephonySip, TrunkCounts,
    },
    telephony_trunk::Trunk,
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

/// Os troncos de uma organização, já com o estado medido.
#[async_trait::async_trait]
pub trait MeasuredTrunks: Send + Sync {
    async fn measured(&self, org: Uuid) -> Result<Vec<Trunk>, DomainError>;
}

pub struct TelephonySipService<R, K, V, P, T, G, A> {
    pub accounts: R,
    pub secrets: K,
    pub identity: V,
    pub plane: P,
    pub trunks: T,
    pub routing: G,
    pub audit: A,
}

/// A falha do servidor de media, como a API a diz.
#[must_use]
pub fn plane_error(e: PortError) -> DomainError {
    match e {
        PortError::NotConfigured(m) => DomainError::precondition(
            "telephony.not_configured",
            format!("a infraestrutura de voz não está configurada nesta instalação ({m})"),
        ),
        PortError::Unavailable(m) => DomainError::new(
            ErrorKind::Unavailable,
            "telephony.media_server_unavailable",
            format!("o servidor de media não respondeu: {m}"),
        ),
        PortError::Rejected(m) => DomainError::precondition("telephony.media_server_rejected", m),
        PortError::Protocol(m) => {
            DomainError::new(ErrorKind::Unavailable, "telephony.media_server_protocol", m)
        }
    }
}

fn filled(text: String) -> Option<String> {
    Some(text).filter(|t| !t.is_empty())
}

fn settings_dto(account: Option<SipAccount>) -> SipSettings {
    let Some(a) = account else {
        return SipSettings {
            configured: false,
            domain: None,
            sbc_host: None,
            transport: None,
            srtp: None,
            codecs: Vec::new(),
            username: None,
            password_configured: false,
            updated_at: None,
        };
    };
    SipSettings {
        configured: true,
        domain: Some(a.domain),
        sbc_host: filled(a.sbc_host),
        transport: Some(a.transport),
        srtp: Some(a.srtp),
        codecs: a.codecs,
        username: filled(a.username),
        password_configured: !a.password_sealed.is_empty(),
        updated_at: Some(a.updated_at),
    }
}

fn change_in_words(before: &SipSettings, after: &SipSettings, new_password: bool) -> String {
    format!(
        "domínio {:?}→{:?}; sbc {:?}→{:?}; transporte {:?}→{:?}; srtp {:?}→{:?}; codecs {:?}→{:?}; utilizador {:?}→{:?}{}",
        before.domain, after.domain, before.sbc_host, after.sbc_host,
        before.transport, after.transport, before.srtp, after.srtp,
        before.codecs, after.codecs, before.username, after.username,
        if new_password { "; password alterada" } else { "" }
    )
}

impl<R, K, V, P, T, G, A: AuditSink> TelephonySipService<R, K, V, P, T, G, A> {
    async fn record(&self, caller: &Caller, operation: &str, summary: String) {
        let actor = caller.user_id().to_string();
        let org = caller.org_id().to_string();
        let entry = AuditEntry::new(actor, operation, org.clone())
            .in_tenant(Some(org))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R, K, V: Reauthenticator, P, T, G, A: AuditSink> TelephonySipService<R, K, V, P, T, G, A> {
    /// Cada falha conta para o bloqueio e fica na auditoria.
    async fn reauthenticate(&self, caller: &Caller, req: &RevealReq) -> Result<(), DomainError> {
        let user = caller.user_id();
        if self.identity.is_blocked(user) {
            return Err(DomainError::new(
                ErrorKind::ResourceExhausted,
                "telephony.reauth_rate_limited",
                "demasiadas tentativas; volta a tentar daqui a alguns minutos",
            ));
        }
        let (password, code) = (req.password.as_deref(), req.mfa_code.as_deref());
        match self.identity.verify(user, password, code).await? {
            Reauthentication::Confirmed => Ok(()),
            Reauthentication::Impossible => Err(DomainError::forbidden(
                "telephony.reauth_unavailable",
            )
            .with_message(
                "a tua conta não tem password local nem MFA — activa o MFA para ver credenciais",
            )),
            Reauthentication::Denied => {
                self.identity.note_failure(user);
                let operation = "telephony.sip_credentials.reveal_denied";
                self.record(caller, operation, "reautenticação falhada".into())
                    .await;
                Err(DomainError::forbidden("telephony.reauth_failed")
                    .with_message("a reautenticação falhou"))
            }
        }
    }
}

impl<R, K, V, P, T, G, A> TelephonySipService<R, K, V, P, T, G, A>
where
    R: SipAccountRepository,
    K: SipSecrets,
{
    /// A password da conta `(domínio, utilizador)`, para o bordo autenticar a
    /// central. `None` em todas as recusas: quem pergunta não distingue «não
    /// existe» de «errou».
    pub async fn password_for_edge(
        &self,
        domain: &str,
        username: &str,
    ) -> Result<Option<String>, DomainError> {
        let (domain, username) = (domain.trim(), username.trim());
        if domain.is_empty() || username.is_empty() {
            return Ok(None);
        }
        let account = self.accounts.by_domain(domain).await?;
        let Some(account) = account.filter(|a| {
            !a.password_sealed.is_empty()
                && !a.username.is_empty()
                && ct_eq(a.username.as_bytes(), username.as_bytes())
        }) else {
            return Ok(None);
        };
        // Um segredo que não abre (chave rodada, linha corrompida) não autentica
        // ninguém — e não é um erro que o bordo confunda com «tenta outra vez».
        let opened = self.secrets.open(account.org_id, &account.password_sealed);
        if opened.is_err() {
            tracing::warn!(org_id = %account.org_id, "a password da conta SIP não abre — a central desta organização não se autentica");
        }
        Ok(opened.ok())
    }

    /// A organização dona de um domínio, se a conta dela estiver completa: uma
    /// conta incompleta não autenticou ninguém.
    pub async fn org_for_domain(&self, domain: &str) -> Result<Option<Uuid>, DomainError> {
        let account = self.accounts.by_domain(domain.trim()).await?;
        let complete = account.filter(|a| !a.username.is_empty() && !a.password_sealed.is_empty());
        Ok(complete.map(|a| a.org_id))
    }
}

impl<R, K, V, P, T, G, A> TelephonySip for TelephonySipService<R, K, V, P, T, G, A>
where
    R: SipAccountRepository,
    K: SipSecrets,
    V: Reauthenticator,
    P: SipPlane,
    T: MeasuredTrunks,
    G: RoutingRepository,
    A: AuditSink,
{
    async fn settings(&self, caller: &Caller) -> Result<SipSettings, DomainError> {
        Ok(settings_dto(self.accounts.get(caller.org_id()).await?))
    }

    async fn save(
        &self,
        caller: &Caller,
        req: PutSipSettingsReq,
    ) -> Result<SipSettings, DomainError> {
        let org_id = caller.org_id();
        let domain = rules::validate_host(&req.domain).map_err(|_| {
            DomainError::invalid(
                "telephony.invalid_domain",
                "domínio SIP inválido (sip.empresa.ao)",
            )
            .with_field("domain", "nome de host")
        })?;
        let sbc_host = match req.sbc_host.trim() {
            "" => String::new(),
            _ => rules::validate_host(&req.sbc_host)?,
        };
        let transport = rules::validate_transport(&req.transport)?;
        let srtp = rules::validate_srtp(&req.srtp)?;
        rules::validate_security(transport, srtp)?;
        let codecs = known_codecs(&req.codecs)?;
        rules::validate_credentials(&req.username, req.password.as_deref())?;
        let password_sealed = match req.password.as_deref() {
            None => None,
            Some("") => Some(String::new()),
            Some(password) => Some(self.secrets.seal(org_id, password)?),
        };
        let before = settings_dto(self.accounts.get(org_id).await?);
        let update = AccountUpdate {
            org_id,
            domain,
            sbc_host,
            transport: transport.into(),
            srtp: srtp.into(),
            codecs,
            username: req.username.trim().into(),
            password_sealed,
            updated_by: caller.user_id(),
        };
        self.accounts.save(&update).await?;
        let after = settings_dto(self.accounts.get(org_id).await?);
        let summary = change_in_words(&before, &after, req.password.is_some());
        self.record(caller, "telephony.sip_settings.updated", summary)
            .await;
        Ok(after)
    }

    async fn reveal(
        &self,
        caller: &Caller,
        req: RevealReq,
    ) -> Result<RevealedCredentials, DomainError> {
        self.reauthenticate(caller, &req).await?;
        let account = self.accounts.get(caller.org_id()).await?;
        let account = account
            .filter(|a| !a.password_sealed.is_empty())
            .ok_or_else(|| {
                DomainError::precondition(
                    "telephony.credentials_not_configured",
                    "não há credenciais SIP guardadas nesta organização",
                )
            })?;
        let password = self
            .secrets
            .open(account.org_id, &account.password_sealed)?;
        let summary = format!("utilizador SIP {}", account.username);
        self.record(caller, "telephony.sip_credentials.revealed", summary)
            .await;
        Ok(RevealedCredentials {
            domain: account.domain,
            username: account.username,
            password,
        })
    }

    async fn registration(&self, caller: &Caller) -> Result<SipRegistration, DomainError> {
        let org = caller.org_id();
        let settings = settings_dto(self.accounts.get(org).await?);
        let trunks = self.trunks.measured(org).await?;
        let snapshot = self.plane.snapshot().await;
        let quality = self.accounts.quality(org).await?;
        let having = |state: &str| trunks.iter().filter(|t| t.status.state == state).count();
        let (up, degraded, down) = (having("up"), having("degraded"), having("down"));
        let counts = TrunkCounts {
            total: trunks.len(),
            up,
            degraded,
            down,
            unknown: trunks.len() - up - degraded - down,
        };
        let enabled = trunks.iter().filter(|t| t.enabled);
        let measured = trunks.iter().filter_map(|t| t.status.channels_in_use);
        let channels = Channels {
            in_use: measured.map(u64::from).reduce(|a, b| a + b),
            max: enabled.map(|t| i64::from(t.max_channels)).sum(),
        };
        let configured = self.plane.is_configured();
        let measured_at = snapshot.as_ref().map_or_else(Utc::now, |s| s.measured_at);
        let (media, media_error, sbc, sbc_error) = match snapshot {
            Some(s) => (s.media, s.media_error, s.sbc, s.sbc_error),
            None => (None, None, None, None),
        };
        let observed = Observed {
            plane_configured: configured,
            account_configured: settings.configured,
            media_answers: media.is_some(),
            sbc_configured: self.plane.has_sbc(),
            sbc_answers: sbc.is_some(),
            trunks_down: down > 0,
            trunks_degraded: degraded > 0,
        };
        let (state, reasons) = observed.verdict();
        let sessions_active = media.as_ref().and_then(|m| m.sessions_active);
        let codecs_offered = media.as_ref().map(|m| m.codecs.clone());
        Ok(SipRegistration {
            state: state.into(),
            reasons: reasons.into_iter().map(Into::into).collect(),
            domain: settings.domain,
            sbc_host: settings.sbc_host,
            transport: settings.transport,
            srtp: settings.srtp,
            codecs_configured: settings.codecs,
            sbc: sbc.map(|s| ComponentStatus {
                software: s.software,
                version: s.version,
                uptime_secs: s.uptime_secs,
            }),
            sbc_error,
            media: media.map(|m| ComponentStatus {
                software: m.software,
                version: m.version,
                uptime_secs: m.uptime_secs,
            }),
            media_error: media_error.or_else(|| (!configured).then(|| "not_configured".into())),
            codecs_offered: codecs_offered.unwrap_or_default(),
            sessions_active,
            channels,
            trunks: counts,
            quality: Quality {
                jitter_ms: quality.jitter_ms,
                loss_pct: quality.loss_pct,
                mos: quality.mos,
                calls: quality.calls,
                window_hours: 24,
                reason: (quality.calls == 0).then(|| "no_calls_in_window".into()),
            },
            measured_at,
        })
    }

    async fn restart(&self, caller: &Caller) -> Result<RestartResp, DomainError> {
        if !self.plane.is_configured() {
            let missing = PortError::NotConfigured("sem TELEPHONY_ESL_ADDR".into());
            return Err(plane_error(missing));
        }
        let trunks = self.routing.trunks(caller.org_id()).await?;
        let enabled = trunks.iter().filter(|t| t.enabled);
        let gateways: Vec<String> = enabled.map(|t| gateway_name(t.id)).collect();
        let asked = self.plane.restart(&gateways).await;
        let outcome = match &asked {
            Ok(()) => "pedido aceite".to_string(),
            Err(e) => format!("falhou — {e}"),
        };
        let summary = format!("{} gateway(s): {outcome}", gateways.len());
        self.record(caller, "telephony.sip_registration.restarted", summary)
            .await;
        asked.map_err(plane_error)?;
        Ok(RestartResp {
            gateways: gateways.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::telephony::{
        cost::PricePoint,
        dial_plan::DialRule,
        ports::SipSnapshot,
        routing::{SavedPlan, Trunk as RoutedTrunk},
        sip_account::CallQuality,
    };
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);

    #[derive(Default)]
    struct Office {
        account: Mutex<Option<SipAccount>>,
        failures: Mutex<u32>,
        broken_keys: bool,
        no_way_to_prove: bool,
    }

    #[async_trait::async_trait]
    impl SipAccountRepository for &Office {
        async fn get(&self, org: Uuid) -> Result<Option<SipAccount>, DomainError> {
            let account = self.account.lock().unwrap().clone();
            Ok(account.filter(|a| a.org_id == org))
        }
        async fn save(&self, u: &AccountUpdate) -> Result<(), DomainError> {
            let mut account = self.account.lock().unwrap();
            let kept = account.as_ref().map(|a| a.password_sealed.clone());
            *account = Some(SipAccount {
                org_id: u.org_id,
                domain: u.domain.clone(),
                sbc_host: u.sbc_host.clone(),
                transport: u.transport.clone(),
                srtp: u.srtp.clone(),
                codecs: u.codecs.clone(),
                username: u.username.clone(),
                password_sealed: u.password_sealed.clone().or(kept).unwrap_or_default(),
                updated_at: Utc::now(),
            });
            Ok(())
        }
        async fn by_domain(&self, domain: &str) -> Result<Option<SipAccount>, DomainError> {
            let account = self.account.lock().unwrap().clone();
            Ok(account.filter(|a| a.domain.eq_ignore_ascii_case(domain)))
        }
        async fn quality(&self, _: Uuid) -> Result<CallQuality, DomainError> {
            Ok(CallQuality::default())
        }
    }

    impl SipSecrets for &Office {
        fn seal(&self, _: Uuid, plain: &str) -> Result<String, DomainError> {
            Ok(plain.chars().rev().collect())
        }
        fn open(&self, _: Uuid, sealed: &str) -> Result<String, DomainError> {
            match self.broken_keys {
                true => Err(DomainError::internal("chave retirada")),
                false => Ok(sealed.chars().rev().collect()),
            }
        }
    }

    #[async_trait::async_trait]
    impl Reauthenticator for &Office {
        fn is_blocked(&self, _: Uuid) -> bool {
            *self.failures.lock().unwrap() >= 2
        }
        fn note_failure(&self, _: Uuid) {
            *self.failures.lock().unwrap() += 1;
        }
        async fn verify(
            &self,
            _: Uuid,
            password: Option<&str>,
            _: Option<&str>,
        ) -> Result<Reauthentication, DomainError> {
            Ok(match password {
                _ if self.no_way_to_prove => Reauthentication::Impossible,
                Some("minha") => Reauthentication::Confirmed,
                _ => Reauthentication::Denied,
            })
        }
    }

    #[async_trait::async_trait]
    impl SipPlane for &Office {
        fn is_configured(&self) -> bool {
            false
        }
        fn has_sbc(&self) -> bool {
            false
        }
        async fn snapshot(&self) -> Option<SipSnapshot> {
            None
        }
        async fn restart(&self, _: &[String]) -> Result<(), PortError> {
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl MeasuredTrunks for &Office {
        async fn measured(&self, _: Uuid) -> Result<Vec<Trunk>, DomainError> {
            Ok(vec![])
        }
    }

    #[async_trait::async_trait]
    impl RoutingRepository for &Office {
        async fn trunks(&self, _: Uuid) -> Result<Vec<RoutedTrunk>, DomainError> {
            Ok(vec![])
        }
        async fn plan(&self, _: Uuid) -> Result<SavedPlan, DomainError> {
            Ok(SavedPlan::default())
        }
        async fn replace_plan(&self, _: Uuid, _: Uuid, _: &[DialRule]) -> Result<(), DomainError> {
            Ok(())
        }
        async fn trunk_prices(&self, _: Uuid) -> Result<Vec<PricePoint>, DomainError> {
            Ok(vec![])
        }
    }

    type O<'a> = &'a Office;
    type Tested<'a> =
        TelephonySipService<O<'a>, O<'a>, O<'a>, O<'a>, O<'a>, O<'a>, RecordingAuditSink>;

    fn service(office: &Office) -> Tested<'_> {
        TelephonySipService {
            accounts: office,
            secrets: office,
            identity: office,
            plane: office,
            trunks: office,
            routing: office,
            audit: RecordingAuditSink::default(),
        }
    }

    fn admin() -> Caller {
        Caller::verified(Uuid::from_u128(7), ORG)
    }

    fn settings(password: Option<&str>) -> PutSipSettingsReq {
        PutSipSettingsReq {
            domain: "SIP.empresa.ao".into(),
            sbc_host: String::new(),
            transport: "tls".into(),
            srtp: "mandatory".into(),
            codecs: vec!["opus".into()],
            username: "central".into(),
            password: password.map(Into::into),
        }
    }

    fn proof(password: &str) -> RevealReq {
        RevealReq {
            password: Some(password.into()),
            mfa_code: None,
        }
    }

    #[tokio::test]
    async fn the_password_is_kept_and_never_reaches_the_trail() {
        let office = Office::default();
        let svc = service(&office);
        svc.save(&admin(), settings(Some("segredo"))).await.unwrap();
        // Sem password no pedido, fica a que lá está.
        let after = svc.save(&admin(), settings(None)).await.unwrap();
        assert!(after.password_configured);
        let shown = svc.reveal(&admin(), proof("minha")).await.ok().unwrap();
        assert_eq!(shown.password, "segredo");
        let trail = format!("{:?}", svc.audit.entries());
        assert!(!trail.contains("segredo") && !trail.contains("odreges"));
        assert!(trail.contains("telephony.sip_credentials.revealed"));
    }

    #[tokio::test]
    async fn failed_proofs_leave_a_trail_and_then_block_even_the_right_one() {
        let office = Office::default();
        let svc = service(&office);
        svc.save(&admin(), settings(Some("segredo"))).await.unwrap();
        for _ in 0..2 {
            let denied = svc.reveal(&admin(), proof("errada")).await;
            assert_eq!(denied.err().unwrap().code, "telephony.reauth_failed");
        }
        let blocked = svc.reveal(&admin(), proof("minha")).await;
        assert_eq!(blocked.err().unwrap().code, "telephony.reauth_rate_limited");
        assert_eq!(svc.audit.entries().len(), 3);
    }

    #[tokio::test]
    async fn an_account_that_cannot_prove_itself_is_told_so() {
        let office = Office {
            no_way_to_prove: true,
            ..Office::default()
        };
        let refused = service(&office).reveal(&admin(), proof("minha")).await;
        assert_eq!(refused.err().unwrap().code, "telephony.reauth_unavailable");
        assert_eq!(*office.failures.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn the_edge_gets_the_password_of_the_exact_account_only() {
        let office = Office::default();
        let svc = service(&office);
        svc.save(&admin(), settings(Some("segredo"))).await.unwrap();
        let found = svc.password_for_edge("Sip.Empresa.ao", "central").await;
        assert_eq!(found.unwrap().as_deref(), Some("segredo"));
        for (domain, user) in [("sip.empresa.ao", "outra"), ("x.ao", "central"), ("", "")] {
            assert_eq!(svc.password_for_edge(domain, user).await.unwrap(), None);
        }
        assert_eq!(
            svc.org_for_domain("sip.empresa.ao").await.unwrap(),
            Some(ORG)
        );
        svc.save(&admin(), settings(Some(""))).await.unwrap();
        assert_eq!(svc.org_for_domain("sip.empresa.ao").await.unwrap(), None);
        let gone = svc.password_for_edge("sip.empresa.ao", "central").await;
        assert_eq!(gone.unwrap(), None);
    }

    #[tokio::test]
    async fn a_password_that_does_not_open_authenticates_nobody() {
        let office = Office {
            broken_keys: true,
            ..Office::default()
        };
        let svc = service(&office);
        svc.save(&admin(), settings(Some("segredo"))).await.unwrap();
        let found = svc.password_for_edge("sip.empresa.ao", "central").await;
        assert_eq!(found.unwrap(), None);
    }

    #[tokio::test]
    async fn without_a_media_server_the_restart_says_so() {
        let office = Office::default();
        let svc = service(&office);
        let refused = svc.restart(&admin()).await;
        assert_eq!(refused.err().unwrap().code, "telephony.not_configured");
        let seen = svc.registration(&admin()).await.ok().unwrap();
        assert_eq!(seen.state, "not_configured");
        assert_eq!(seen.media_error.as_deref(), Some("not_configured"));
    }
}
