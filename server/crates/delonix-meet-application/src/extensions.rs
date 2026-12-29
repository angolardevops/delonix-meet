//! Casos de uso dos ramais de uma organização.

use delonix_meet_core::DomainError;
use delonix_meet_domain::{
    identity::own_account::not_found,
    telephony::{
        extension::SipServer,
        extension_pin::free_numbers,
        extension_registry::{
            ensure_range, ensure_recognisable, label, ExtensionRecord, ExtensionRepository,
            Inserted, NewExtension, NumberRange, NumberingPolicy, SipCredentials, SipPassword,
            Workforce,
        },
    },
};
use delonix_meet_facade::{
    extensions::{
        AssignMissingResp, AssignedExtension, CreateExtensionReq, CreatedExtension, ExtensionRange,
        Extensions, PutExtensionRangeReq, SipServerInfo, UpdateExtensionReq, VoiceExtensionInfo,
    },
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink, IdGenerator};
use std::collections::HashSet;
use uuid::Uuid;

/// Quantos ramais uma chamada de `assign_missing` cria no máximo. Cada um custa
/// um Argon2: sem tecto, uma organização grande segurava o pedido — e um núcleo
/// — durante dezenas de segundos. Quem chama repete enquanto houver por servir.
const ASSIGN_BATCH: usize = 100;
/// Contas SIP tentadas: com 64 bits aleatórios, repetir é quase impossível.
const ACCOUNT_ATTEMPTS: usize = 5;

pub struct ExtensionService<R, C, W, I, A> {
    pub extensions: R,
    pub credentials: C,
    pub workforce: W,
    pub policy: NumberingPolicy,
    pub ids: I,
    pub audit: A,
}

/// O que a atribuição automática fez a quem entrou.
#[derive(Debug, PartialEq, Eq)]
pub enum JoinAssignment {
    /// Desligada, a pessoa não ocupa lugar, ou já tinha ramal.
    Skipped,
    Assigned(String),
    RangeExhausted,
}

enum Given {
    Extension(Uuid, String),
    MemberHasOne,
    RangeExhausted,
}

fn server_dto(server: &SipServer) -> SipServerInfo {
    SipServerInfo {
        host: server.host().into(),
        port: server.port(),
        transport: server.transport().as_str().into(),
        uri: server.proxy_uri(),
    }
}

fn range_dto(range: NumberRange) -> ExtensionRange {
    ExtensionRange {
        range_start: range.start,
        range_end: range.end,
        auto_assign_on_join: range.auto_assign_on_join,
    }
}

impl<R, C, W, I, A> ExtensionService<R, C, W, I, A> {
    /// O número de acesso e o endereço do servidor vêm da configuração.
    fn dto(&self, e: ExtensionRecord) -> VoiceExtensionInfo {
        VoiceExtensionInfo {
            meeting_access_number: self.policy.meeting_access_number.clone(),
            sip_server: self.policy.sip_server.as_ref().map(server_dto),
            id: e.id,
            org_id: e.org_id,
            member_id: e.member_id,
            member_username: e.member_username,
            member_email: e.member_email,
            extension: e.extension,
            sip_username: e.sip_username,
            label: e.label,
            active: e.active,
            created_at: e.created_at,
            pin_state: e.pin_state,
        }
    }
}

impl<R, C, W, I, A> ExtensionService<R, C, W, I, A>
where
    R: ExtensionRepository,
    C: SipCredentials,
    W: Workforce,
    I: IdGenerator,
    A: AuditSink,
{
    async fn record(&self, actor: Uuid, org: Uuid, operation: &str, summary: &str) {
        let entry = AuditEntry::new(actor.to_string(), operation, org.to_string())
            .in_tenant(Some(org.to_string()))
            .with_detail("summary", summary.to_string())
            .redacted();
        let _ = self.audit.record(&entry).await;
    }

    async fn found(&self, org: Uuid, id: Uuid) -> Result<ExtensionRecord, DomainError> {
        self.extensions.get(org, id).await?.ok_or_else(not_found)
    }

    async fn range_of(&self, org: Uuid) -> Result<NumberRange, DomainError> {
        Ok(self.extensions.range(org).await?.unwrap_or_default())
    }

    /// O ÚNICO sítio que grava um ramal. O número e a pessoa já vêm validados.
    async fn insert(
        &self,
        org_id: Uuid,
        domain: &str,
        member_id: Option<Uuid>,
        (extension, label): (&str, &str),
        password: &SipPassword,
    ) -> Result<(Uuid, Inserted), DomainError> {
        for _ in 0..ACCOUNT_ATTEMPTS {
            // O id nasce aqui: é ele que amarra o HA1 cifrado a ESTE ramal.
            let id = Uuid::from_bytes(self.ids.new_id().0);
            let account = self.credentials.new_account();
            let sealed = self.credentials.seal_ha1(id, &account, domain, password)?;
            let new = NewExtension {
                id,
                org_id,
                member_id,
                extension: extension.into(),
                label: label.into(),
                sip_username: account,
                password_hash: password.hash.clone(),
                ha1_sealed: sealed,
            };
            match self.extensions.insert(&new).await? {
                Inserted::AccountTaken => {}
                outcome => return Ok((id, outcome)),
            }
        }
        Err(DomainError::internal("não foi possível gerar o AOR SIP"))
    }

    /// O primeiro número livre que ninguém apanhe entretanto.
    async fn give_next(
        &self,
        org: Uuid,
        domain: &str,
        member: Uuid,
        free: &mut (impl Iterator<Item = String> + Send),
    ) -> Result<Given, DomainError> {
        // Intervalo esgotado: nem se paga o Argon2.
        let Some(mut number) = free.next() else {
            return Ok(Given::RangeExhausted);
        };
        let password = self.credentials.new_password()?;
        loop {
            let place = (number.as_str(), "");
            let tried = self.insert(org, domain, Some(member), place, &password);
            match tried.await? {
                (id, Inserted::Created) => return Ok(Given::Extension(id, number)),
                (_, Inserted::MemberHasOne) => return Ok(Given::MemberHasOne),
                (_, Inserted::NumberTaken | Inserted::AccountTaken) => {}
            }
            match free.next() {
                Some(next) => number = next,
                None => return Ok(Given::RangeExhausted),
            }
        }
    }

    /// Os números que não se dão, e quem já tem um.
    async fn in_use(&self, org: Uuid) -> Result<(HashSet<String>, HashSet<Uuid>), DomainError> {
        let existing = self.extensions.numbers(org).await?;
        let holders = existing.iter().filter_map(|(_, member)| *member).collect();
        let mut taken: HashSet<String> = existing.into_iter().map(|(n, _)| n).collect();
        taken.extend(self.policy.emergency_numbers.iter().cloned());
        Ok((taken, holders))
    }

    /// Dá um ramal a quem ACABOU de entrar, se a organização o quiser (R278).
    /// Idempotente. Quem chama nunca deixa a entrada falhar por isto.
    pub async fn assign_on_join(
        &self,
        org: Uuid,
        user: Uuid,
    ) -> Result<JoinAssignment, DomainError> {
        let range = self.range_of(org).await?;
        if !range.auto_assign_on_join || !self.workforce.holds_seat(org, user).await? {
            return Ok(JoinAssignment::Skipped);
        }
        let (taken, holders) = self.in_use(org).await?;
        if holders.contains(&user) {
            return Ok(JoinAssignment::Skipped);
        }
        let domain = self.credentials.domain(org).await?;
        let access = &self.policy.meeting_access_number;
        let mut free = free_numbers(range.start, range.end, &taken, access);
        // Actor de sistema: ninguém pediu este ramal, foi a regra da organização.
        let system = Uuid::nil();
        match self.give_next(org, &domain, user, &mut free).await? {
            Given::MemberHasOne => Ok(JoinAssignment::Skipped),
            Given::Extension(_, number) => {
                let summary = format!("{number} → {user}");
                self.record(system, org, "ramal.atribuido_ao_entrar", &summary)
                    .await;
                Ok(JoinAssignment::Assigned(number))
            }
            Given::RangeExhausted => {
                let summary = format!("intervalo esgotado → {user}");
                let operation = "ramal.atribuicao_automatica_falhou";
                self.record(system, org, operation, &summary).await;
                Ok(JoinAssignment::RangeExhausted)
            }
        }
    }
}

impl<R, C, W, I, A> Extensions for ExtensionService<R, C, W, I, A>
where
    R: ExtensionRepository,
    C: SipCredentials,
    W: Workforce,
    I: IdGenerator,
    A: AuditSink,
{
    async fn list(&self, caller: &Caller) -> Result<Vec<VoiceExtensionInfo>, DomainError> {
        let all = self.extensions.list(caller.org_id()).await?;
        Ok(all.into_iter().map(|e| self.dto(e)).collect())
    }

    async fn create(
        &self,
        caller: &Caller,
        req: CreateExtensionReq,
    ) -> Result<CreatedExtension, DomainError> {
        let org = caller.org_id();
        let number = req.extension.trim();
        self.policy.ensure_assignable(number)?;
        if let Some(member) = req.member_id {
            if !self.workforce.is_member(org, member).await? {
                return Err(DomainError::invalid(
                    "invalid_argument",
                    "o membro não pertence a esta organização",
                ));
            }
        }
        let label = label(req.label.as_deref().unwrap_or(""));
        ensure_recognisable(req.member_id, &label)?;
        let sip_domain = self.credentials.domain(org).await?;
        let password = self.credentials.new_password()?;
        let place = (number, label.as_str());
        let inserted = self.insert(org, &sip_domain, req.member_id, place, &password);
        let taken = |message| Err(DomainError::conflict("conflict", message));
        let id = match inserted.await? {
            (id, Inserted::Created) => id,
            (_, Inserted::MemberHasOne) => return taken("este membro já tem um ramal atribuído"),
            _ => return taken("já existe um ramal com esse número nesta organização"),
        };
        let extension = self.dto(self.found(org, id).await?);
        let summary = format!("{} ({})", extension.extension, extension.sip_username);
        self.record(caller.user_id(), org, "ramal.criado", &summary)
            .await;
        Ok(CreatedExtension {
            extension,
            sip_password: password.plain,
            sip_domain,
        })
    }

    async fn update(
        &self,
        caller: &Caller,
        id: Uuid,
        req: UpdateExtensionReq,
    ) -> Result<VoiceExtensionInfo, DomainError> {
        let org = caller.org_id();
        let now = self.found(org, id).await?;
        let label = req.label.as_deref().map(label);
        if let Some(label) = &label {
            ensure_recognisable(now.member_id, label)?;
        }
        let change = self
            .extensions
            .update(org, id, label.as_deref(), req.active);
        change.await?;
        let after = self.found(org, id).await?;
        let actor = caller.user_id();
        self.record(actor, org, "ramal.atualizado", &after.extension)
            .await;
        Ok(self.dto(after))
    }

    async fn regenerate_password(
        &self,
        caller: &Caller,
        id: Uuid,
    ) -> Result<CreatedExtension, DomainError> {
        let org = caller.org_id();
        let extension = self.found(org, id).await?;
        let sip_domain = self.credentials.domain(org).await?;
        let password = self.credentials.new_password()?;
        let account = &extension.sip_username;
        let sealed = self
            .credentials
            .seal_ha1(id, account, &sip_domain, &password)?;
        self.extensions
            .replace_password(org, id, &password.hash, &sealed)
            .await?;
        let (actor, number) = (caller.user_id(), &extension.extension);
        self.record(actor, org, "ramal.password_regenerada", number)
            .await;
        Ok(CreatedExtension {
            extension: self.dto(extension),
            sip_password: password.plain,
            sip_domain,
        })
    }

    async fn delete(&self, caller: &Caller, id: Uuid) -> Result<(), DomainError> {
        let org = caller.org_id();
        let gone = self.found(org, id).await?;
        self.extensions.delete(org, id).await?;
        let actor = caller.user_id();
        self.record(actor, org, "ramal.apagado", &gone.extension)
            .await;
        Ok(())
    }

    async fn range(&self, caller: &Caller) -> Result<ExtensionRange, DomainError> {
        Ok(range_dto(self.range_of(caller.org_id()).await?))
    }

    async fn set_range(
        &self,
        caller: &Caller,
        req: PutExtensionRangeReq,
    ) -> Result<ExtensionRange, DomainError> {
        let (org, start, end) = (caller.org_id(), req.range_start, req.range_end);
        ensure_range(start, end)?;
        let saved = self
            .extensions
            .save_range(org, start, end, req.auto_assign_on_join);
        let auto_assign_on_join = saved.await?;
        let on = if auto_assign_on_join {
            "ligado"
        } else {
            "desligado"
        };
        let summary = format!("{start}–{end}; ramal automático ao entrar: {on}");
        let actor = caller.user_id();
        self.record(actor, org, "ramal.intervalo_alterado", &summary)
            .await;
        Ok(ExtensionRange {
            range_start: start,
            range_end: end,
            auto_assign_on_join,
        })
    }

    async fn assign_missing(&self, caller: &Caller) -> Result<AssignMissingResp, DomainError> {
        let org = caller.org_id();
        let range = self.range_of(org).await?;
        let people = self.workforce.active_people(org).await?;
        let (taken, holders) = self.in_use(org).await?;
        let total = people.len();
        let missing: Vec<_> = people
            .into_iter()
            .filter(|(id, _)| !holders.contains(id))
            .collect();
        let already_assigned = total - missing.len();
        let domain = self.credentials.domain(org).await?;
        let access = &self.policy.meeting_access_number;
        let mut free = free_numbers(range.start, range.end, &taken, access);
        let mut assigned: Vec<AssignedExtension> = Vec::new();
        let mut range_exhausted = false;
        let mut remaining = missing.len();
        for (member_id, member_username) in missing {
            if assigned.len() >= ASSIGN_BATCH {
                break;
            }
            match self.give_next(org, &domain, member_id, &mut free).await? {
                Given::RangeExhausted => {
                    range_exhausted = true;
                    break;
                }
                // Outro pedido deu-lhe ramal entretanto: está servida.
                Given::MemberHasOne => {}
                Given::Extension(id, extension) => assigned.push(AssignedExtension {
                    id,
                    member_id,
                    member_username,
                    extension,
                }),
            }
            remaining -= 1;
        }
        if let (Some(first), Some(last)) = (assigned.first(), assigned.last()) {
            let (first, last) = (&first.extension, &last.extension);
            let summary = format!("{} ramais ({first}–{last})", assigned.len());
            let actor = caller.user_id();
            self.record(actor, org, "ramal.atribuicao_em_massa", &summary)
                .await;
        }
        Ok(AssignMissingResp {
            assigned,
            already_assigned,
            remaining,
            range_exhausted,
            range_start: range.start,
            range_end: range.end,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use seiva_core::testing::{RecordingAuditSink, SequenceIdGenerator};
    use std::sync::Mutex;

    const ORG: Uuid = Uuid::from_u128(1);
    const ANA: Uuid = Uuid::from_u128(0xa);
    const RUI: Uuid = Uuid::from_u128(0xb);

    #[derive(Default)]
    struct Switchboard {
        rows: Mutex<Vec<ExtensionRecord>>,
        range: Mutex<Option<NumberRange>>,
        /// Um número que outro pedido apanha entre a leitura e a gravação.
        raced: Option<&'static str>,
        hashed: Mutex<u32>,
    }

    impl Switchboard {
        fn numbered(start: u32, end: u32, auto_assign_on_join: bool) -> Self {
            Self {
                range: Mutex::new(Some(NumberRange {
                    start,
                    end,
                    auto_assign_on_join,
                })),
                ..Self::default()
            }
        }
    }

    #[async_trait::async_trait]
    impl ExtensionRepository for &Switchboard {
        async fn list(&self, _: Uuid) -> Result<Vec<ExtensionRecord>, DomainError> {
            Ok(self.rows.lock().unwrap().clone())
        }
        async fn get(&self, org: Uuid, id: Uuid) -> Result<Option<ExtensionRecord>, DomainError> {
            let rows = self.rows.lock().unwrap();
            Ok(rows.iter().find(|r| r.org_id == org && r.id == id).cloned())
        }
        async fn insert(&self, new: &NewExtension) -> Result<Inserted, DomainError> {
            let mut rows = self.rows.lock().unwrap();
            let number_taken = rows.iter().any(|r| r.extension == new.extension);
            if number_taken || self.raced == Some(new.extension.as_str()) {
                return Ok(Inserted::NumberTaken);
            }
            let held =
                |r: &ExtensionRecord| new.member_id.is_some() && r.member_id == new.member_id;
            if rows.iter().any(held) {
                return Ok(Inserted::MemberHasOne);
            }
            rows.push(ExtensionRecord {
                id: new.id,
                org_id: new.org_id,
                member_id: new.member_id,
                member_username: None,
                member_email: None,
                extension: new.extension.clone(),
                sip_username: new.sip_username.clone(),
                label: new.label.clone(),
                active: true,
                created_at: Utc::now(),
                pin_state: "unset".into(),
            });
            Ok(Inserted::Created)
        }
        async fn update(
            &self,
            _: Uuid,
            _: Uuid,
            _: Option<&str>,
            _: Option<bool>,
        ) -> Result<(), DomainError> {
            Ok(())
        }
        async fn replace_password(
            &self,
            _: Uuid,
            _: Uuid,
            _: &str,
            _: &str,
        ) -> Result<(), DomainError> {
            Ok(())
        }
        async fn delete(&self, _: Uuid, id: Uuid) -> Result<(), DomainError> {
            self.rows.lock().unwrap().retain(|r| r.id != id);
            Ok(())
        }
        async fn numbers(&self, _: Uuid) -> Result<Vec<(String, Option<Uuid>)>, DomainError> {
            let rows = self.rows.lock().unwrap();
            Ok(rows
                .iter()
                .map(|r| (r.extension.clone(), r.member_id))
                .collect())
        }
        async fn range(&self, _: Uuid) -> Result<Option<NumberRange>, DomainError> {
            Ok(*self.range.lock().unwrap())
        }
        async fn save_range(
            &self,
            _: Uuid,
            _: u32,
            _: u32,
            auto: Option<bool>,
        ) -> Result<bool, DomainError> {
            Ok(auto.unwrap_or(false))
        }
    }

    #[async_trait::async_trait]
    impl SipCredentials for &Switchboard {
        fn new_password(&self) -> Result<SipPassword, DomainError> {
            *self.hashed.lock().unwrap() += 1;
            Ok(SipPassword {
                plain: "muito-secreta".into(),
                hash: "argon2".into(),
            })
        }
        fn new_account(&self) -> String {
            "ramal_x".into()
        }
        fn seal_ha1(
            &self,
            _: Uuid,
            _: &str,
            _: &str,
            _: &SipPassword,
        ) -> Result<String, DomainError> {
            Ok("selado".into())
        }
        async fn domain(&self, _: Uuid) -> Result<String, DomainError> {
            Ok("acme.ramais".into())
        }
    }

    #[async_trait::async_trait]
    impl Workforce for &Switchboard {
        async fn is_member(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError> {
            Ok(org == ORG && [ANA, RUI].contains(&user))
        }
        async fn holds_seat(&self, org: Uuid, user: Uuid) -> Result<bool, DomainError> {
            self.is_member(org, user).await
        }
        async fn active_people(&self, _: Uuid) -> Result<Vec<(Uuid, String)>, DomainError> {
            Ok(vec![(ANA, "ana".into()), (RUI, "rui".into())])
        }
    }

    type B<'a> = &'a Switchboard;
    type Tested<'a> =
        ExtensionService<B<'a>, B<'a>, B<'a>, SequenceIdGenerator, RecordingAuditSink>;

    fn service(board: &Switchboard) -> Tested<'_> {
        ExtensionService {
            extensions: board,
            credentials: board,
            workforce: board,
            policy: NumberingPolicy {
                meeting_access_number: "101".into(),
                emergency_numbers: vec!["112".into()],
                sip_server: None,
            },
            ids: SequenceIdGenerator::default(),
            audit: RecordingAuditSink::default(),
        }
    }

    fn admin(org: Uuid) -> Caller {
        Caller::verified(Uuid::from_u128(7), org)
    }

    fn request(member_id: Option<Uuid>, extension: &str) -> CreateExtensionReq {
        CreateExtensionReq {
            member_id,
            extension: extension.into(),
            label: None,
        }
    }

    #[tokio::test]
    async fn the_password_is_shown_once_and_stays_out_of_the_trail() {
        let board = Switchboard::default();
        let svc = service(&board);
        let made = svc.create(&admin(ORG), request(Some(ANA), "205")).await;
        assert_eq!(made.ok().unwrap().sip_password, "muito-secreta");
        assert!(!format!("{:?}", svc.audit.entries()).contains("secreta"));
    }

    #[tokio::test]
    async fn strangers_nameless_and_reserved_extensions_are_refused() {
        let board = Switchboard::default();
        let svc = service(&board);
        let stranger = Some(Uuid::from_u128(66));
        for (member, number) in [(stranger, "205"), (None, "205"), (Some(ANA), "112")] {
            let refused = svc.create(&admin(ORG), request(member, number)).await;
            assert!(refused.is_err());
        }
        assert!(board.rows.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn another_org_finds_no_extension() {
        let board = Switchboard::default();
        let svc = service(&board);
        let made = svc.create(&admin(ORG), request(Some(ANA), "205")).await;
        let id = made.ok().unwrap().extension.id;
        let stranger = admin(Uuid::from_u128(66));
        assert!(svc.regenerate_password(&stranger, id).await.is_err());
        assert!(svc.delete(&stranger, id).await.is_err());
        assert_eq!(board.rows.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn everyone_gets_a_number_and_reserved_or_raced_ones_are_skipped() {
        let board = Switchboard {
            raced: Some("102"),
            ..Switchboard::numbered(100, 199, false)
        };
        let svc = service(&board);
        let done = svc.assign_missing(&admin(ORG)).await.unwrap();
        let numbers: Vec<_> = done.assigned.iter().map(|a| a.extension.as_str()).collect();
        // 101 é o de acesso às reuniões, 102 foi apanhado por outro pedido.
        assert_eq!(numbers, ["100", "103"]);
        assert_eq!(*board.hashed.lock().unwrap(), 2);
        let again = svc.assign_missing(&admin(ORG)).await.unwrap();
        assert_eq!((again.assigned.len(), again.already_assigned), (0, 2));
    }

    #[tokio::test]
    async fn an_exhausted_range_says_who_is_left() {
        let board = Switchboard::numbered(100, 101, true);
        let svc = service(&board);
        let done = svc.assign_missing(&admin(ORG)).await.unwrap();
        assert!(done.range_exhausted);
        assert_eq!((done.assigned.len(), done.remaining), (1, 1));
        let joined = svc.assign_on_join(ORG, RUI).await.unwrap();
        assert_eq!(joined, JoinAssignment::RangeExhausted);
        assert_eq!(*board.hashed.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn joining_gives_a_number_only_when_the_org_wants_it() {
        let off = Switchboard::numbered(100, 199, false);
        let skipped = service(&off).assign_on_join(ORG, ANA).await.unwrap();
        assert_eq!(skipped, JoinAssignment::Skipped);
        let on = Switchboard::numbered(100, 199, true);
        let svc = service(&on);
        let given = svc.assign_on_join(ORG, ANA).await.unwrap();
        assert_eq!(given, JoinAssignment::Assigned("100".into()));
        let again = svc.assign_on_join(ORG, ANA).await.unwrap();
        assert_eq!(again, JoinAssignment::Skipped);
        let guest = Uuid::from_u128(66);
        let guest = svc.assign_on_join(ORG, guest).await.unwrap();
        assert_eq!(guest, JoinAssignment::Skipped);
    }
}
