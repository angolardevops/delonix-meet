//! Casos de uso dos membros de uma organização.

use delonix_meet_core::{crypto, DomainError};
use delonix_meet_domain::identity::{
    own_account, role::RoleHolders, role::RoleRepository, validation,
};
use delonix_meet_domain::organization::member as rules;
use delonix_meet_facade::member::{
    AddEmployeeReq, AddEmployeeResp, Employee, Members, UpdateEmployeeReq,
};
use delonix_meet_facade::Caller;
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::{bulk::record_text, role_assignment::AssignmentGuard};

const TEMPORARY_PASSWORD_BYTES: usize = 12;

pub struct MemberService<M, R, H, W, A> {
    pub repository: M,
    pub guard: AssignmentGuard<R, H>,
    pub welcome: W,
    pub audit: A,
}

#[must_use]
pub fn dto(m: rules::Member) -> Employee {
    Employee {
        user_id: m.user_id,
        username: m.username,
        email: m.email,
        role: m.role,
        title: m.title,
        branch_id: m.branch_id,
        branch_name: m.branch_name,
        last_active: m.last_active,
        phone: m.phone,
        phone_source: m.phone_source,
        can_sms: m.can_sms,
    }
}

fn invalid(message: String) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

impl<M: rules::MemberRepository, R, H, W, A> MemberService<M, R, H, W, A> {
    async fn employee(&self, org_id: Uuid, user_id: Uuid) -> Result<Employee, DomainError> {
        let found = self.repository.find(org_id, user_id).await?;
        found.map(dto).ok_or_else(own_account::not_found)
    }

    /// Abre a conta. Sem palavra-passe indicada, gera uma e devolve-a, para o
    /// administrador a entregar: nunca uma fixa, que abria a conta a quem
    /// soubesse o endereço (R150).
    async fn open_account(
        &self,
        email: &str,
        cmd: &AddEmployeeReq,
    ) -> Result<(Uuid, Option<String>), DomainError> {
        let username = rules::username(cmd.username.as_deref(), email);
        let (password, temporary) = match &cmd.password {
            Some(p) => {
                validation::validate_password(p).map_err(invalid)?;
                (p.clone(), None)
            }
            None => {
                let p = crypto::random_hex(TEMPORARY_PASSWORD_BYTES);
                (p.clone(), Some(p))
            }
        };
        let hash = crypto::hash_password(&password).map_err(DomainError::internal)?;
        let id = self
            .repository
            .create_account(email, &username, &hash)
            .await?;
        Ok((id, temporary))
    }
}

impl<M, R, H, W, A> Members for MemberService<M, R, H, W, A>
where
    M: rules::MemberRepository,
    R: RoleRepository,
    H: RoleHolders,
    W: rules::Welcome,
    A: AuditSink,
{
    async fn list(&self, caller: &Caller, sees_phones: bool) -> Result<Vec<Employee>, DomainError> {
        let (org_id, viewer) = (caller.org_id(), caller.user_id());
        let found = self.repository.list(org_id, viewer, sees_phones).await?;
        Ok(found.into_iter().map(dto).collect())
    }

    async fn add(
        &self,
        caller: &Caller,
        cmd: AddEmployeeReq,
    ) -> Result<AddEmployeeResp, DomainError> {
        let org_id = caller.org_id();
        let email = validation::normalize_email(&cmd.email);
        validation::validate_email(&email).map_err(invalid)?;
        let domain = self.repository.email_domain(org_id).await?;
        rules::check_domain(&email, domain.as_deref())?;
        let role = rules::role(cmd.role.as_deref().unwrap_or("member"))?;
        let existing = self.repository.account_by_email(&email).await?;
        if let Some(id) = existing {
            if self.repository.is_elsewhere(org_id, id).await? {
                return Err(rules::belongs_elsewhere(&email));
            }
        }
        // Antes de abrir a conta: uma recusa não deixa uma conta sem dono.
        self.guard.check_system(caller, role).await?;
        let (user_id, temporary_password) = match existing {
            Some(id) => (id, None),
            None => self.open_account(&email, &cmd).await?,
        };
        let member = rules::NewMember {
            user_id,
            branch_id: cmd.branch_id,
            role,
            title: cmd.title.trim().to_string(),
        };
        if self.repository.enrol(org_id, &member).await? {
            self.welcome.joined(org_id, user_id).await;
        } else if cmd.role.is_some() {
            // Reenviar a mesma pessoa só lhe muda o papel se o pedido o disser.
            self.repository.set_role(org_id, user_id, role).await?;
        }
        let employee = self.employee(org_id, user_id).await?;
        record_text(&self.audit, caller, "member.added", &employee.email).await;
        Ok(AddEmployeeResp {
            employee,
            temporary_password,
        })
    }

    async fn update(
        &self,
        caller: &Caller,
        user_id: Uuid,
        cmd: UpdateEmployeeReq,
    ) -> Result<Employee, DomainError> {
        let org_id = caller.org_id();
        let role = cmd.role.as_deref().map(rules::role).transpose()?;
        if let Some(role) = role {
            // Um estranho recebe o «não encontrado» do fim, não a recusa do papel.
            if self.repository.is_active(org_id, user_id).await? {
                self.guard.check_system(caller, role).await?;
                self.repository.set_role(org_id, user_id, role).await?;
            }
        }
        if let Some(title) = &cmd.title {
            let title = title.trim();
            self.repository.set_title(org_id, user_id, title).await?;
        }
        if let Some(branch_id) = cmd.branch_id {
            let done = self.repository.set_branch(org_id, user_id, branch_id);
            done.await?;
        }
        self.employee(org_id, user_id).await
    }

    async fn remove(&self, caller: &Caller, user_id: Uuid) -> Result<(), DomainError> {
        let (org_id, actor) = (caller.org_id(), caller.user_id());
        rules::ensure_not_self(actor, user_id)?;
        if !self.repository.archive(org_id, user_id, actor).await? {
            return Err(own_account::not_found());
        }
        let target = user_id.to_string();
        record_text(&self.audit, caller, "member.removed", &target).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::role::tests::{caller, World, ANA, OWNER};
    use delonix_meet_domain::identity::authorization::SystemRole;
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const KNOWN: Uuid = Uuid::from_u128(40);
    const ELSEWHERE: Uuid = Uuid::from_u128(41);
    const CREATED: Uuid = Uuid::from_u128(42);

    #[derive(Default)]
    struct Org {
        writes: Mutex<Vec<String>>,
    }

    impl Org {
        fn write(&self, what: impl Into<String>) {
            self.writes.lock().unwrap().push(what.into());
        }
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut self.writes.lock().unwrap())
        }
    }

    #[async_trait::async_trait]
    impl rules::MemberRepository for &Org {
        async fn list(&self, _: Uuid, _: Uuid, _: bool) -> Result<Vec<rules::Member>, DomainError> {
            Ok(vec![])
        }
        async fn find(&self, _: Uuid, id: Uuid) -> Result<Option<rules::Member>, DomainError> {
            Ok([KNOWN, CREATED].contains(&id).then(|| rules::Member {
                user_id: id,
                username: "rui".into(),
                email: "rui@kaeso.ao".into(),
                role: "member".into(),
                title: String::new(),
                branch_id: None,
                branch_name: None,
                last_active: None,
                phone: None,
                phone_source: None,
                can_sms: false,
            }))
        }
        async fn is_active(&self, _: Uuid, id: Uuid) -> Result<bool, DomainError> {
            Ok(id == KNOWN)
        }
        async fn email_domain(&self, _: Uuid) -> Result<Option<String>, DomainError> {
            Ok(Some("kaeso.ao".into()))
        }
        async fn account_by_email(&self, email: &str) -> Result<Option<Uuid>, DomainError> {
            Ok(match email {
                "rui@kaeso.ao" => Some(KNOWN),
                "eva@kaeso.ao" => Some(ELSEWHERE),
                _ => None,
            })
        }
        async fn is_elsewhere(&self, _: Uuid, id: Uuid) -> Result<bool, DomainError> {
            Ok(id == ELSEWHERE)
        }
        async fn create_account(&self, _: &str, _: &str, _: &str) -> Result<Uuid, DomainError> {
            self.write("account");
            Ok(CREATED)
        }
        async fn enrol(&self, _: Uuid, m: &rules::NewMember) -> Result<bool, DomainError> {
            self.write("enrol");
            Ok(m.user_id == CREATED)
        }
        async fn set_role(&self, _: Uuid, _: Uuid, role: SystemRole) -> Result<(), DomainError> {
            self.write(format!("role {}", role.key()));
            Ok(())
        }
        async fn set_title(&self, _: Uuid, _: Uuid, title: &str) -> Result<(), DomainError> {
            self.write(format!("title {title}"));
            Ok(())
        }
        async fn set_branch(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<(), DomainError> {
            self.write("branch");
            Ok(())
        }
        async fn archive(&self, _: Uuid, id: Uuid, _: Uuid) -> Result<bool, DomainError> {
            Ok(id == KNOWN)
        }
    }

    #[async_trait::async_trait]
    impl rules::Welcome for &Org {
        async fn joined(&self, _: Uuid, _: Uuid) {
            self.write("welcome");
        }
    }

    fn service(org: &Org) -> MemberService<&Org, World, World, &Org, RecordingAuditSink> {
        MemberService {
            repository: org,
            guard: AssignmentGuard {
                roles: World,
                holders: World,
            },
            welcome: org,
            audit: RecordingAuditSink::default(),
        }
    }

    fn add(email: &str, role: Option<&str>) -> AddEmployeeReq {
        AddEmployeeReq {
            email: email.into(),
            username: None,
            password: None,
            title: String::new(),
            role: role.map(String::from),
            branch_id: None,
        }
    }

    #[tokio::test]
    async fn a_refused_entry_leaves_nothing_behind() {
        let org = Org::default();
        let s = service(&org);
        for (actor, cmd, code) in [
            (OWNER, add("x@outra.ao", None), "invalid_argument"),
            (
                OWNER,
                add("novo@kaeso.ao", Some("owner")),
                "invalid_argument",
            ),
            (OWNER, add("eva@kaeso.ao", None), "conflict"),
            (ANA, add("novo@kaeso.ao", Some("admin")), "authz.escalation"),
        ] {
            let refused = s.add(&caller(actor), cmd).await;
            assert_eq!(refused.err().unwrap().code, code);
        }
        assert!(org.take().is_empty());
    }

    #[tokio::test]
    async fn a_new_account_gets_its_password_once_and_a_known_one_never() {
        let org = Org::default();
        let s = service(&org);
        let owner = caller(OWNER);
        let new = s.add(&owner, add("novo@kaeso.ao", None)).await.unwrap();
        assert_eq!(new.temporary_password.unwrap().len(), 24);
        assert_eq!(org.take(), ["account", "enrol", "welcome"]);
        let known = s.add(&owner, add("rui@kaeso.ao", None)).await.unwrap();
        assert!(known.temporary_password.is_none());
        assert_eq!(org.take(), ["enrol"]);
        s.add(&owner, add("rui@kaeso.ao", Some("admin")))
            .await
            .unwrap();
        assert_eq!(org.take(), ["enrol", "role admin"]);
    }

    #[tokio::test]
    async fn a_stranger_is_not_found_and_nobody_removes_themselves() {
        let org = Org::default();
        let s = service(&org);
        let owner = caller(OWNER);
        let cmd = UpdateEmployeeReq {
            role: Some("admin".into()),
            title: None,
            branch_id: None,
        };
        let stranger = s.update(&owner, ELSEWHERE, cmd).await;
        assert_eq!(stranger.err().unwrap().code, "not_found");
        assert!(org.take().is_empty());
        let codes = [
            s.remove(&owner, ELSEWHERE).await.err().unwrap().code,
            s.remove(&owner, OWNER).await.err().unwrap().code,
        ];
        assert_eq!(codes, ["not_found", "invalid_argument"]);
        assert!(s.remove(&owner, KNOWN).await.is_ok());
    }
}
