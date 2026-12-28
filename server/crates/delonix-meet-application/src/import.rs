//! Importar pessoas por CSV.
//!
//! Idempotente: quem já está como o ficheiro pede fica igual; um convite
//! pendente é actualizado, nunca duplicado; ninguém é criado como conta.

use std::collections::BTreeSet;

use delonix_meet_core::DomainError;
use delonix_meet_domain::identity::validation;
use delonix_meet_domain::organization::{
    bulk::{BulkAction, MemberAdministration},
    directory::outside_department,
    import::{self as rules, ImportCatalog, ImportFile, ImportRow, KnownMember, OpenInvitation},
};
use delonix_meet_facade::import::{Import, ImportLine, ImportReport, ImportReq};
use delonix_meet_facade::{invitation::CreateInvitationReq, Caller};
use seiva_core::ports::AuditSink;
use uuid::Uuid;

use crate::bulk::{record, refused, InvitationActions};

pub struct ImportService<R, M, I, A> {
    pub repository: R,
    pub members: M,
    pub invitations: I,
    pub audit: A,
}

/// O que acontece a uma linha.
#[derive(Default)]
struct Outcome {
    name: &'static str,
    invitation_id: Option<Uuid>,
    token: Option<String>,
}

impl Outcome {
    fn of(name: &'static str, invitation_id: Option<Uuid>) -> Self {
        Self {
            name,
            invitation_id,
            token: None,
        }
    }
}

/// O pedido de uma linha, com os nomes já resolvidos.
struct Wanted<'a> {
    row: &'a ImportRow,
    role_id: Uuid,
    department_id: Option<Uuid>,
    sets_department: bool,
}

/// Quem importa, e como.
struct Run<'a> {
    caller: &'a Caller,
    within: Option<Uuid>,
    dry_run: bool,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

impl<R, M, I, A> ImportService<R, M, I, A>
where
    R: rules::ImportRepository,
    M: MemberAdministration + rules::KnownMembers,
    I: InvitationActions,
    A: AuditSink,
{
    async fn update_member(
        &self,
        run: &Run<'_>,
        want: &Wanted<'_>,
        member: KnownMember,
    ) -> Result<Outcome, DomainError> {
        let Run { caller, within, .. } = *run;
        member.ensure_active()?;
        let leaves = want.sets_department && want.department_id != within;
        if within.is_some() && (member.department_id != within || leaves) {
            return Err(outside_department());
        }
        let new_role = want.row.role.is_some() && member.role_id != want.role_id;
        let new_department = want.sets_department && want.department_id != member.department_id;
        if !new_role && !new_department {
            return Ok(Outcome::of("unchanged", None));
        }
        if run.dry_run {
            if new_role {
                self.invitations
                    .ensure_can_assign(caller, want.role_id)
                    .await?;
            }
            return Ok(Outcome::of("would_update", None));
        }
        let (org_id, user_id) = (caller.org_id(), member.user_id);
        if new_role {
            self.members
                .assign_role(org_id, caller.user_id(), user_id, want.role_id)
                .await?;
        }
        if new_department {
            self.members
                .set_department(org_id, user_id, want.department_id)
                .await?;
            let summary = serde_json::json!({
                "user_id": user_id, "before": member.department_id,
                "after": want.department_id, "via": "import",
            });
            record(&self.audit, caller, "member.department_changed", summary).await;
        }
        Ok(Outcome::of("updated", None))
    }

    async fn update_invitation(
        &self,
        run: &Run<'_>,
        want: &Wanted<'_>,
        open: OpenInvitation,
    ) -> Result<Outcome, DomainError> {
        let new_role = want.row.role.is_some() && want.role_id != open.role_id;
        let new_department = want.sets_department && want.department_id != open.department_id;
        if !new_role && !new_department {
            return Ok(Outcome::of("unchanged", Some(open.id)));
        }
        // Antes de escrever: um papel não muda se o departamento for recusado, e
        // a simulação responde o mesmo que a importação.
        let within = run.within;
        let leaves = new_department && want.department_id != within;
        if within.is_some() && (open.department_id != within || leaves) {
            return Err(outside_department());
        }
        if run.dry_run {
            return Ok(Outcome::of("would_update", Some(open.id)));
        }
        let changes = [
            new_role.then_some(BulkAction::ChangeRole(Some(want.role_id))),
            new_department.then_some(BulkAction::ChangeDepartment(want.department_id)),
        ];
        for change in changes.into_iter().flatten() {
            self.invitations
                .act(run.caller, run.within, change, open.id)
                .await?;
        }
        Ok(Outcome::of("updated", Some(open.id)))
    }

    async fn line(
        &self,
        run: &Run<'_>,
        catalog: &ImportCatalog,
        sets_department: bool,
        row: &ImportRow,
        seen: &mut BTreeSet<String>,
    ) -> Result<Outcome, DomainError> {
        let org_id = run.caller.org_id();
        validation::validate_email(&row.email)
            .map_err(|m| DomainError::invalid("import.invalid_email", m))?;
        if !seen.insert(row.email.clone()) {
            return Err(DomainError::invalid(
                "import.duplicate_in_file",
                "correio repetido no ficheiro",
            ));
        }
        let want = Wanted {
            row,
            role_id: catalog.role(row.role.as_deref())?,
            department_id: catalog.department(row.department.as_deref())?,
            sets_department,
        };
        if let Some(member) = self.members.by_email(org_id, &row.email).await? {
            return self.update_member(run, &want, member).await;
        }
        let open = self.repository.open_invitation(org_id, &row.email).await;
        if let Some(open) = open.map_err(boom)? {
            return self.update_invitation(run, &want, open).await;
        }
        if run.dry_run {
            self.invitations
                .ensure_can_assign(run.caller, want.role_id)
                .await?;
            return Ok(Outcome::of("would_invite", None));
        }
        let cmd = CreateInvitationReq {
            email: row.email.clone(),
            role_id: want.role_id,
            department_id: want.department_id,
            delivery: row.delivery.clone(),
            expires_in_hours: None,
        };
        let (id, token) = self.invitations.invite(run.caller, run.within, cmd).await?;
        Ok(Outcome {
            token: Some(token),
            ..Outcome::of("invited", Some(id))
        })
    }
}

impl<R, M, I, A> Import for ImportService<R, M, I, A>
where
    R: rules::ImportRepository,
    M: MemberAdministration + rules::KnownMembers,
    I: InvitationActions,
    A: AuditSink,
{
    async fn run(
        &self,
        caller: &Caller,
        within: Option<Uuid>,
        cmd: ImportReq,
    ) -> Result<ImportReport, DomainError> {
        let file = ImportFile::parse(&cmd.csv)?;
        let catalog = self.repository.catalog(caller.org_id()).await;
        let catalog = catalog.map_err(boom)?;
        let run = Run {
            caller,
            within,
            dry_run: cmd.dry_run,
        };
        let mut seen = BTreeSet::new();
        let mut report = ImportReport {
            dry_run: cmd.dry_run,
            lines: Vec::new(),
            invited: 0,
            updated: 0,
            unchanged: 0,
            errors: 0,
        };
        for row in &file.rows {
            let done = self
                .line(&run, &catalog, file.sets_department, row, &mut seen)
                .await;
            let (outcome, code, message) = match done {
                Ok(o) => (o, None, None),
                Err(e) => {
                    let item = refused("member", Uuid::nil(), e);
                    (Outcome::of("error", None), item.code, item.message)
                }
            };
            match outcome.name {
                "invited" | "would_invite" => report.invited += 1,
                "updated" | "would_update" => report.updated += 1,
                "error" => report.errors += 1,
                _ => report.unchanged += 1,
            }
            report.lines.push(ImportLine {
                line: row.line,
                email: row.email.clone(),
                outcome: outcome.name.into(),
                code,
                message,
                invitation_id: outcome.invitation_id,
                token: outcome.token,
            });
        }
        if !cmd.dry_run {
            let summary = serde_json::json!({
                "invited": report.invited, "updated": report.updated,
                "unchanged": report.unchanged, "errors": report.errors,
            });
            record(&self.audit, caller, "users.imported", summary).await;
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_domain::organization::bulk::MemberSnapshot;
    use rules::{NamedRole, RepositoryError};
    use seiva_core::testing::RecordingAuditSink;
    use std::sync::Mutex;

    const MEMBER: Uuid = Uuid::from_u128(1);
    const ADMIN: Uuid = Uuid::from_u128(2);
    const RH: Uuid = Uuid::from_u128(3);
    const TI: Uuid = Uuid::from_u128(4);

    struct Repo;

    #[async_trait::async_trait]
    impl rules::ImportRepository for Repo {
        async fn catalog(&self, _: Uuid) -> Result<ImportCatalog, RepositoryError> {
            let role = |id, key: &str, name: &str| NamedRole {
                id,
                system_key: Some(key.into()),
                name: name.into(),
            };
            Ok(ImportCatalog {
                roles: vec![
                    role(MEMBER, "member", "Membro"),
                    role(ADMIN, "admin", "Administrador"),
                ],
                departments: vec![(RH, "RH".into()), (TI, "TI".into())],
            })
        }
        async fn open_invitation(
            &self,
            _: Uuid,
            email: &str,
        ) -> Result<Option<OpenInvitation>, RepositoryError> {
            Ok((email == "pendente@kaeso.ao").then_some(OpenInvitation {
                id: Uuid::nil(),
                role_id: MEMBER,
                department_id: Some(RH),
            }))
        }
    }

    /// Escreve o que lhe pedem, membros e convites juntos.
    #[derive(Default)]
    struct World(Mutex<Vec<String>>);

    impl World {
        fn write(&self, what: String) {
            self.0.lock().unwrap().push(what);
        }
    }

    #[async_trait::async_trait]
    impl MemberAdministration for &World {
        async fn find(&self, _: Uuid, _: Uuid) -> Result<Option<MemberSnapshot>, DomainError> {
            Ok(None)
        }
        async fn assign_role(
            &self,
            _: Uuid,
            _: Uuid,
            _: Uuid,
            _: Uuid,
        ) -> Result<bool, DomainError> {
            self.write("role".into());
            Ok(true)
        }
        async fn set_department(
            &self,
            _: Uuid,
            _: Uuid,
            _: Option<Uuid>,
        ) -> Result<bool, DomainError> {
            self.write("department".into());
            Ok(true)
        }
        async fn suspend(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<bool, DomainError> {
            Ok(false)
        }
        async fn reactivate(&self, _: Uuid, _: Uuid) -> Result<bool, DomainError> {
            Ok(false)
        }
    }

    #[async_trait::async_trait]
    impl rules::KnownMembers for &World {
        async fn by_email(&self, _: Uuid, email: &str) -> Result<Option<KnownMember>, DomainError> {
            let known = ["ana@kaeso.ao", "suspensa@kaeso.ao"].contains(&email);
            Ok(known.then(|| KnownMember {
                user_id: Uuid::nil(),
                active: email == "ana@kaeso.ao",
                archived_reason: Some("inactive".into()),
                role_id: MEMBER,
                department_id: Some(RH),
            }))
        }
    }

    #[async_trait::async_trait]
    impl InvitationActions for &World {
        async fn invite(
            &self,
            _: &Caller,
            _: Option<Uuid>,
            cmd: CreateInvitationReq,
        ) -> Result<(Uuid, String), DomainError> {
            self.write(format!("invite {}", cmd.email));
            Ok((Uuid::nil(), "dlxi_novo".into()))
        }
        async fn ensure_can_assign(&self, _: &Caller, role_id: Uuid) -> Result<(), DomainError> {
            if role_id == ADMIN {
                return Err(DomainError::forbidden("authz.escalation"));
            }
            Ok(())
        }
        async fn act(
            &self,
            _: &Caller,
            _: Option<Uuid>,
            action: BulkAction,
            _: Uuid,
        ) -> Result<(bool, Option<String>), DomainError> {
            self.write(format!("{action:?}"));
            Ok((true, None))
        }
    }

    async fn import(
        world: &World,
        within: Option<Uuid>,
        dry_run: bool,
        csv: &str,
    ) -> Vec<(String, Option<String>)> {
        let service = ImportService {
            repository: Repo,
            members: world,
            invitations: world,
            audit: RecordingAuditSink::default(),
        };
        let who = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        let csv = csv.to_string();
        let report = service.run(&who, within, ImportReq { csv, dry_run }).await;
        let lines = report.ok().unwrap().lines.into_iter();
        lines.map(|l| (l.outcome, l.code)).collect()
    }

    fn names(lines: &[(String, Option<String>)]) -> Vec<&str> {
        lines
            .iter()
            .map(|(outcome, code)| code.as_deref().unwrap_or(outcome))
            .collect()
    }

    const FILE: &str = "email,role,department\n\
        nova@kaeso.ao,,TI\n\
        nova@kaeso.ao,,TI\n\
        ana@kaeso.ao,Membro,TI\n\
        pendente@kaeso.ao,,RH\n\
        suspensa@kaeso.ao,,RH\n\
        mau-correio,,\n\
        outra@kaeso.ao,Chefe,\n";

    #[tokio::test]
    async fn each_line_has_its_own_outcome() {
        let world = World::default();
        let lines = import(&world, None, false, FILE).await;
        let expected = [
            "invited",
            "import.duplicate_in_file",
            "updated",
            "unchanged",
            "import.member_suspended",
            "import.invalid_email",
            "import.unknown_role",
        ];
        assert_eq!(names(&lines), expected);
        let writes = world.0.lock().unwrap().clone();
        assert_eq!(writes, ["invite nova@kaeso.ao", "department"]);
    }

    #[tokio::test]
    async fn a_dry_run_writes_nothing_and_still_refuses_an_escalation() {
        let world = World::default();
        let lines = import(&world, None, true, FILE).await;
        assert_eq!(
            names(&lines)[..3],
            ["would_invite", "import.duplicate_in_file", "would_update"]
        );
        let csv = "email,role\nana@kaeso.ao,admin\nnova@kaeso.ao,admin";
        let lines = import(&world, None, true, csv).await;
        assert_eq!(names(&lines), ["authz.escalation", "authz.escalation"]);
        assert!(world.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_department_manager_does_not_move_invitations_out() {
        let world = World::default();
        for csv in [
            "email,role,department\npendente@kaeso.ao,admin,TI",
            "email,department\npendente@kaeso.ao,",
        ] {
            for dry_run in [true, false] {
                let lines = import(&world, Some(RH), dry_run, csv).await;
                assert_eq!(names(&lines), ["authz.missing_capability"]);
            }
        }
        assert!(world.0.lock().unwrap().is_empty());
        // Quem gere a organização toda continua a poder.
        let csv = "email,department\npendente@kaeso.ao,TI";
        let lines = import(&world, None, false, csv).await;
        assert_eq!(names(&lines), ["updated"]);
    }

    #[tokio::test]
    async fn a_department_manager_does_not_move_members_out() {
        let world = World::default();
        let csv = "email,department\nana@kaeso.ao,TI";
        for within in [RH, TI] {
            let lines = import(&world, Some(within), false, csv).await;
            assert_eq!(names(&lines), ["authz.missing_capability"]);
        }
        assert!(world.0.lock().unwrap().is_empty());
    }
}
