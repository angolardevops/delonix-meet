//! Casos de uso da gestão dos convites: listar, ver, revogar e reenviar.

use chrono::{DateTime, Utc};
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::organization::invitation as rules;
use delonix_meet_facade::invitation::{
    Invitation, InvitationPage, InvitationQuery, InvitationWithToken, Invitations,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::{AuditEntry, AuditSink};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub struct InvitationService<R, P, M, A> {
    pub repository: R,
    pub policy: P,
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

impl<R, P, M, A> InvitationService<R, P, M, A>
where
    R: rules::InvitationRepository,
    P: rules::GuestPolicy,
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
        let found = found.ok_or_else(|| DomainError::not_found("invitation.not_found"))?;
        found.ensure_within(within)?;
        Ok(found)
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
            self.policy.external_guest_hours(org_id).await?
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

impl<R, P, M, A> Invitations for InvitationService<R, P, M, A>
where
    R: rules::InvitationRepository,
    P: rules::GuestPolicy,
    M: rules::InvitationMailer,
    A: AuditSink,
{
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

#[cfg(test)]
mod tests {
    use super::*;
    use rules::{InvitationSearch, RepositoryError, StoredToken};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    /// Um convite só; guarda o último token gravado.
    struct FakeRepo {
        row: Mutex<rules::Invitation>,
        stored: Mutex<Option<(String, i64)>>,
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
        async fn expire_overdue(&self) -> Result<u64, RepositoryError> {
            Ok(0)
        }
    }

    struct Policy;

    #[async_trait::async_trait]
    impl rules::GuestPolicy for Policy {
        async fn external_guest_hours(&self, _: Uuid) -> Result<i64, DomainError> {
            Ok(24)
        }
    }

    struct Mailer;

    #[async_trait::async_trait]
    impl rules::InvitationMailer for Mailer {
        async fn send(&self, _: &rules::Invitation, _: &str, _: i64) -> &'static str {
            "email"
        }
    }

    type Service = InvitationService<FakeRepo, Policy, Mailer, RecordingAuditSink>;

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
            },
            policy: Policy,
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
}
