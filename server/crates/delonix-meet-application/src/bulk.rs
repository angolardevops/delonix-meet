//! Casos de uso das acções em massa.

use std::collections::BTreeSet;

use delonix_meet_core::{DomainError, ErrorKind};
use delonix_meet_domain::organization::{
    bulk::{self as rules, BulkAction},
    directory::outside_department,
    entry_rules::EntryRulesRepository,
    invitation as invites,
};
use delonix_meet_facade::bulk::{BulkActionReq, BulkActionResult, BulkActions, BulkItemResult};
use delonix_meet_facade::{
    invitation::{CreateInvitationReq, Invitations},
    Caller,
};
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

use crate::invitation::InvitationService;

/// A recusa de um item. Uma avaria não conta ao cliente o que se passou por
/// dentro.
#[must_use]
pub fn refused(kind: &'static str, id: Uuid, e: DomainError) -> BulkItemResult {
    let message = if e.kind == ErrorKind::Internal {
        tracing::error!(error = %e, "acção em massa");
        "erro interno".to_string()
    } else {
        e.message
    };
    BulkItemResult::failed(kind, id, e.code.to_string(), message)
}

pub(crate) async fn record(
    audit: &impl AuditSink,
    caller: &Caller,
    action: &str,
    summary: serde_json::Value,
) {
    record_text(audit, caller, action, &summary.to_string()).await;
}

pub(crate) async fn record_text(
    audit: &impl AuditSink,
    caller: &Caller,
    action: &str,
    summary: &str,
) {
    let entry = AuditEntry::new(caller.user_id().to_string(), action, "ok")
        .in_tenant(Some(caller.org_id().to_string()))
        .with_detail("summary", summary)
        .redacted();
    let _ = audit.record(&entry).await;
}

/// O que as acções em massa e a importação fazem a UM convite. Nenhuma manda
/// correio.
#[async_trait::async_trait]
pub trait InvitationActions: Send + Sync {
    /// Cria o convite; devolve o id e o token.
    async fn invite(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        cmd: CreateInvitationReq,
    ) -> Result<(Uuid, String), DomainError>;
    /// Quem pede pode dar este papel?
    async fn ensure_can_assign(&self, caller: &Caller, role_id: Uuid) -> Result<(), DomainError>;
    /// Se mudou, e o token novo se houver.
    async fn act(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        action: BulkAction,
        id: Uuid,
    ) -> Result<(bool, Option<String>), DomainError>;
}

#[async_trait::async_trait]
impl<R, E, P, M, A> InvitationActions for InvitationService<R, E, P, M, A>
where
    R: invites::InvitationRepository,
    E: EntryRulesRepository,
    P: invites::InvitingAuthority,
    M: invites::InvitationMailer,
    A: AuditSink,
{
    async fn invite(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        cmd: CreateInvitationReq,
    ) -> Result<(Uuid, String), DomainError> {
        self.issue(caller, within, cmd).await
    }

    async fn ensure_can_assign(&self, caller: &Caller, role_id: Uuid) -> Result<(), DomainError> {
        self.authority
            .ensure_can_assign(caller.org_id(), caller.user_id(), role_id)
            .await
    }

    async fn act(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        action: BulkAction,
        id: Uuid,
    ) -> Result<(bool, Option<String>), DomainError> {
        let org_id = caller.org_id();
        let inv = self.find(org_id, within, id).await?;
        let editable = || match inv.status.as_str() {
            "pending" => Ok(()),
            _ => Err(DomainError::conflict(
                "invitation.not_pending",
                "o convite já não está pendente",
            )),
        };
        let (role_id, department_id) = match action {
            // Em massa não se manda email: são até centenas de convites por
            // pedido, e a fila do correio não é o sítio para uma rajada que
            // ninguém pediu explicitamente. Quem quer o email reenvia um a um.
            BulkAction::ResendInvitation => {
                return Ok((true, Some(self.rotate(caller, &inv).await?.0)));
            }
            BulkAction::RevokeInvitation => {
                self.revoke(caller, within, id).await?;
                return Ok((true, None));
            }
            BulkAction::ChangeRole(role_id) => {
                editable()?;
                let role_id = rules::required_role(role_id)?;
                self.ensure_can_assign(caller, role_id).await?;
                (role_id, inv.department_id)
            }
            BulkAction::ChangeDepartment(department_id) => {
                editable()?;
                // Quem só gere um departamento não tira de lá um convite, nem
                // para o deixar sem nenhum.
                if within.is_some() && department_id != within {
                    return Err(outside_department());
                }
                (inv.role_id, department_id)
            }
            BulkAction::Suspend | BulkAction::Reactivate => {
                return Err(rules::not_applicable("esta acção não se aplica a convites"));
            }
        };
        let changed = self
            .repository
            .retarget(org_id, id, role_id, department_id)
            .await?;
        if changed {
            let summary = serde_json::json!({
                "invitation_id": id,
                "before": {"role_id": inv.role_id, "department_id": inv.department_id},
                "after": {"role_id": role_id, "department_id": department_id},
            });
            record(&self.audit, caller, "invitation.updated", summary).await;
        }
        Ok((changed, None))
    }
}

pub struct BulkService<M, O, I, A> {
    pub members: M,
    pub onboarding: O,
    pub invitations: I,
    pub audit: A,
}

impl<M, O, I, A> BulkService<M, O, I, A>
where
    M: rules::MemberAdministration,
    O: invites::MemberOnboarding,
    I: InvitationActions,
    A: AuditSink,
{
    async fn member(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        action: BulkAction,
        user_id: Uuid,
    ) -> Result<bool, DomainError> {
        let (org_id, actor) = (caller.org_id(), caller.user_id());
        let before = self.members.find(org_id, user_id).await?;
        let before = before.ok_or_else(|| DomainError::not_found("member.not_found"))?;
        if within.is_some() && before.department_id != within {
            return Err(outside_department());
        }
        let (changed, name, summary) = match action {
            BulkAction::ChangeRole(role_id) => {
                let role_id = rules::required_role(role_id)?;
                return self
                    .members
                    .assign_role(org_id, actor, user_id, role_id)
                    .await;
            }
            BulkAction::ChangeDepartment(to) => {
                if to.is_some() && within.is_some() && to != within {
                    return Err(outside_department());
                }
                let changed = self.members.set_department(org_id, user_id, to).await?;
                let summary = serde_json::json!(
                    {"user_id": user_id, "before": before.department_id, "after": to});
                (changed, "member.department_changed", summary)
            }
            BulkAction::Suspend => {
                if user_id == actor {
                    return Err(DomainError::precondition(
                        "member.cannot_suspend_self",
                        "não pode suspender o próprio acesso",
                    ));
                }
                let changed = self.members.suspend(org_id, user_id, actor).await?;
                let summary = serde_json::json!({"user_id": user_id, "role_id": before.role_id});
                (changed, "member.suspended", summary)
            }
            BulkAction::Reactivate => {
                let changed = self.members.reactivate(org_id, user_id).await?;
                if changed {
                    // Quem volta e não tem ramal recebe um (quem já tinha fica
                    // com ele).
                    self.onboarding.on_join(org_id, user_id).await;
                }
                let summary = serde_json::json!(
                    {"user_id": user_id, "reason_before": before.archived_reason});
                (changed, "member.reactivated", summary)
            }
            BulkAction::ResendInvitation | BulkAction::RevokeInvitation => {
                return Err(rules::not_applicable("esta acção não se aplica a membros"));
            }
        };
        if changed {
            record(&self.audit, caller, name, summary).await;
        }
        Ok(changed)
    }
}

impl<M, O, I, A> BulkActions for BulkService<M, O, I, A>
where
    M: rules::MemberAdministration,
    O: invites::MemberOnboarding,
    I: InvitationActions,
    A: AuditSink,
{
    async fn run(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        cmd: BulkActionReq,
    ) -> Result<BulkActionResult, DomainError> {
        let action = BulkAction::parse(&cmd.action, cmd.role_id, cmd.department_id)?;
        rules::ensure_size(cmd.user_ids.len() + cmd.invitation_ids.len())?;
        let mut results = Vec::new();
        for id in cmd.user_ids.into_iter().collect::<BTreeSet<_>>() {
            results.push(match self.member(caller, within, action, id).await {
                Ok(changed) => BulkItemResult::done("member", id, changed, None),
                Err(e) => refused("member", id, e),
            });
        }
        for id in cmd.invitation_ids.into_iter().collect::<BTreeSet<_>>() {
            results.push(
                match self.invitations.act(caller, within, action, id).await {
                    Ok((changed, token)) => BulkItemResult::done("invitation", id, changed, token),
                    Err(e) => refused("invitation", id, e),
                },
            );
        }
        let succeeded = results.iter().filter(|r| r.ok).count();
        Ok(BulkActionResult {
            action: cmd.action,
            succeeded,
            failed: results.len() - succeeded,
            results,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rules::MemberSnapshot;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    /// Uma pessoa por departamento; escreve o que lhe pedem.
    #[derive(Default)]
    struct Members {
        rows: Vec<(Uuid, Option<Uuid>)>,
        owner: Option<Uuid>,
        writes: Mutex<Vec<(&'static str, Uuid)>>,
    }

    impl Members {
        fn write(&self, what: &'static str, id: Uuid) -> Result<bool, DomainError> {
            if self.owner == Some(id) {
                return Err(DomainError::conflict("role.last_owner", "sem Proprietário"));
            }
            self.writes.lock().unwrap().push((what, id));
            Ok(true)
        }
    }

    #[async_trait::async_trait]
    impl rules::MemberAdministration for Members {
        async fn find(&self, _: Uuid, id: Uuid) -> Result<Option<MemberSnapshot>, DomainError> {
            let row = self.rows.iter().find(|r| r.0 == id);
            Ok(row.map(|r| MemberSnapshot {
                role_id: Uuid::nil(),
                department_id: r.1,
                archived_reason: None,
            }))
        }
        async fn assign_role(
            &self,
            _: Uuid,
            _: Uuid,
            id: Uuid,
            _: Uuid,
        ) -> Result<bool, DomainError> {
            self.write("role", id)
        }
        async fn set_department(
            &self,
            _: Uuid,
            id: Uuid,
            _: Option<Uuid>,
        ) -> Result<bool, DomainError> {
            self.write("department", id)
        }
        async fn suspend(&self, _: Uuid, id: Uuid, _: Uuid) -> Result<bool, DomainError> {
            self.write("suspend", id)
        }
        async fn reactivate(&self, _: Uuid, id: Uuid) -> Result<bool, DomainError> {
            self.write("reactivate", id)
        }
    }

    #[derive(Default)]
    struct Joined(Mutex<Vec<Uuid>>);

    #[async_trait::async_trait]
    impl invites::MemberOnboarding for Joined {
        async fn on_join(&self, _: Uuid, user_id: Uuid) {
            self.0.lock().unwrap().push(user_id);
        }
    }

    struct Tokens;

    #[async_trait::async_trait]
    impl InvitationActions for Tokens {
        async fn invite(
            &self,
            _: &Caller,
            _: Option<Uuid>,
            _: CreateInvitationReq,
        ) -> Result<(Uuid, String), DomainError> {
            Err(DomainError::internal("as acções em massa não convidam"))
        }
        async fn ensure_can_assign(&self, _: &Caller, _: Uuid) -> Result<(), DomainError> {
            Ok(())
        }
        async fn act(
            &self,
            _: &Caller,
            _: Option<Uuid>,
            _: BulkAction,
            _: Uuid,
        ) -> Result<(bool, Option<String>), DomainError> {
            Ok((true, Some("dlxi_novo".into())))
        }
    }

    type Service = BulkService<Members, Joined, Tokens, RecordingAuditSink>;

    fn service(rows: Vec<(Uuid, Option<Uuid>)>) -> (Service, Caller) {
        let s = BulkService {
            members: Members {
                rows,
                ..Default::default()
            },
            onboarding: Joined::default(),
            invitations: Tokens,
            audit: RecordingAuditSink::default(),
        };
        (s, Caller::verified(Uuid::new_v4(), Uuid::new_v4()))
    }

    fn ask(action: &str, user_ids: Vec<Uuid>) -> BulkActionReq {
        BulkActionReq {
            action: action.into(),
            user_ids,
            invitation_ids: vec![],
            role_id: None,
            department_id: None,
        }
    }

    fn codes(r: &BulkActionResult) -> Vec<Option<&str>> {
        r.results.iter().map(|i| i.code.as_deref()).collect()
    }

    #[test]
    fn a_failure_never_shows_its_inner_message() {
        let down = DomainError::internal("connection refused 10.0.0.1:5432");
        let item = refused("member", Uuid::nil(), down);
        assert_eq!(item.code.as_deref(), Some("internal"));
        assert_eq!(item.message.as_deref(), Some("erro interno"));
        let full = DomainError::precondition("seats.limit_reached", "sem lugares");
        let item = refused("member", Uuid::nil(), full);
        assert_eq!(item.code.as_deref(), Some("seats.limit_reached"));
        assert_eq!(item.message.as_deref(), Some("sem lugares"));
    }

    #[tokio::test]
    async fn one_refusal_does_not_stop_the_others() {
        let (owner, ana) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let (mut s, who) = service(vec![(owner, None), (ana, None)]);
        s.members.owner = Some(owner);
        let stranger = Uuid::from_u128(3);
        let cmd = ask("suspend", vec![stranger, ana, owner, ana]);
        let r = s.run(&who, None, cmd).await.ok().unwrap();
        let expected = [Some("role.last_owner"), None, Some("member.not_found")];
        assert_eq!(codes(&r), expected);
        assert_eq!((r.succeeded, r.failed), (1, 2));
        assert_eq!(*s.members.writes.lock().unwrap(), [("suspend", ana)]);
    }

    #[tokio::test]
    async fn a_department_manager_only_reaches_their_own_people() {
        let (mine, other) = (Some(Uuid::new_v4()), Some(Uuid::new_v4()));
        let (ana, rui) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let (s, who) = service(vec![(ana, mine), (rui, other)]);
        for action in ["suspend", "reactivate", "change_department"] {
            let r = s.run(&who, mine, ask(action, vec![rui])).await;
            assert_eq!(codes(&r.ok().unwrap()), [Some("authz.missing_capability")]);
        }
        let mut away = ask("change_department", vec![ana]);
        away.department_id = other;
        let r = s.run(&who, mine, away).await.ok().unwrap();
        assert_eq!(codes(&r), [Some("authz.missing_capability")]);
        assert!(s.members.writes.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn nobody_suspends_themselves_and_who_returns_is_welcomed() {
        let (mut s, who) = service(vec![]);
        s.members.rows = vec![(who.user_id(), None)];
        let me = vec![who.user_id()];
        let r = s.run(&who, None, ask("suspend", me.clone())).await;
        assert_eq!(
            codes(&r.ok().unwrap()),
            [Some("member.cannot_suspend_self")]
        );
        assert!(s.onboarding.0.lock().unwrap().is_empty());
        let back = s.run(&who, None, ask("reactivate", me.clone())).await;
        assert_eq!(back.ok().unwrap().succeeded, 1);
        assert_eq!(*s.onboarding.0.lock().unwrap(), me);
    }

    #[tokio::test]
    async fn the_request_itself_is_checked_before_any_item() {
        let (s, who) = service(vec![]);
        let some = || vec![Uuid::new_v4()];
        let many = (0..201).map(|_| Uuid::new_v4()).collect();
        let cases = [
            (ask("apagar", some()), "bulk.invalid_action"),
            (ask("suspend", vec![]), "bulk.empty"),
            (ask("suspend", many), "bulk.too_many"),
        ];
        for (cmd, code) in cases {
            assert_eq!(s.run(&who, None, cmd).await.err().unwrap().code, code);
        }
        let mut resend = ask("resend_invitation", vec![]);
        resend.invitation_ids = some();
        let r = s.run(&who, None, resend).await.ok().unwrap();
        assert_eq!(r.results[0].token.as_deref(), Some("dlxi_novo"));
    }
}
