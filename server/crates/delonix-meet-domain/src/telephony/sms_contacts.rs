//! O telefone de um membro, quem pode mandar SMS a contactos, e o consentimento
//! de quem os recebe (ADR-0005 §Contactos).

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Normaliza um número móvel angolano para E.164. Aceita `923 000 000`,
/// `+244 923-000-000`, `00244923000000`. Outros países ficam de fora nesta fase.
pub fn normalize_msisdn(input: &str) -> Result<String, DomainError> {
    let compact: String = input
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '.' | '(' | ')'))
        .collect();
    let digits = if let Some(rest) = compact.strip_prefix('+') {
        rest.to_string()
    } else if let Some(rest) = compact.strip_prefix("00") {
        rest.to_string()
    } else if compact.len() == 9 {
        format!("244{compact}")
    } else {
        compact
    };
    let national = digits.strip_prefix("244").unwrap_or("");
    if national.len() == 9
        && national.starts_with('9')
        && national.bytes().all(|b| b.is_ascii_digit())
    {
        return Ok(format!("+{digits}"));
    }
    Err(DomainError::precondition(
        "failed_precondition",
        "nesta fase só números móveis angolanos: +244 9XX XXX XXX",
    ))
}

/// Um valor de telefone vindo do directório (Odoo). O Odoo manda `false` num
/// campo vazio, e um integrador antigo nem manda o campo — são coisas
/// diferentes: `Absent` não mexe no número, `Empty` apaga o que veio do Odoo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectoryField {
    Absent,
    Empty,
    Value(String),
}

impl DirectoryField {
    #[must_use]
    pub fn from_json(v: Option<&serde_json::Value>) -> DirectoryField {
        match v {
            None | Some(serde_json::Value::Null) => DirectoryField::Absent,
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                DirectoryField::Value(s.trim().to_string())
            }
            Some(_) => DirectoryField::Empty,
        }
    }
}

/// O que a sincronização faz ao telefone de um membro.
#[derive(Debug, PartialEq, Eq)]
pub enum DirectoryPhone {
    /// O directório não disse nada: não se toca.
    Untouched,
    /// Grava (ou apaga, com `None`) — nunca por cima de um número `manual`.
    Set(Option<String>),
    /// Havia número(s), nenhum utilizável (ex.: fora de Angola). Não se grava
    /// e não se apaga; sai no relatório.
    Rejected(String),
}

/// Telemóvel primeiro (`mobile_phone`), depois o de serviço (`work_phone`): é o
/// que recebe SMS. A validação é a do envio — não se guarda o que não se envia.
#[must_use]
pub fn phone_from_directory(mobile: &DirectoryField, work: &DirectoryField) -> DirectoryPhone {
    if matches!(
        (mobile, work),
        (DirectoryField::Absent, DirectoryField::Absent)
    ) {
        return DirectoryPhone::Untouched;
    }
    let mut rejected = None;
    for field in [mobile, work] {
        if let DirectoryField::Value(raw) = field {
            match normalize_msisdn(raw) {
                Ok(e164) => return DirectoryPhone::Set(Some(e164)),
                Err(e) => rejected = rejected.or(Some(e.message)),
            }
        }
    }
    match rejected {
        Some(reason) => DirectoryPhone::Rejected(reason),
        None => DirectoryPhone::Set(None),
    }
}

/// Uma escrita MANUAL do telefone (o próprio ou um admin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhoneWrite {
    /// Número já normalizado, ou `None` para apagar. Fica `manual`: a
    /// sincronização do directório deixa de lhe tocar.
    Manual(Option<String>),
    /// Apaga e devolve o campo ao directório (a próxima sincronização preenche).
    FollowDirectory,
}

impl PhoneWrite {
    pub fn from_request(phone: Option<&str>, follow_directory: bool) -> Result<Self, DomainError> {
        let phone = phone.map(str::trim).filter(|p| !p.is_empty());
        match (follow_directory, phone) {
            (true, Some(_)) => Err(DomainError::invalid(
                "invalid_argument",
                "follow_directory apaga o número: não o envies com `phone`",
            )),
            (true, None) => Ok(Self::FollowDirectory),
            (false, None) => Ok(Self::Manual(None)),
            (false, Some(p)) => Ok(Self::Manual(Some(normalize_msisdn(p)?))),
        }
    }

    /// O número que fica, e de onde se diz que veio.
    #[must_use]
    pub fn into_parts(self) -> (Option<String>, Option<&'static str>) {
        match self {
            Self::Manual(phone) => (phone, Some("manual")),
            Self::FollowDirectory => (None, None),
        }
    }
}

/// Política da org para SMS a contactos (`organizations.sms_send_policy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendPolicy {
    Admins,
    Members,
}

impl SendPolicy {
    /// Fail-closed: um valor que não se reconhece é o mais restritivo.
    #[must_use]
    pub fn parse(s: &str) -> SendPolicy {
        if s == "members" {
            SendPolicy::Members
        } else {
            SendPolicy::Admins
        }
    }

    /// O que um administrador escolheu. Um valor desconhecido é RECUSADO: é uma
    /// permissão, e ignorá-lo deixava-o a julgar que a tinha mudado.
    pub fn chosen(s: &str) -> Result<SendPolicy, DomainError> {
        match s.trim() {
            "admins" => Ok(SendPolicy::Admins),
            "members" => Ok(SendPolicy::Members),
            _ => Err(DomainError::invalid(
                "invalid_argument",
                "send_policy tem de ser admins ou members",
            )),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SendPolicy::Admins => "admins",
            SendPolicy::Members => "members",
        }
    }
}

/// O que uma pessoa desligou. Vale em todas as organizações dela.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SmsConsent {
    pub contact_opt_out: bool,
    pub meeting_opt_out: bool,
}

/// O telefone de uma pessoa numa das organizações onde está activa.
#[derive(Debug, Clone)]
pub struct MemberPhone {
    pub org_id: Uuid,
    pub org_name: String,
    pub phone: Option<String>,
    pub phone_source: Option<String>,
}

#[async_trait]
pub trait SmsSettingsRepository: Send + Sync {
    async fn send_policy(&self, org: Uuid) -> Result<SendPolicy, DomainError>;
    async fn set_send_policy(&self, org: Uuid, policy: SendPolicy) -> Result<(), DomainError>;
    async fn consent(&self, user: Uuid) -> Result<SmsConsent, DomainError>;
    /// `None` deixa essa escolha como estava.
    async fn change_consent(
        &self,
        user: Uuid,
        contact_opt_out: Option<bool>,
        meeting_opt_out: Option<bool>,
    ) -> Result<(), DomainError>;
}

#[async_trait]
pub trait MemberPhones: Send + Sync {
    /// `false` se não é membro activo.
    async fn write(&self, org: Uuid, user: Uuid, write: PhoneWrite) -> Result<bool, DomainError>;
    async fn of_user(&self, user: Uuid) -> Result<Vec<MemberPhone>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_angolan_mobile_numbers() {
        for input in [
            "923 000 000",
            "+244 923-000-000",
            "00244923000000",
            "244923000000",
            "(+244) 923.000.000",
        ] {
            assert_eq!(normalize_msisdn(input).unwrap(), "+244923000000", "{input}");
        }
        for bad in [
            "+351912345678",
            "222 000 000",
            "92300000",
            "+24492300000x",
            "",
        ] {
            assert!(normalize_msisdn(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unknown_policy_fails_closed() {
        assert_eq!(SendPolicy::parse("members"), SendPolicy::Members);
        for p in ["admins", "", "MEMBERS", "everyone"] {
            assert_eq!(SendPolicy::parse(p), SendPolicy::Admins, "{p}");
        }
    }

    #[test]
    fn directory_phone_rules() {
        use DirectoryField::*;
        // Integrador antigo: sem campos → não se toca no número.
        assert_eq!(
            phone_from_directory(&Absent, &Absent),
            DirectoryPhone::Untouched
        );
        // O Odoo manda `false`: apaga o que veio do Odoo.
        assert_eq!(
            phone_from_directory(&Empty, &Empty),
            DirectoryPhone::Set(None)
        );
        assert_eq!(
            phone_from_directory(&Empty, &Absent),
            DirectoryPhone::Set(None)
        );
        // Telemóvel primeiro, serviço depois.
        assert_eq!(
            phone_from_directory(
                &Value("923 111 222".into()),
                &Value("+244 944 000 000".into())
            ),
            DirectoryPhone::Set(Some("+244923111222".into()))
        );
        assert_eq!(
            phone_from_directory(
                &Value("+351 912 345 678".into()),
                &Value("944000000".into())
            ),
            DirectoryPhone::Set(Some("+244944000000".into()))
        );
        // Só números que o encaminhamento não serve: nem grava nem apaga.
        assert!(matches!(
            phone_from_directory(&Value("+351 912 345 678".into()), &Empty),
            DirectoryPhone::Rejected(_)
        ));
        assert_eq!(
            DirectoryField::from_json(Some(&serde_json::json!(false))),
            Empty
        );
        assert_eq!(
            DirectoryField::from_json(Some(&serde_json::json!(""))),
            Empty
        );
        assert_eq!(
            DirectoryField::from_json(Some(&serde_json::Value::Null)),
            Absent
        );
        assert_eq!(DirectoryField::from_json(None), Absent);
    }

    #[test]
    fn following_the_directory_never_comes_with_a_number() {
        let read = PhoneWrite::from_request;
        assert!(read(Some("923000111"), true).is_err());
        assert_eq!(read(Some("  "), true).unwrap(), PhoneWrite::FollowDirectory);
        assert_eq!(read(Some(" "), false).unwrap(), PhoneWrite::Manual(None));
        assert_eq!(
            read(Some("923000111"), false).unwrap().into_parts(),
            (Some("+244923000111".into()), Some("manual"))
        );
        assert!(read(Some("+351912345678"), false).is_err());
    }

    #[test]
    fn an_unknown_policy_is_refused_when_chosen() {
        assert_eq!(
            SendPolicy::chosen(" members ").unwrap(),
            SendPolicy::Members
        );
        assert!(SendPolicy::chosen("everyone").is_err());
    }
}
