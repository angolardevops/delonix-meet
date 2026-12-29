//! A quem se pode mandar um SMS, por onde ele sai, e o que o recusa (ADR-0005).

use super::{
    sms_codec::{self, CodecError},
    sms_contacts::SendPolicy,
};
use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Tamanho máximo de uma chave de idempotência.
const KEY_MAX: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Unitel,
    Movicel,
    Africell,
}

/// Prefixos móveis angolanos por operador. **A CONFIRMAR com a publicação do
/// regulador** antes de qualquer demonstração a um operador (ADR-0005). É a
/// única tabela: a consola lê-a daqui.
pub const NUMBERING_PLAN: [(Operator, &str, &[&str]); 3] = [
    (Operator::Unitel, "Unitel", &["92", "93", "94"]),
    (Operator::Movicel, "Movicel", &["91", "99"]),
    (Operator::Africell, "Africell", &["95"]),
];

impl Operator {
    pub fn as_str(self) -> &'static str {
        match self {
            Operator::Unitel => "unitel",
            Operator::Movicel => "movicel",
            Operator::Africell => "africell",
        }
    }

    pub fn label(self) -> &'static str {
        NUMBERING_PLAN
            .iter()
            .find(|(o, _, _)| *o == self)
            .map(|(_, l, _)| *l)
            .unwrap_or("")
    }

    pub fn parse(s: &str) -> Option<Operator> {
        NUMBERING_PLAN
            .iter()
            .map(|(o, _, _)| *o)
            .find(|o| o.as_str() == s)
    }
}

/// Operador de um número já normalizado.
pub fn operator_for(e164: &str) -> Option<Operator> {
    let national = e164.strip_prefix("+244")?;
    NUMBERING_PLAN
        .iter()
        .find(|(_, _, prefixes)| prefixes.iter().any(|p| national.starts_with(p)))
        .map(|(o, _, _)| *o)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Admin,
    Member,
}

/// A quem se envia, decidido pela forma do pedido.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Number(String),
    Contact(Uuid),
}

impl Target {
    /// Exactamente um de `to` e `user_id`. Os dois juntos são recusados: aceitar
    /// o `to` ao lado do `user_id` era deixar o cliente escolher o número no
    /// modo contacto, que é exactamente o que este modo existe para impedir.
    pub fn parse(to: Option<&str>, user_id: Option<Uuid>) -> Result<Target, DomainError> {
        match (to.map(str::trim).filter(|t| !t.is_empty()), user_id) {
            (Some(_), Some(_)) => Err(DomainError::invalid(
                "invalid_argument",
                "sms.target_ambiguous: envia `to` OU `user_id`, nunca os dois",
            )),
            (Some(t), None) => Ok(Target::Number(t.to_string())),
            (None, Some(u)) => Ok(Target::Contact(u)),
            (None, None) => Err(DomainError::invalid(
                "invalid_argument",
                "sms.target_missing: falta `to` ou `user_id`",
            )),
        }
    }
}

/// Quem pode enviar o quê. O número escrito à mão é só de admin, sempre: é o
/// modo que alcança qualquer telefone, e portanto o de fraude.
pub fn may_send(target: &Target, role: Role, policy: SendPolicy) -> bool {
    match (target, role) {
        (_, Role::Admin) => true,
        (Target::Number(_), Role::Member) => false,
        (Target::Contact(_), Role::Member) => policy == SendPolicy::Members,
    }
}

/// Para que é o SMS — decide que consentimento conta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Direct,
    Contact,
    MeetingInvite,
    MeetingReminder,
}

impl Purpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Purpose::Direct => "direct",
            Purpose::Contact => "contact",
            Purpose::MeetingInvite => "meeting_invite",
            Purpose::MeetingReminder => "meeting_reminder",
        }
    }
}

/// Porque é que um membro não recebe. Os códigos são estáveis: a UI e os
/// testes lêem-nos, a mensagem por extenso pode mudar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    OptedOut,
    NoPhone,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::OptedOut => "sms.recipient_opted_out",
            Refusal::NoPhone => "sms.recipient_no_phone",
        }
    }

    #[must_use]
    pub fn into_error(self) -> DomainError {
        match self {
            Refusal::OptedOut => DomainError::conflict(
                "conflict",
                format!("{}: a pessoa desligou estes SMS no perfil", self.code()),
            ),
            Refusal::NoPhone => DomainError::precondition(
                "failed_precondition",
                format!(
                    "{}: a pessoa não tem telemóvel registado nesta organização",
                    self.code()
                ),
            ),
        }
    }
}

/// Um membro activo da organização, com número e consentimento.
#[derive(Debug, Clone)]
pub struct SmsRecipient {
    pub user_id: Uuid,
    pub phone_e164: Option<String>,
    pub sms_contact_opt_out: bool,
    pub sms_meeting_opt_out: bool,
}

/// O número a usar para este membro e este propósito, ou porque não. O
/// consentimento vem ANTES do número: quem desligou não é «sem telefone».
pub fn recipient_phone(r: &SmsRecipient, purpose: Purpose) -> Result<&str, Refusal> {
    let opted_out = match purpose {
        Purpose::Contact => r.sms_contact_opt_out,
        Purpose::MeetingInvite | Purpose::MeetingReminder => r.sms_meeting_opt_out,
        Purpose::Direct => false,
    };
    if opted_out {
        return Err(Refusal::OptedOut);
    }
    r.phone_e164.as_deref().ok_or(Refusal::NoPhone)
}

/// Um SMS de contacto chega de um remetente `DELONIX`: sem o nome de quem o
/// escreveu, quem recebe não sabe de quem é.
pub fn contact_body(sender: &str, body: &str) -> String {
    let sender: String = sender.trim().chars().take(40).collect();
    format!("{sender} (Delonix Meet): {}", body.trim())
}

/// A rota escolhida para uma mensagem, decidida no pedido e gravada.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Operator(Operator),
    Usb(Uuid),
}

/// Regra de encaminhamento (ADR-0005), pura para se testar sem base de dados.
pub fn decide(
    requested: &str,
    operator: Option<Operator>,
    operator_configured: bool,
    usb_device: Option<Uuid>,
) -> Result<Decision, DomainError> {
    let (want_operator, want_usb) = match requested {
        "auto" => (true, true),
        "operator" => (true, false),
        "usb" => (false, true),
        _ => {
            return Err(DomainError::invalid(
                "invalid_argument",
                "route tem de ser auto, usb ou operator",
            ))
        }
    };
    if want_operator && operator_configured {
        if let Some(op) = operator {
            return Ok(Decision::Operator(op));
        }
    }
    if want_usb {
        if let Some(d) = usb_device {
            return Ok(Decision::Usb(d));
        }
    }
    let op_reason = match operator {
        Some(op) => format!("a ligação à {} não está contratada", op.label()),
        None => "o número não corresponde a nenhum operador conhecido".into(),
    };
    let usb_reason = "não há dispositivo USB seleccionado, capaz e ligado";
    let reason = match requested {
        "operator" => format!("sem rota: {op_reason}"),
        "usb" => format!("sem rota: {usb_reason}"),
        _ => format!("sem rota: {op_reason} e {usb_reason}"),
    };
    Err(DomainError::precondition("failed_precondition", reason))
}

/// Mensagem codificada e encaminhada, ainda fora da fila.
#[derive(Debug, Clone)]
pub struct Planned {
    pub to: String,
    pub body: String,
    pub encoding: &'static str,
    pub segments: i32,
    pub route: &'static str,
    pub operator: Option<Operator>,
    pub device_id: Option<Uuid>,
}

/// Valida o corpo e decide por onde sai — SEM gastar quota: um pedido que vai
/// ser recusado não pode consumir o limite de quem o fez.
pub fn plan(
    to_e164: &str,
    body: &str,
    requested_route: &str,
    configured: &[Operator],
    usb_device: Option<Uuid>,
) -> Result<Planned, DomainError> {
    let encoded = sms_codec::encode(body).map_err(|e| match e {
        CodecError::InvalidNumber => DomainError::invalid("invalid_argument", e.to_string()),
        _ => DomainError::precondition("failed_precondition", e.to_string()),
    })?;
    let operator = operator_for(to_e164);
    let linked = operator.is_some_and(|op| configured.contains(&op));
    let decision = decide(requested_route.trim(), operator, linked, usb_device)?;
    let (route, device_id) = match decision {
        Decision::Operator(_) => ("operator", None),
        Decision::Usb(d) => ("usb", Some(d)),
    };
    Ok(Planned {
        to: to_e164.to_string(),
        body: body.to_string(),
        encoding: encoded.encoding.as_str(),
        segments: encoded.parts.len() as i32,
        route,
        operator,
        device_id,
    })
}

/// O que se escreveu, se se escreveu alguma coisa.
pub fn ensure_body(body: &str) -> Result<(), DomainError> {
    if body.trim().is_empty() {
        return Err(DomainError::precondition(
            "failed_precondition",
            "a mensagem está vazia",
        ));
    }
    Ok(())
}

pub fn ensure_key(key: Option<&str>) -> Result<(), DomainError> {
    if key.is_some_and(|k| k.len() > KEY_MAX) {
        return Err(DomainError::invalid(
            "invalid_argument",
            "Idempotency-Key com mais de 128 caracteres",
        ));
    }
    Ok(())
}

#[async_trait]
pub trait SmsDirectory: Send + Sync {
    /// Os membros ACTIVOS de `org` entre `users`. Quem não estiver na resposta
    /// não é membro activo desta org.
    async fn recipients(&self, org: Uuid, users: &[Uuid])
        -> Result<Vec<SmsRecipient>, DomainError>;
}

#[async_trait]
pub trait SmsSendingRepository: Send + Sync {
    /// O ponto de envio escolhido, se estiver capaz e ligado agora.
    async fn usb_device(&self, org: Uuid) -> Result<Option<Uuid>, DomainError>;
    async fn sender_name(&self, user: Uuid) -> Result<String, DomainError>;
}

/// O limite de envios, por pessoa e por organização.
pub trait SendQuota: Send + Sync {
    /// Gasta um envio; `false` se já não há.
    fn take(&self, org: Uuid, user: Uuid) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_core::ErrorKind;

    #[test]
    fn numbering_plan_maps_prefixes_to_operators() {
        assert_eq!(operator_for("+244923000000"), Some(Operator::Unitel));
        assert_eq!(operator_for("+244941000000"), Some(Operator::Unitel));
        assert_eq!(operator_for("+244912000000"), Some(Operator::Movicel));
        assert_eq!(operator_for("+244991000000"), Some(Operator::Movicel));
        assert_eq!(operator_for("+244951000000"), Some(Operator::Africell));
        assert_eq!(operator_for("+244971000000"), None);
        assert_eq!(operator_for("+351912000000"), None);
    }

    #[test]
    fn every_operator_round_trips_through_its_name() {
        for (op, _, _) in NUMBERING_PLAN {
            assert_eq!(Operator::parse(op.as_str()), Some(op));
        }
    }

    #[test]
    fn auto_prefers_a_configured_operator_then_usb() {
        let dev = Uuid::new_v4();
        let unitel = Some(Operator::Unitel);
        assert_eq!(
            decide("auto", unitel, true, Some(dev)).unwrap(),
            Decision::Operator(Operator::Unitel)
        );
        assert_eq!(
            decide("auto", unitel, false, Some(dev)).unwrap(),
            Decision::Usb(dev)
        );
        assert_eq!(
            decide("auto", None, true, Some(dev)).unwrap(),
            Decision::Usb(dev)
        );
    }

    #[test]
    fn explicit_route_is_never_silently_swapped() {
        let dev = Uuid::new_v4();
        let unitel = Some(Operator::Unitel);
        assert_eq!(
            decide("usb", unitel, true, Some(dev)).unwrap(),
            Decision::Usb(dev)
        );
        let err = decide("operator", unitel, false, Some(dev))
            .unwrap_err()
            .message;
        assert!(
            err.contains("Unitel") && err.contains("não está contratada"),
            "{err}"
        );
        let err = decide("usb", unitel, true, None).unwrap_err().message;
        assert!(err.contains("USB"), "{err}");
    }

    #[test]
    fn contact_mode_never_accepts_a_number_from_the_client() {
        let u = Uuid::new_v4();
        // Os dois juntos: recusado, não «ganha o user_id» nem «ganha o to».
        assert!(matches!(
            Target::parse(Some("923000000"), Some(u)),
            Err(e) if e.message.starts_with("sms.target_ambiguous")
        ));
        assert!(matches!(
            Target::parse(None, None),
            Err(e) if e.message.starts_with("sms.target_missing")
        ));
        assert_eq!(
            Target::parse(Some("  "), Some(u)).unwrap(),
            Target::Contact(u)
        );
        assert_eq!(Target::parse(None, Some(u)).unwrap(), Target::Contact(u));
        assert_eq!(
            Target::parse(Some("923000000"), None).unwrap(),
            Target::Number("923000000".into())
        );
    }

    #[test]
    fn member_without_permission_is_refused() {
        let contact = Target::Contact(Uuid::new_v4());
        let number = Target::Number("923000000".into());
        // Política por omissão: só admins.
        assert!(!may_send(&contact, Role::Member, SendPolicy::Admins));
        // O número escrito à mão é SEMPRE de admin, mesmo com `members`.
        assert!(!may_send(&number, Role::Member, SendPolicy::Members));
        // Controlo positivo.
        assert!(may_send(&contact, Role::Member, SendPolicy::Members));
        assert!(may_send(&number, Role::Admin, SendPolicy::Admins));
        assert!(may_send(&contact, Role::Admin, SendPolicy::Admins));
    }

    fn recipient(phone: Option<&str>, contact_out: bool, meeting_out: bool) -> SmsRecipient {
        SmsRecipient {
            user_id: Uuid::new_v4(),
            phone_e164: phone.map(str::to_string),
            sms_contact_opt_out: contact_out,
            sms_meeting_opt_out: meeting_out,
        }
    }

    #[test]
    fn opt_out_is_respected_per_purpose() {
        let out_contacts = recipient(Some("+244923000000"), true, false);
        assert_eq!(
            recipient_phone(&out_contacts, Purpose::Contact),
            Err(Refusal::OptedOut)
        );
        assert_eq!(
            recipient_phone(&out_contacts, Purpose::MeetingReminder),
            Ok("+244923000000")
        );
        let out_meetings = recipient(Some("+244923000000"), false, true);
        assert_eq!(
            recipient_phone(&out_meetings, Purpose::MeetingInvite),
            Err(Refusal::OptedOut)
        );
        assert_eq!(
            recipient_phone(&out_meetings, Purpose::Contact),
            Ok("+244923000000")
        );
        // Quem desligou E não tem número diz «desligou», não «sem número».
        assert_eq!(
            recipient_phone(&recipient(None, true, true), Purpose::Contact),
            Err(Refusal::OptedOut)
        );
        assert_eq!(
            recipient_phone(&recipient(None, false, false), Purpose::Contact),
            Err(Refusal::NoPhone)
        );
    }

    #[test]
    fn refusals_carry_stable_codes_and_statuses() {
        let e = Refusal::OptedOut.into_error();
        assert_eq!(e.kind, ErrorKind::Conflict);
        assert!(e.message.starts_with("sms.recipient_opted_out:"));
        let e = Refusal::NoPhone.into_error();
        assert_eq!(e.kind, ErrorKind::FailedPrecondition);
        assert!(e.message.starts_with("sms.recipient_no_phone:"));
    }

    #[test]
    fn contact_body_names_the_sender() {
        assert_eq!(contact_body(" ana ", " ola "), "ana (Delonix Meet): ola");
        let long = "x".repeat(100);
        assert!(contact_body(&long, "b").starts_with(&"x".repeat(40)));
        assert!(!contact_body(&long, "b").starts_with(&"x".repeat(41)));
    }

    #[test]
    fn no_route_explains_both_halves() {
        let err = decide("auto", Some(Operator::Africell), false, None)
            .unwrap_err()
            .message;
        assert!(err.contains("Africell") && err.contains("USB"), "{err}");
        assert!(decide("carrier-pigeon", None, false, None).is_err());
    }
}
