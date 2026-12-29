//! SMS de reunião: convite ao agendar e lembrete N minutos antes (ADR-0005,
//! extensão «contactos»).

use super::{
    sms_codec,
    sms_sending::{Purpose, Role},
};
use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Convidados por reunião a quem se manda SMS. Um SMS custa dinheiro e estes
/// não passam pelo limite por utilizador: o tecto é por reunião.
pub const MAX_RECIPIENTS_PER_MEETING: usize = 50;

/// Angola não muda de hora: WAT é sempre UTC+1.
fn wat() -> FixedOffset {
    FixedOffset::east_opt(3600).expect("UTC+1 é um desvio válido")
}

/// Troca as letras portuguesas que o GSM 03.38 não tem pela letra simples. Um
/// só «ç» passava a mensagem inteira a UCS-2 (70 caracteres por segmento em vez
/// de 160); num SMS de agenda, «Reuniao» lê-se igual e custa metade.
fn fold_to_gsm(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'á' | 'â' | 'ã' => 'a',
            'Á' | 'Â' | 'Ã' | 'À' => 'A',
            'ê' | 'ë' => 'e',
            'Ê' | 'Ë' | 'È' => 'E',
            'í' | 'î' | 'ï' => 'i',
            'Í' | 'Î' | 'Ï' | 'Ì' => 'I',
            'ó' | 'ô' | 'õ' => 'o',
            'Ó' | 'Ô' | 'Õ' | 'Ò' => 'O',
            'ú' | 'û' => 'u',
            'Ú' | 'Û' | 'Ù' => 'U',
            'ç' => 'c',
            other => other,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    Invite,
    Reminder,
}

/// Texto do SMS em PT. Curto, com a hora em WAT e o link quando a org tem
/// domínio. Encolhe o TÍTULO (nunca a hora nem o link) até caber num segmento;
/// um título que nem assim cabe vai em dois — é o «quando possível».
pub fn meeting_text(
    template: Template,
    title: &str,
    starts_at: DateTime<Utc>,
    link: Option<&str>,
) -> String {
    let local = starts_at.with_timezone(&wat());
    let when = match template {
        Template::Invite => local.format("%d/%m as %H:%M WAT").to_string(),
        Template::Reminder => local.format("as %H:%M WAT").to_string(),
    };
    let link = link.map(|l| format!(" {l}")).unwrap_or_default();
    let title: Vec<char> = fold_to_gsm(title.trim()).chars().collect();
    let render = |t: &str| match template {
        Template::Invite => format!("Delonix Meet: convite para \"{t}\", {when}.{link}"),
        Template::Reminder => format!("Delonix Meet: \"{t}\" comeca {when}.{link}"),
    };
    let mut keep = title.len();
    loop {
        let t: String = if keep == title.len() {
            title.iter().collect()
        } else {
            format!("{}...", title[..keep].iter().collect::<String>().trim_end())
        };
        let text = render(&t);
        let one_segment = sms_codec::encode(&text).is_ok_and(|e| e.parts.len() == 1);
        if one_segment || keep <= 12 {
            return text;
        }
        keep -= 1;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRecipient {
    pub user_id: Uuid,
    /// Código estável: `sms.recipient_opted_out`, `sms.recipient_no_phone`,
    /// `sms.recipient_not_member`, `sms.too_many_recipients`, `sms.no_route`,
    /// `sms.invalid_body`.
    pub reason: &'static str,
}

#[derive(Debug, Default)]
pub struct Delivery {
    pub queued: usize,
    pub skipped: Vec<SkippedRecipient>,
}

/// O que um SMS precisa de saber de uma reunião.
#[derive(Debug, Clone)]
pub struct MeetingToTell {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub title: String,
    pub starts_at: DateTime<Utc>,
}

impl MeetingToTell {
    /// Cada convidado uma vez, sem o anfitrião; e os que passam do tecto.
    #[must_use]
    pub fn recipients(&self, invitees: &[Uuid]) -> (Vec<Uuid>, Vec<Uuid>) {
        let mut ids: Vec<Uuid> = Vec::new();
        for id in invitees {
            if *id != self.owner_id && !ids.contains(id) {
                ids.push(*id);
            }
        }
        let over = ids.split_off(ids.len().min(MAX_RECIPIENTS_PER_MEETING));
        (ids, over)
    }

    /// Torna a repetição inofensiva. Leva a hora, para uma reunião remarcada
    /// voltar a avisar.
    #[must_use]
    pub fn key(&self, purpose: Purpose, user: Uuid) -> String {
        let kind = match purpose {
            Purpose::MeetingReminder => "meeting-reminder",
            _ => "meeting-invite",
        };
        format!("{kind}:{}:{user}:{}", self.id, self.starts_at.timestamp())
    }
}

/// Em nome de que organização o anfitrião fala, e com que papel nela.
#[async_trait]
pub trait SmsHosts: Send + Sync {
    async fn host_org(&self, host: Uuid) -> Result<Option<Uuid>, DomainError>;
    async fn role(&self, org: Uuid, user: Uuid) -> Result<Option<Role>, DomainError>;
}

#[async_trait]
pub trait SmsMeetingRepository: Send + Sync {
    /// Vazio se a organização não tem domínio.
    async fn org_domain(&self, org: Uuid) -> Result<String, DomainError>;
    /// As reuniões a lembrar agora, já marcadas: ninguém mais as leva.
    async fn claim_due(&self) -> Result<Vec<MeetingToTell>, DomainError>;
    /// Quem não recusou o convite.
    async fn expected(&self, meeting: Uuid) -> Result<Vec<Uuid>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 17, h, m, 0).unwrap()
    }

    #[test]
    fn hour_is_written_in_wat() {
        // 09:30 UTC são 10:30 em Luanda.
        let t = meeting_text(Template::Reminder, "Coordenacao", at(9, 30), None);
        assert!(t.contains("as 10:30 WAT"), "{t}");
        let t = meeting_text(Template::Invite, "Coordenacao", at(23, 30), None);
        assert!(t.contains("18/09 as 00:30 WAT"), "virar o dia em WAT: {t}");
    }

    #[test]
    fn portuguese_title_stays_in_one_gsm_segment() {
        let link = "https://meet.kaeso.co.ao/#/calendar";
        let t = meeting_text(
            Template::Invite,
            "Reunião de coordenação — acções",
            at(8, 0),
            Some(link),
        );
        let enc = sms_codec::encode(&t).unwrap();
        assert_eq!(enc.encoding.as_str(), "gsm7", "{t}");
        assert_eq!(enc.parts.len(), 1, "{t}");
        assert!(t.contains("Reuniao de coordenacao"), "{t}");
        assert!(t.ends_with(link), "o link nunca é cortado: {t}");
    }

    #[test]
    fn long_title_is_shortened_never_the_time_or_link() {
        let link = "https://meet.kaeso.co.ao/#/calendar";
        let title = "Revisao trimestral ".repeat(12);
        let t = meeting_text(Template::Reminder, &title, at(14, 0), Some(link));
        assert_eq!(sms_codec::encode(&t).unwrap().parts.len(), 1, "{t}");
        assert!(
            t.contains("...") && t.contains("15:00 WAT") && t.ends_with(link),
            "{t}"
        );
    }

    #[test]
    fn without_domain_there_is_no_link() {
        let t = meeting_text(Template::Invite, "Diario", at(7, 0), None);
        assert!(!t.contains("http"), "{t}");
        assert!(t.ends_with("WAT."), "{t}");
    }

    #[test]
    fn each_guest_is_told_once_and_never_more_than_the_ceiling() {
        let meeting = MeetingToTell {
            id: Uuid::from_u128(1),
            owner_id: Uuid::from_u128(2),
            title: "Diario".into(),
            starts_at: at(8, 0),
        };
        let mut invitees: Vec<Uuid> = (2..60).map(Uuid::from_u128).collect();
        invitees.push(Uuid::from_u128(3));
        let (told, over) = meeting.recipients(&invitees);
        assert_eq!((told.len(), over.len()), (50, 7));
        assert!(!told.contains(&meeting.owner_id));
        let few = meeting.recipients(&invitees[..3]);
        assert_eq!((few.0.len(), few.1.len()), (2, 0));
    }
}
