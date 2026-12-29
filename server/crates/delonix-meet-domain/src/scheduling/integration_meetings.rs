//! As reuniões que um sistema externo gere com uma chave de API: sempre as da
//! organização da chave, nunca as de quem lá trabalha noutra.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

use super::{
    meeting_booking::{NewMeeting, DESCRIPTION_MAX_CHARS},
    session_options::Options,
};

const TITLE_MAX_CHARS: usize = 120;
const EXTERNAL_REF_MAX_CHARS: usize = 200;
pub const MAX_INVITEES: usize = 200;

#[derive(Debug, Clone)]
pub struct Meeting {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub title: String,
    pub starts_at: DateTime<Utc>,
    pub duration_min: i32,
    pub kind: String,
    pub room_code: Option<String>,
}

/// O que vem ausente fica como está.
#[derive(Debug, Clone, Default)]
pub struct Change {
    pub title: Option<String>,
    pub description: Option<String>,
    pub starts_at: Option<DateTime<Utc>>,
    pub duration_min: Option<i32>,
}

fn bad(message: &'static str) -> DomainError {
    DomainError::invalid("invalid_argument", message)
}

pub fn clean_title(raw: &str) -> Result<String, DomainError> {
    some_title(raw).ok_or_else(|| bad("title não pode ser vazio"))
}

/// O título de uma reunião nova.
pub fn required_title(raw: &str) -> Result<String, DomainError> {
    some_title(raw).ok_or_else(|| bad("title é obrigatório"))
}

fn some_title(raw: &str) -> Option<String> {
    let title: String = raw.trim().chars().take(TITLE_MAX_CHARS).collect();
    (!title.is_empty()).then_some(title)
}

pub fn ensure_kind(kind: &str) -> Result<(), DomainError> {
    match kind {
        "video" | "voice" => Ok(()),
        _ => Err(bad("kind tem de ser 'video' ou 'voice'")),
    }
}

/// A referência do sistema chamador; em branco é como não a ter.
#[must_use]
pub fn clean_external_ref(raw: Option<&str>) -> Option<String> {
    let text: String = raw?.trim().chars().take(EXTERNAL_REF_MAX_CHARS).collect();
    (!text.is_empty()).then_some(text)
}

pub fn ensure_duration(minutes: i32) -> Result<(), DomainError> {
    if (1..=24 * 60).contains(&minutes) {
        return Ok(());
    }
    Err(bad("duration_min tem de estar entre 1 e 1440"))
}

pub fn ensure_invitee_count(count: usize) -> Result<(), DomainError> {
    if count <= MAX_INVITEES {
        return Ok(());
    }
    Err(bad("máximo de 200 convidados"))
}

impl Change {
    /// Limpa os textos e recusa o que não serve, antes de se escrever.
    pub fn checked(self) -> Result<Self, DomainError> {
        self.duration_min.map(ensure_duration).transpose()?;
        let description = self.description.as_deref();
        Ok(Self {
            title: self.title.as_deref().map(clean_title).transpose()?,
            description: description
                .map(|d| d.trim().chars().take(DESCRIPTION_MAX_CHARS).collect()),
            ..self
        })
    }
}

/// O endereço em minúsculas, se servir de identidade de conta.
#[must_use]
pub fn usable_email(raw: &str) -> Option<String> {
    let e = raw.trim().to_lowercase();
    // Validação deliberadamente mínima: o Odoo já valida, e regras apertadas
    // rejeitam endereços válidos. Só garantimos algo utilizável como chave.
    if e.len() < 3 || e.len() > 254 || !e.contains('@') || e.starts_with('@') || e.ends_with('@') {
        return None;
    }
    // Rejeita a forma com nome («Ana Silva» <ana@x.ao>) e listas separadas por
    // vírgula. Não é teoria: uma BD real de produção tem estes valores no campo
    // `email` do contacto, e sem isto criávamos um utilizador cujo email é a
    // linha toda — que depois nunca corresponde a login nenhum.
    if e.chars()
        .any(|c| c.is_whitespace() || matches!(c, '<' | '>' | ',' | ';' | '"'))
    {
        return None;
    }
    // Exactamente um '@', e algo de cada lado.
    let mut parts = e.split('@');
    let (local, domain) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || local.is_empty() || !domain.contains('.') {
        return None;
    }
    Some(e)
}

/// A quem corresponde um email, visto da organização da chave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolved {
    User(Uuid),
    /// O email existe mas pertence a utilizador de OUTRA organização. Não o
    /// arrastamos para cá: uma chave de API não pode capturar utilizadores de
    /// outro tenant só por saber o endereço.
    ForeignOrg,
    /// O email é de um domínio que NÃO é o da organização da chave, e a conta
    /// não existe (ou é órfã). Criá-la aqui era ocupar a identidade de alguém
    /// de outra empresa: a conta nascia membro desta org, e a empresa dona do
    /// domínio já não a conseguia adicionar (409, R122) (R151).
    OutsideDomain,
    Invalid,
}

impl Resolved {
    /// Sem uma pessoa real como anfitriã, a sala fica sem quem admita.
    pub fn host(self) -> Result<Uuid, DomainError> {
        match self {
            Self::User(id) => Ok(id),
            Self::ForeignOrg => Err(DomainError::conflict(
                "conflict",
                "o anfitrião pertence a outra organização",
            )),
            Self::OutsideDomain => Err(DomainError::precondition(
                "meeting.host_outside_org_domain",
                "o anfitrião não tem conta e o email não é do domínio da organização",
            )),
            Self::Invalid => Err(bad("host_email inválido")),
        }
    }

    /// Porque é que um convidado ficou de fora.
    #[must_use]
    pub fn refusal(self) -> Option<&'static str> {
        match self {
            Self::User(_) => None,
            Self::ForeignOrg => Some("o utilizador pertence a outra organização"),
            Self::OutsideDomain => Some("o email não é do domínio da organização e não tem conta"),
            Self::Invalid => Some("email inválido"),
        }
    }
}

/// As pessoas da organização da chave, por email.
#[async_trait]
pub trait OrgPeople: Send + Sync {
    /// Cria a conta de quem ainda não a tem, se o domínio for o da organização.
    /// Nunca traz para cá quem já é de outra, nem desarquiva ninguém.
    async fn resolve(
        &self,
        org_id: Uuid,
        email: &str,
        name: Option<&str>,
    ) -> Result<Resolved, DomainError>;
}

/// O link de entrada numa sala, no domínio da organização.
#[async_trait]
pub trait RoomLinks: Send + Sync {
    async fn link(&self, org_id: Uuid, room_code: &str) -> String;
}

/// Marcar uma reunião em nome do anfitrião.
#[async_trait]
pub trait IntegrationBooking: Send + Sync {
    /// O que fica por enviar depois de gravar.
    type Pending: Send;

    /// `sessions.create` do anfitrião, na organização da chave (ADR-0008 §1).
    async fn ensure_may_create(&self, org_id: Uuid, host: Uuid) -> Result<(), DomainError>;
    /// Abre a sala, já com as opções da reunião, e devolve o código.
    async fn open_room(
        &self,
        host: Uuid,
        title: &str,
        options: &Options,
        e2ee: bool,
    ) -> Result<String, DomainError>;
    /// A reunião, a referência e o registo do `meeting.created` numa só
    /// transacção. `None` = outro pedido gravou esta referência primeiro, e
    /// deste não ficou nada.
    async fn book(
        &self,
        org_id: Uuid,
        new: &NewMeeting,
        external_ref: Option<&str>,
    ) -> Result<Option<(Uuid, Self::Pending)>, DomainError>;
    async fn announce(&self, pending: Self::Pending);
}

/// Só [`Self::find`] e [`Self::by_external_ref`] verificam a organização. O resto é de quem já a verificou.
#[async_trait]
pub trait IntegrationMeetingRepository: Send + Sync {
    /// Por `meetings.org_id`, gravado na criação — nunca por inferência da
    /// pertença do dono (auditoria 2026-10-08, T1).
    async fn find(&self, org_id: Uuid, id: Uuid) -> Result<Option<Meeting>, DomainError>;
    /// A reunião que esta organização já marcou com a referência.
    async fn by_external_ref(
        &self,
        org_id: Uuid,
        external_ref: &str,
    ) -> Result<Option<Uuid>, DomainError>;
    async fn external_ref(&self, id: Uuid) -> Result<Option<String>, DomainError>;
    async fn email_of(&self, user_id: Uuid) -> Result<Option<String>, DomainError>;
    /// (email, pessoa), por email.
    async fn invitees(&self, id: Uuid) -> Result<Vec<(String, Uuid)>, DomainError>;
    /// Remarcada, o lembrete por SMS volta a estar por enviar.
    async fn change(&self, id: Uuid, change: &Change) -> Result<Meeting, DomainError>;
    async fn rename_room(&self, room_code: &str, name: &str) -> Result<(), DomainError>;
    async fn invite(&self, id: Uuid, user_id: Uuid) -> Result<(), DomainError>;
    /// Tira os convidados cujo email não está na lista. Quem fica conserva a
    /// resposta que deu.
    async fn keep_only(&self, id: Uuid, emails: &[String]) -> Result<(), DomainError>;
    async fn delete(&self, id: Uuid) -> Result<(), DomainError>;
    /// `false` = ficou, por ter gravações: apagar a sala levava-as.
    async fn delete_room_without_recordings(&self, room_code: &str) -> Result<bool, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_rejects() {
        assert_eq!(usable_email("  Ana@Kaeso.CO "), Some("ana@kaeso.co".into()));
        assert_eq!(usable_email("sem-arroba"), None);
        assert_eq!(usable_email("@sodominio.ao"), None);
        assert_eq!(usable_email("local@"), None);
        assert_eq!(usable_email(""), None);
        // Sem domínio com ponto não é um endereço utilizável.
        assert_eq!(usable_email("ana@localhost"), None);
    }

    #[test]
    fn rejects_display_name_and_lists() {
        // Valores REAIS encontrados no campo `email` de contactos numa BD de
        // produção. Aceitá-los criaria um utilizador cujo email é a linha
        // inteira — que nunca corresponde a login nenhum.
        assert_eq!(usable_email("\"Helder T\" <helder.t@expro.com>"), None);
        assert_eq!(usable_email("a@kaeso.co, b@kaeso.co"), None);
        assert_eq!(usable_email("a@kaeso.co; b@kaeso.co"), None);
        assert_eq!(usable_email("ana silva@kaeso.co"), None);
        assert_eq!(usable_email("a@b@kaeso.co"), None);
    }
}
