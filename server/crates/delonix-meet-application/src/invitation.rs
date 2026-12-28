//! Casos de uso da gestão dos convites: listar, ver, revogar e reenviar.

use chrono::{DateTime, Utc};
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError, ErrorKind,
};
use delonix_meet_domain::organization::{
    directory::outside_department, entry_rules::EntryRulesRepository, invitation as rules,
};
use delonix_meet_facade::invitation::{
    AcceptInvitationReq, AcceptedInvitation, CreateInvitationReq, Invitation, InvitationEntry,
    InvitationPage, InvitationQuery, InvitationWithToken, Invitations,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::{AuditEntry, AuditSink};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub struct InvitationService<R, E, P, M, A> {
    pub repository: R,
    pub rules: E,
    pub authority: P,
    pub mailer: M,
    pub audit: A,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    at: DateTime<Utc>,
    id: Uuid,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn dto(i: rules::Invitation) -> Invitation {
    Invitation {
        id: i.id,
        org_id: i.org_id,
        email: i.email,
        role_id: i.role_id,
        role_name: i.role_name,
        department_id: i.department_id,
        department_name: i.department_name,
        external: i.external,
        delivery: i.delivery,
        token_prefix: i.token_prefix,
        status: i.status,
        expires_at: i.expires_at,
        invited_by: i.invited_by,
        created_at: i.created_at,
        resent_at: i.resent_at,
        accepted_at: i.accepted_at,
    }
}

impl<R, E, P, M, A> InvitationService<R, E, P, M, A>
where
    R: rules::InvitationRepository,
    E: EntryRulesRepository,
    P: rules::InvitingAuthority,
    M: rules::InvitationMailer,
    A: AuditSink,
{
    /// O convite, se existir na organização e no departamento de quem pede.
    pub async fn find(
        &self,
        org_id: Uuid,
        within: Option<Uuid>,
        id: Uuid,
    ) -> Result<rules::Invitation, DomainError> {
        let found = self.repository.find(org_id, id).await.map_err(boom)?;
        let found = found.ok_or_else(rules::not_found)?;
        found.ensure_within(within)?;
        Ok(found)
    }

    /// Cria o convite com as regras todas, sem mandar correio. Devolve o id e o
    /// token, que só existe aqui.
    pub async fn issue(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        cmd: CreateInvitationReq,
    ) -> Result<(Uuid, String), DomainError> {
        let (org_id, actor) = (caller.org_id(), caller.user_id());
        let email = rules::validate_email(&cmd.email)?;
        let delivery = cmd.delivery.unwrap_or_else(|| "link".into());
        rules::validate_delivery(&delivery)?;
        if within.is_some() && cmd.department_id != within {
            return Err(outside_department());
        }
        let role = self.repository.role(org_id, cmd.role_id).await;
        let role = role
            .map_err(boom)?
            .ok_or_else(|| DomainError::not_found("role.not_found"))?;
        role.ensure_invitable()?;
        self.authority
            .ensure_can_assign(org_id, actor, cmd.role_id)
            .await?;
        if let Some(d) = cmd.department_id {
            let exists = self.repository.has_department(org_id, d).await;
            if !exists.map_err(boom)? {
                return Err(DomainError::not_found("department.not_found"));
            }
        }
        let external = role.is_external_guest();
        let entry = self.rules.load(org_id).await.map_err(boom)?;
        if !external {
            let org_domain = self.repository.org_domain(org_id).await.map_err(boom)?;
            rules::ensure_domain(&email, &entry, &org_domain)?;
        }
        if self.authority.is_active_member(org_id, &email).await? {
            return Err(DomainError::conflict(
                "invitation.already_member",
                "a pessoa já é membro activo",
            ));
        }
        if external {
            self.check_guest_quota(org_id, actor).await?;
        }
        let hours = rules::validity_hours(cmd.expires_in_hours, external, &entry)?;
        let token = rules::new_token(&delivery);
        let new = rules::NewInvitation {
            org_id,
            email,
            role_id: cmd.role_id,
            department_id: cmd.department_id,
            external,
            delivery,
            token: rules::StoredToken::of(&token),
            hours,
            invited_by: actor,
        };
        let id = self.repository.insert(&new).await?;
        let summary = serde_json::json!({
            "invitation_id": id, "email": new.email, "role_id": new.role_id,
            "department_id": new.department_id, "external": external,
            "delivery": new.delivery, "expires_in_hours": hours,
        });
        self.record(caller, "invitation.created", summary).await;
        Ok((id, token))
    }

    async fn check_guest_quota(&self, org_id: Uuid, actor: Uuid) -> Result<(), DomainError> {
        let role = self.authority.role_of(org_id, actor).await?;
        let role =
            role.ok_or_else(|| DomainError::new(ErrorKind::NotFound, "not_found", "not found"))?;
        let Some(limit) = self.repository.guest_limit(role).await.map_err(boom)? else {
            return Ok(());
        };
        let used = self.repository.guests_invited_this_month(org_id, actor);
        rules::ensure_guest_quota(used.await.map_err(boom)?, limit)
    }

    /// Troca o token e renova a validade, sem mandar correio. Devolve o token
    /// novo e por quantas horas vale.
    pub async fn rotate(
        &self,
        caller: &Caller,
        invitation: &rules::Invitation,
    ) -> Result<(String, i64), DomainError> {
        invitation.ensure_resendable()?;
        let org_id = caller.org_id();
        let hours = if invitation.external {
            let rules = self.rules.load(org_id).await.map_err(boom)?;
            i64::from(rules.external_guest_ttl_hours)
        } else {
            rules::DEFAULT_INVITE_HOURS
        };
        let token = rules::new_token(&invitation.delivery);
        let stored = rules::StoredToken::of(&token);
        let rotated = self
            .repository
            .rotate(org_id, invitation.id, &stored, hours)
            .await
            .map_err(boom)?;
        if !rotated {
            return Err(rules::not_pending());
        }
        let summary = serde_json::json!(
            {"invitation_id": invitation.id, "expires_in_hours": hours});
        self.record(caller, "invitation.resent", summary).await;
        Ok((token, hours))
    }

    async fn record(&self, caller: &Caller, action: &str, summary: serde_json::Value) {
        let entry = AuditEntry::new(caller.user_id().to_string(), action, "ok")
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", summary.to_string())
            .redacted();
        let _ = self.audit.record(&entry).await;
    }
}

impl<R, E, P, M, A> Invitations for InvitationService<R, E, P, M, A>
where
    R: rules::InvitationRepository,
    E: EntryRulesRepository,
    P: rules::InvitingAuthority,
    M: rules::InvitationMailer,
    A: AuditSink,
{
    async fn create(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        cmd: CreateInvitationReq,
    ) -> Result<InvitationWithToken, DomainError> {
        let (id, token) = self.issue(caller, within, cmd).await?;
        let created = self.find(caller.org_id(), None, id).await?;
        // As horas que o email anuncia saem do convite JÁ gravado, não do
        // pedido: a validade real pode vir do tecto dos convidados externos.
        let hours = (created.expires_at - Utc::now()).num_hours().max(1);
        Ok(InvitationWithToken {
            delivery_channel: self.mailer.send(&created, &token, hours).await,
            invitation: dto(created),
            token,
        })
    }

    async fn list(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        query: InvitationQuery,
    ) -> Result<InvitationPage, DomainError> {
        let status = rules::status_filter(query.status)?;
        let page = PageRequest {
            page_size: query.page_size,
            page_token: query.page_token,
        };
        let size = page.size();
        let cursor: Option<Cursor> = page.cursor()?;
        let search = rules::InvitationSearch {
            status,
            department_id: within,
            after: cursor.map(|c| rules::InvitationPosition { at: c.at, id: c.id }),
            limit: i64::from(size) + 1,
        };
        let rows = self.repository.list(caller.org_id(), &search).await;
        let page = Page::from_overfetch(rows.map_err(boom)?, size, |i| Cursor {
            at: i.created_at,
            id: i.id,
        });
        Ok(InvitationPage {
            items: page.items.into_iter().map(dto).collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn get(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        id: Uuid,
    ) -> Result<Invitation, DomainError> {
        self.find(caller.org_id(), within, id).await.map(dto)
    }

    async fn revoke(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        id: Uuid,
    ) -> Result<(), DomainError> {
        self.find(caller.org_id(), within, id).await?;
        let revoked = self.repository.revoke(caller.org_id(), id).await;
        if !revoked.map_err(boom)? {
            return Err(rules::not_pending());
        }
        let summary = serde_json::json!({"invitation_id": id});
        self.record(caller, "invitation.revoked", summary).await;
        Ok(())
    }

    async fn resend(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        id: Uuid,
    ) -> Result<InvitationWithToken, DomainError> {
        let before = self.find(caller.org_id(), within, id).await?;
        let (token, hours) = self.rotate(caller, &before).await?;
        Ok(InvitationWithToken {
            invitation: self.get(caller, None, id).await?,
            delivery_channel: self.mailer.send(&before, &token, hours).await,
            token,
        })
    }
}

/// Aceitar um convite: quem o faz ainda não é da organização.
pub struct InvitationEntryService<R, O, A> {
    pub acceptance: R,
    pub onboarding: O,
    pub audit: A,
}

impl<R, O, A> InvitationEntry for InvitationEntryService<R, O, A>
where
    R: rules::InvitationAcceptance,
    O: rules::MemberOnboarding,
    A: AuditSink,
{
    async fn accept(
        &self,
        user_id: Uuid,
        cmd: AcceptInvitationReq,
    ) -> Result<AcceptedInvitation, DomainError> {
        let hash = rules::token_hash(&cmd.token);
        let joined = self.acceptance.accept(&hash, user_id).await?;
        self.onboarding.on_join(joined.org_id, user_id).await;
        let summary = serde_json::json!({
            "invitation_id": joined.id, "role_id": joined.role_id,
            "department_id": joined.department_id, "access_expires_at": joined.access_expires_at,
        });
        let entry = AuditEntry::new(user_id.to_string(), "invitation.accepted", "ok")
            .in_tenant(Some(joined.org_id.to_string()))
            .with_detail("summary", summary.to_string())
            .redacted();
        let _ = self.audit.record(&entry).await;
        Ok(AcceptedInvitation {
            org_id: joined.org_id,
            role_id: joined.role_id,
            access_expires_at: joined.access_expires_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::organization::entry_rules::EntryRules;
    use rules::{InvitationSearch, InvitedRole, NewInvitation, RepositoryError, StoredToken};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    /// Um convite só; guarda o último token gravado.
    struct FakeRepo {
        row: Mutex<rules::Invitation>,
        stored: Mutex<Option<(String, i64)>>,
        /// O papel pedido, e quantos convidados externos já saíram este mês.
        role_key: Option<&'static str>,
        guests: i64,
        created: Mutex<Vec<(String, bool, i64)>>,
    }

    #[async_trait::async_trait]
    impl rules::InvitationRepository for FakeRepo {
        async fn list(
            &self,
            org_id: Uuid,
            search: &InvitationSearch,
        ) -> Result<Vec<rules::Invitation>, RepositoryError> {
            let row = self.row.lock().unwrap().clone();
            let hit = row.org_id == org_id
                && row.status == search.status
                && search
                    .department_id
                    .is_none_or(|d| row.department_id == Some(d));
            Ok(hit.then_some(row).into_iter().collect())
        }
        async fn find(
            &self,
            org_id: Uuid,
            id: Uuid,
        ) -> Result<Option<rules::Invitation>, RepositoryError> {
            let row = self.row.lock().unwrap().clone();
            Ok((row.org_id == org_id && row.id == id).then_some(row))
        }
        async fn role(&self, _: Uuid, _: Uuid) -> Result<Option<InvitedRole>, RepositoryError> {
            let system_key = self.role_key.map(String::from);
            Ok(Some(InvitedRole { system_key }))
        }
        async fn has_department(&self, _: Uuid, _: Uuid) -> Result<bool, RepositoryError> {
            Ok(true)
        }
        async fn org_domain(&self, _: Uuid) -> Result<String, RepositoryError> {
            Ok("kaeso.ao".into())
        }
        async fn guest_limit(&self, _: Uuid) -> Result<Option<i32>, RepositoryError> {
            Ok(Some(2))
        }
        async fn guests_invited_this_month(
            &self,
            _: Uuid,
            _: Uuid,
        ) -> Result<i64, RepositoryError> {
            Ok(self.guests)
        }
        async fn insert(&self, new: &NewInvitation) -> Result<Uuid, DomainError> {
            let row = (new.email.clone(), new.external, new.hours);
            self.created.lock().unwrap().push(row);
            Ok(self.row.lock().unwrap().id)
        }
        async fn revoke(&self, _: Uuid, _: Uuid) -> Result<bool, RepositoryError> {
            let mut row = self.row.lock().unwrap();
            let pending = row.status == "pending";
            row.status = "revoked".into();
            Ok(pending)
        }
        async fn rotate(
            &self,
            _: Uuid,
            _: Uuid,
            token: &StoredToken,
            hours: i64,
        ) -> Result<bool, RepositoryError> {
            *self.stored.lock().unwrap() = Some((token.hash.clone(), hours));
            Ok(true)
        }
        async fn retarget(
            &self,
            _: Uuid,
            _: Uuid,
            _: Uuid,
            _: Option<Uuid>,
        ) -> Result<bool, DomainError> {
            Ok(true)
        }
        async fn expire_overdue(&self) -> Result<u64, RepositoryError> {
            Ok(0)
        }
    }

    #[derive(Default)]
    struct Rules(EntryRules);

    #[async_trait::async_trait]
    impl EntryRulesRepository for Rules {
        async fn load(&self, _: Uuid) -> Result<EntryRules, RepositoryError> {
            Ok(self.0.clone())
        }
        async fn save(&self, _: Uuid, _: Uuid, _: &EntryRules) -> Result<(), RepositoryError> {
            Ok(())
        }
    }

    #[derive(Default)]
    struct Authority {
        member: bool,
        escalates: bool,
    }

    #[async_trait::async_trait]
    impl rules::InvitingAuthority for Authority {
        async fn ensure_can_assign(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<(), DomainError> {
            if self.escalates {
                return Err(DomainError::forbidden("authz.escalation"));
            }
            Ok(())
        }
        async fn is_active_member(&self, _: Uuid, _: &str) -> Result<bool, DomainError> {
            Ok(self.member)
        }
        async fn role_of(&self, _: Uuid, _: Uuid) -> Result<Option<Uuid>, DomainError> {
            Ok(Some(Uuid::new_v4()))
        }
    }

    struct Mailer;

    #[async_trait::async_trait]
    impl rules::InvitationMailer for Mailer {
        async fn send(&self, _: &rules::Invitation, _: &str, _: i64) -> &'static str {
            "email"
        }
    }

    type Service = InvitationService<FakeRepo, Rules, Authority, Mailer, RecordingAuditSink>;

    /// Quem gere a organização, e um convite pendente nela.
    fn fixture() -> (Service, Caller, rules::Invitation) {
        let caller = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        let row = rules::Invitation {
            id: Uuid::new_v4(),
            org_id: caller.org_id(),
            email: "ana@kaeso.ao".into(),
            role_id: Uuid::new_v4(),
            role_name: "Membro".into(),
            department_id: Some(Uuid::new_v4()),
            department_name: None,
            external: false,
            delivery: "link".into(),
            token_prefix: String::new(),
            status: "pending".into(),
            expires_at: Utc::now(),
            invited_by: None,
            created_at: Utc::now(),
            resent_at: None,
            accepted_at: None,
        };
        let service = InvitationService {
            repository: FakeRepo {
                row: Mutex::new(row.clone()),
                stored: Mutex::default(),
                role_key: None,
                guests: 0,
                created: Mutex::default(),
            },
            rules: Rules::default(),
            authority: Authority::default(),
            mailer: Mailer,
            audit: RecordingAuditSink::default(),
        };
        (service, caller, row)
    }

    #[tokio::test]
    async fn resending_replaces_the_stored_token() {
        let (s, who, row) = fixture();
        let sent = s.resend(&who, None, row.id).await.ok().unwrap();
        assert_eq!(sent.delivery_channel, "email");
        let stored = s.repository.stored.lock().unwrap().clone();
        let expected = (rules::token_hash(&sent.token), rules::DEFAULT_INVITE_HOURS);
        assert_eq!(stored, Some(expected));
    }

    #[tokio::test]
    async fn an_external_guest_follows_the_entry_rules() {
        let (s, who, row) = fixture();
        s.repository.row.lock().unwrap().external = true;
        assert!(s.resend(&who, None, row.id).await.is_ok());
        assert_eq!(s.repository.stored.lock().unwrap().as_ref().unwrap().1, 24);
    }

    #[tokio::test]
    async fn a_closed_invitation_is_neither_revoked_nor_resent() {
        let (s, who, row) = fixture();
        assert!(s.revoke(&who, None, row.id).await.is_ok());
        let again = s.revoke(&who, None, row.id).await.err().unwrap();
        let resend = s.resend(&who, None, row.id).await.err().unwrap();
        assert_eq!(
            (again.code, resend.code),
            ("invitation.not_pending", "invitation.not_pending")
        );
        assert!(s.repository.stored.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn other_departments_and_organizations_stay_out() {
        let (s, who, row) = fixture();
        let other = Some(Uuid::new_v4());
        for refused in [
            s.get(&who, other, row.id).await.err(),
            s.revoke(&who, other, row.id).await.err(),
            s.resend(&who, other, row.id).await.err(),
        ] {
            assert_eq!(refused.unwrap().code, "authz.missing_capability");
        }
        let stranger = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        for refused in [
            s.get(&stranger, None, row.id).await.err(),
            s.revoke(&stranger, None, row.id).await.err(),
            s.resend(&stranger, None, row.id).await.err(),
        ] {
            assert_eq!(refused.unwrap().code, "invitation.not_found");
        }
        assert_eq!(s.repository.row.lock().unwrap().status, "pending");
        assert!(s.repository.stored.lock().unwrap().is_none());
        let own = s
            .list(&who, row.department_id, InvitationQuery::default())
            .await;
        assert_eq!(own.ok().unwrap().items.len(), 1);
        let none = s.list(&who, other, InvitationQuery::default()).await;
        assert!(none.ok().unwrap().items.is_empty());
    }

    #[tokio::test]
    async fn a_department_manager_keeps_invitations_in_the_department() {
        use crate::bulk::InvitationActions;
        use delonix_meet_domain::organization::bulk::BulkAction::ChangeDepartment;
        let (s, who, row) = fixture();
        let (own, other) = (row.department_id, Some(Uuid::new_v4()));
        for to in [other, None] {
            let moved = s.act(&who, own, ChangeDepartment(to), row.id).await;
            assert_eq!(moved.err().unwrap().code, "authz.missing_capability");
        }
        assert!(s
            .act(&who, own, ChangeDepartment(own), row.id)
            .await
            .is_ok());
        for to in [other, None] {
            let moved = s.act(&who, None, ChangeDepartment(to), row.id).await;
            assert!(moved.is_ok());
        }
    }

    fn ask(email: &str) -> CreateInvitationReq {
        CreateInvitationReq {
            email: email.into(),
            role_id: Uuid::new_v4(),
            department_id: None,
            delivery: None,
            expires_in_hours: None,
        }
    }

    #[tokio::test]
    async fn a_colleague_gets_a_week_and_a_guest_what_the_rules_say() {
        let (mut s, who, _) = fixture();
        let sent = s.create(&who, None, ask(" Rui@Kaeso.ao ")).await;
        assert!(sent.ok().unwrap().token.starts_with("dlxi_"));
        s.repository.role_key = Some("external_guest");
        assert!(s.create(&who, None, ask("eva@fora.pt")).await.is_ok());
        let created = s.repository.created.lock().unwrap().clone();
        let expected = [
            ("rui@kaeso.ao".to_string(), false, 168),
            ("eva@fora.pt".to_string(), true, 24),
        ];
        assert_eq!(created, expected);
    }

    #[tokio::test]
    async fn every_refusal_leaves_no_invitation() {
        async fn refused(s: &Service, who: &Caller, email: &str) -> &'static str {
            let code = s.create(who, None, ask(email)).await.err().unwrap().code;
            assert!(s.repository.created.lock().unwrap().is_empty());
            code
        }
        let mine = "rui@kaeso.ao";
        let (mut s, who, _) = fixture();
        assert_eq!(refused(&s, &who, "rui").await, "invitation.invalid_email");
        let foreign = refused(&s, &who, "rui@fora.pt").await;
        assert_eq!(foreign, "invitation.domain_not_approved");
        s.authority.escalates = true;
        assert_eq!(refused(&s, &who, mine).await, "authz.escalation");
        s.authority = Authority {
            member: true,
            escalates: false,
        };
        assert_eq!(refused(&s, &who, mine).await, "invitation.already_member");
        s.authority.member = false;
        s.repository.role_key = Some("owner");
        assert_eq!(refused(&s, &who, mine).await, "invitation.owner_forbidden");
        s.repository.role_key = Some("external_guest");
        s.repository.guests = 2;
        let over = refused(&s, &who, mine).await;
        assert_eq!(over, "role.external_guest_limit_reached");

        // Quem só gere um departamento convida só para ele.
        let own = Some(Uuid::new_v4());
        let outside = s.create(&who, own, ask(mine)).await.err().unwrap();
        assert_eq!(outside.code, "authz.missing_capability");
        assert!(s.repository.created.lock().unwrap().is_empty());
    }
}
