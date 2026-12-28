//! Casos de uso das regras de entrada.

use delonix_meet_core::DomainError;
use delonix_meet_domain::organization::entry_rules as rules;
use delonix_meet_facade::entry_rules::{AttendanceLog, EntryRules, EntryRulesAdmin, EntryRulesReq};
use delonix_meet_facade::Caller;
use seiva_core::ports::{AuditEntry, AuditSink};
use uuid::Uuid;

pub struct EntryRulesService<R, A> {
    pub repository: R,
    pub audit: A,
}

fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

fn dto(r: rules::EntryRules) -> EntryRules {
    EntryRules {
        create_account_on_first_login: r.create_account_on_first_login,
        approved_domains: r.approved_domains,
        suspend_on_odoo_exit: r.suspend_on_odoo_exit,
        external_guest_ttl_hours: r.external_guest_ttl_hours,
        attendance_log: AttendanceLog {
            enabled: false,
            available: false,
            reason: "não existe integração com hr.attendance nesta instalação",
        },
        updated_at: r.updated_at,
    }
}

fn summary(r: &rules::EntryRules) -> serde_json::Value {
    serde_json::json!({
        "create_account_on_first_login": r.create_account_on_first_login,
        "approved_domains": r.approved_domains,
        "suspend_on_odoo_exit": r.suspend_on_odoo_exit,
        "external_guest_ttl_hours": r.external_guest_ttl_hours,
    })
}

impl<R: rules::EntryRulesRepository, A: AuditSink> EntryRulesService<R, A> {
    /// As regras em vigor, para quem as aplica (convites, Odoo).
    pub async fn of(&self, org_id: Uuid) -> Result<EntryRules, DomainError> {
        self.repository.load(org_id).await.map(dto).map_err(boom)
    }
}

impl<R: rules::EntryRulesRepository, A: AuditSink> EntryRulesAdmin for EntryRulesService<R, A> {
    async fn get(&self, caller: &Caller) -> Result<EntryRules, DomainError> {
        self.of(caller.org_id()).await
    }

    async fn replace(
        &self,
        caller: &Caller,
        cmd: EntryRulesReq,
    ) -> Result<EntryRules, DomainError> {
        if cmd.attendance_log_enabled {
            return Err(DomainError::precondition(
                "entry_rules.attendance_unavailable",
                "o registo de presenças só se liga quando existir a integração com hr.attendance",
            ));
        }
        rules::validate_guest_hours(cmd.external_guest_ttl_hours)?;
        let after = rules::EntryRules {
            create_account_on_first_login: cmd.create_account_on_first_login,
            approved_domains: rules::approved_domains(&cmd.approved_domains)?,
            suspend_on_odoo_exit: cmd.suspend_on_odoo_exit,
            external_guest_ttl_hours: cmd.external_guest_ttl_hours,
            updated_at: None,
        };
        let (org_id, user_id) = (caller.org_id(), caller.user_id());
        let before = self.repository.load(org_id).await.map_err(boom)?;
        let saved = self.repository.save(org_id, user_id, &after).await;
        saved.map_err(boom)?;
        let change = serde_json::json!({"before": summary(&before), "after": summary(&after)});
        let entry = AuditEntry::new(user_id.to_string(), "entry_rules.updated", "ok")
            .in_tenant(Some(org_id.to_string()))
            .with_detail("summary", change.to_string())
            .redacted();
        let _ = self.audit.record(&entry).await;
        self.of(org_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rules::RepositoryError;
    use seiva_core::testing::RecordingAuditSink;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeRepo(Mutex<HashMap<Uuid, rules::EntryRules>>);

    #[async_trait::async_trait]
    impl rules::EntryRulesRepository for FakeRepo {
        async fn load(&self, org_id: Uuid) -> Result<rules::EntryRules, RepositoryError> {
            let saved = self.0.lock().unwrap().get(&org_id).cloned();
            Ok(saved.unwrap_or_default())
        }
        async fn save(
            &self,
            org_id: Uuid,
            _: Uuid,
            rules: &rules::EntryRules,
        ) -> Result<(), RepositoryError> {
            self.0.lock().unwrap().insert(org_id, rules.clone());
            Ok(())
        }
    }

    fn asked() -> EntryRulesReq {
        EntryRulesReq {
            create_account_on_first_login: false,
            approved_domains: vec!["@Kaeso.ao".into()],
            suspend_on_odoo_exit: true,
            external_guest_ttl_hours: 48,
            attendance_log_enabled: false,
        }
    }

    #[tokio::test]
    async fn rules_belong_to_one_organization() {
        let s = EntryRulesService {
            repository: FakeRepo::default(),
            audit: RecordingAuditSink::default(),
        };
        let caller = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        let saved = s.replace(&caller, asked()).await.ok().unwrap();
        assert_eq!(saved.approved_domains, ["kaeso.ao"]);
        assert_eq!(saved.external_guest_ttl_hours, 48);
        let other = s.of(Uuid::new_v4()).await.ok().unwrap();
        assert!(other.approved_domains.is_empty() && !other.suspend_on_odoo_exit);
    }

    #[tokio::test]
    async fn a_refused_request_changes_nothing() {
        let s = EntryRulesService {
            repository: FakeRepo::default(),
            audit: RecordingAuditSink::default(),
        };
        let caller = Caller::verified(Uuid::new_v4(), Uuid::new_v4());
        let mut cases = [asked(), asked(), asked()];
        cases[0].attendance_log_enabled = true;
        cases[1].external_guest_ttl_hours = 0;
        cases[2].approved_domains = vec!["sem-ponto".into()];
        let codes = [
            "entry_rules.attendance_unavailable",
            "entry_rules.invalid_ttl",
            "entry_rules.invalid_domain",
        ];
        for (cmd, code) in cases.into_iter().zip(codes) {
            assert_eq!(s.replace(&caller, cmd).await.err().unwrap().code, code);
        }
        assert!(s.repository.0.lock().unwrap().is_empty());
    }
}
