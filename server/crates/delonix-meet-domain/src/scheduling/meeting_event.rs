//! O que se diz aos sistemas integrados quando uma reunião nasce, começa e acaba.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::integration::webhooks::Event;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    Created,
    Started,
    Ended,
}

impl Moment {
    pub fn as_str(self) -> &'static str {
        match self {
            Moment::Created => "meeting.created",
            Moment::Started => "meeting.started",
            Moment::Ended => "meeting.ended",
        }
    }
}

/// O que um aviso diz da reunião.
#[derive(Debug, Clone)]
pub struct Subject {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub title: String,
    pub kind: String,
    pub starts_at: DateTime<Utc>,
    pub duration_min: i32,
    pub room_code: Option<String>,
}

/// A quem se avisa: as organizações do dono e o endereço por onde se entra
/// (vazio se ele não tem domínio).
#[derive(Debug, Clone, Default)]
pub struct Audience {
    pub orgs: Vec<Uuid>,
    pub domain: String,
}

impl Audience {
    fn link(&self, room_code: Option<&str>) -> String {
        let base = match self.domain.as_str() {
            "" => String::new(),
            domain => format!("https://{domain}"),
        };
        room_code
            .map(|code| format!("{base}/#/r/{code}"))
            .unwrap_or_default()
    }

    pub fn event(&self, moment: Moment, m: &Subject) -> Event {
        let link = self.link(m.room_code.as_deref());
        let suffix = match link.as_str() {
            "" => String::new(),
            link => format!(" · {link}"),
        };
        let when = m.starts_at.format("%Y-%m-%d %H:%M UTC");
        // O fim é um facto consumado: não fala da hora marcada.
        let what = match moment {
            Moment::Created => format!("agendada para {when}"),
            Moment::Started => format!("começou para {when}"),
            Moment::Ended => "terminou".into(),
        };
        Event {
            name: moment.as_str(),
            title: "Delonix Meet".into(),
            text: format!("Reunião «{}» {what}{suffix}", m.title),
            payload: serde_json::json!({
                "meeting_id": m.id,
                "title": m.title,
                "kind": m.kind,
                "starts_at": m.starts_at,
                "duration_min": m.duration_min,
                "room_code": m.room_code,
                "link": link,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// Os clientes já lêem este texto e estes campos: não mudam.
    #[test]
    fn what_integrations_receive() {
        let m = Subject {
            id: Uuid::nil(),
            owner_id: Uuid::nil(),
            title: "Conselho".into(),
            kind: "video".into(),
            starts_at: Utc.with_ymd_and_hms(2026, 9, 17, 9, 30, 0).unwrap(),
            duration_min: 30,
            room_code: Some("abc".into()),
        };
        let with = Audience {
            orgs: vec![],
            domain: "meet.kaeso.ao".into(),
        };
        let link = "https://meet.kaeso.ao/#/r/abc";
        let text = |moment| with.event(moment, &m).text;
        assert_eq!(
            text(Moment::Created),
            format!("Reunião «Conselho» agendada para 2026-09-17 09:30 UTC · {link}")
        );
        assert_eq!(
            text(Moment::Started),
            format!("Reunião «Conselho» começou para 2026-09-17 09:30 UTC · {link}")
        );
        assert_eq!(
            text(Moment::Ended),
            format!("Reunião «Conselho» terminou · {link}")
        );
        let e = with.event(Moment::Ended, &m);
        assert_eq!(e.name, "meeting.ended");
        assert_eq!(e.payload["link"], link);
        assert_eq!(e.payload["room_code"], "abc");

        let e = Audience::default().event(Moment::Ended, &m);
        assert_eq!(e.payload["link"], "/#/r/abc");
        let roomless = Subject {
            room_code: None,
            ..m
        };
        let e = Audience::default().event(Moment::Ended, &roomless);
        assert_eq!(e.text, "Reunião «Conselho» terminou");
        assert_eq!(e.payload["link"], "");
    }
}
