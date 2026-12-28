//! Importação de pessoas por CSV: ler o ficheiro e resolver papéis e
//! departamentos pelo nome.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub use crate::identity::api_key::RepositoryError;
use crate::identity::{authorization::SystemRole, validation};

const MAX_LINES: usize = 1000;

/// Separa uma linha de CSV (aspas duplas; `;` também serve de separador se não houver vírgula).
fn split_csv_line(line: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            c if c == sep && !quoted => out.push(std::mem::take(&mut cur).trim().to_string()),
            c => cur.push(c),
        }
    }
    out.push(cur.trim().to_string());
    out
}

/// Uma linha do ficheiro. Uma célula vazia é `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRow {
    /// Número da linha no ficheiro (o cabeçalho é a 1).
    pub line: usize,
    pub email: String,
    pub role: Option<String>,
    pub department: Option<String>,
    pub delivery: Option<String>,
}

#[derive(Debug)]
pub struct ImportFile {
    pub rows: Vec<ImportRow>,
    /// Com a coluna presente, uma célula vazia TIRA o departamento; sem ela, o
    /// departamento fica como está.
    pub sets_department: bool,
}

impl ImportFile {
    pub fn parse(csv: &str) -> Result<Self, DomainError> {
        let text = csv.trim_start_matches('\u{feff}');
        let mut lines = text
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty());
        let Some((_, header)) = lines.next() else {
            return Err(DomainError::invalid("import.empty", "CSV vazio")
                .with_field("csv", "cabeçalho + linhas"));
        };
        let sep = if header.contains(',') { ',' } else { ';' };
        let columns: Vec<String> = split_csv_line(header, sep)
            .into_iter()
            .map(|c| c.to_lowercase())
            .collect();
        let column = |name: &str| columns.iter().position(|c| c == name);
        let Some(email) = column("email").or_else(|| column("correio")) else {
            return Err(DomainError::invalid(
                "import.missing_email_column",
                "falta a coluna email",
            )
            .with_field("csv", "cabeçalho com email"));
        };
        let role = column("role").or_else(|| column("papel"));
        let department = column("department").or_else(|| column("departamento"));
        let delivery = column("delivery");
        let body: Vec<(usize, &str)> = lines.collect();
        if body.len() > MAX_LINES {
            return Err(DomainError::invalid(
                "import.too_many_lines",
                format!("no máximo {MAX_LINES} linhas"),
            )
            .with_field("csv", "≤ 1000 linhas"));
        }
        let rows = body.into_iter().map(|(index, raw)| {
            let cells = split_csv_line(raw, sep);
            let cell = |at: Option<usize>| {
                let value = cells.get(at?)?.trim();
                (!value.is_empty()).then(|| value.to_string())
            };
            ImportRow {
                line: index + 1,
                email: validation::normalize_email(&cell(Some(email)).unwrap_or_default()),
                role: cell(role),
                department: cell(department),
                delivery: cell(delivery),
            }
        });
        Ok(Self {
            rows: rows.collect(),
            sets_department: department.is_some(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct NamedRole {
    pub id: Uuid,
    pub system_key: Option<String>,
    pub name: String,
}

/// Os papéis e departamentos da organização, para os achar pelo nome.
#[derive(Debug, Clone, Default)]
pub struct ImportCatalog {
    pub roles: Vec<NamedRole>,
    pub departments: Vec<(Uuid, String)>,
}

impl ImportCatalog {
    /// Pela chave de sistema ou pelo nome; sem papel, é um Membro.
    pub fn role(&self, wanted: Option<&str>) -> Result<Uuid, DomainError> {
        let member = SystemRole::Member.key();
        let Some(wanted) = wanted else {
            let role = self
                .roles
                .iter()
                .find(|r| r.system_key.as_deref() == Some(member));
            return Ok(role.map(|r| r.id).unwrap_or_default());
        };
        let role = self.roles.iter().find(|r| {
            r.system_key.as_deref() == Some(wanted) || r.name.eq_ignore_ascii_case(wanted)
        });
        role.map(|r| r.id).ok_or_else(|| {
            DomainError::invalid(
                "import.unknown_role",
                format!("papel desconhecido: {wanted}"),
            )
        })
    }

    pub fn department(&self, wanted: Option<&str>) -> Result<Option<Uuid>, DomainError> {
        let Some(wanted) = wanted else {
            return Ok(None);
        };
        let found = self
            .departments
            .iter()
            .find(|d| d.1.eq_ignore_ascii_case(wanted));
        found.map(|d| Some(d.0)).ok_or_else(|| {
            DomainError::invalid(
                "import.unknown_department",
                format!("departamento desconhecido: {wanted}"),
            )
        })
    }
}

/// Quem já pertence à organização, activo ou suspenso.
#[derive(Debug, Clone)]
pub struct KnownMember {
    pub user_id: Uuid,
    pub active: bool,
    pub archived_reason: Option<String>,
    pub role_id: Uuid,
    pub department_id: Option<Uuid>,
}

impl KnownMember {
    pub fn ensure_active(&self) -> Result<(), DomainError> {
        if self.active {
            return Ok(());
        }
        let reason = self.archived_reason.as_deref().unwrap_or_default();
        Err(DomainError::precondition(
            "import.member_suspended",
            format!("membro suspenso ({reason}) — reactive-o"),
        ))
    }
}

/// Um convite que ainda vale.
#[derive(Debug, Clone)]
pub struct OpenInvitation {
    pub id: Uuid,
    pub role_id: Uuid,
    pub department_id: Option<Uuid>,
}

#[async_trait]
pub trait ImportRepository: Send + Sync {
    async fn catalog(&self, org_id: Uuid) -> Result<ImportCatalog, RepositoryError>;
    async fn open_invitation(
        &self,
        org_id: Uuid,
        email: &str,
    ) -> Result<Option<OpenInvitation>, RepositoryError>;
}

#[async_trait]
pub trait KnownMembers: Send + Sync {
    async fn by_email(&self, org_id: Uuid, email: &str)
        -> Result<Option<KnownMember>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_line_split_handles_quotes_and_separators() {
        assert_eq!(
            split_csv_line("a@b.co, \"Silva, Ana\" ,Membro", ','),
            vec!["a@b.co", "Silva, Ana", "Membro"]
        );
        assert_eq!(
            split_csv_line("x;\"diz \"\"olá\"\"\";", ';'),
            vec!["x", "diz \"olá\"", ""]
        );
    }

    #[test]
    fn the_file_is_read_by_column_name_in_either_language() {
        let csv = "\u{feff}papel;correio\n\nMembro; Ana@Kaeso.AO \n;rui@kaeso.ao";
        let file = ImportFile::parse(csv).unwrap();
        assert!(!file.sets_department);
        let seen: Vec<_> = file
            .rows
            .iter()
            .map(|r| (r.line, r.email.as_str(), r.role.as_deref()))
            .collect();
        let expected = [
            (3, "ana@kaeso.ao", Some("Membro")),
            (4, "rui@kaeso.ao", None),
        ];
        assert_eq!(seen, expected);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_refused_whole() {
        let long = format!("email\n{}", "a@b.co\n".repeat(1001));
        let cases = [
            ("", "import.empty"),
            ("nome\nAna", "import.missing_email_column"),
            (&long, "import.too_many_lines"),
        ];
        for (csv, code) in cases {
            assert_eq!(ImportFile::parse(csv).unwrap_err().code, code);
        }
    }

    #[test]
    fn roles_are_found_by_key_or_name() {
        let role = |key: Option<&str>, name: &str| NamedRole {
            id: Uuid::new_v4(),
            system_key: key.map(String::from),
            name: name.into(),
        };
        let catalog = ImportCatalog {
            roles: vec![role(Some("member"), "Membro"), role(None, "Recepção")],
            departments: vec![],
        };
        let ids: Vec<Uuid> = catalog.roles.iter().map(|r| r.id).collect();
        assert_eq!(catalog.role(None).unwrap(), ids[0]);
        assert_eq!(catalog.role(Some("member")).unwrap(), ids[0]);
        assert_eq!(catalog.role(Some("RECEPçãO")).unwrap(), ids[1]);
        let unknown = catalog.role(Some("Chefe")).unwrap_err();
        assert_eq!(unknown.code, "import.unknown_role");
        assert!(catalog.department(Some("RH")).is_err());
    }
}
