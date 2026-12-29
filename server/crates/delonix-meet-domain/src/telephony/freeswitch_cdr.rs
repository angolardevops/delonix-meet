//! O registo de chamada tal como o `mod_json_cdr` do FreeSWITCH o entrega.

use super::ports::{
    trunk_id_from_gateway, CallDetail, CallOutcome, CdrSource, Direction, PortError,
};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;
use uuid::Uuid;

pub struct FreeswitchJsonCdr;

/// O `mod_json_cdr` codifica os valores em URL (`encode-values`, por omissão).
fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        // `+` fica `+`: o FreeSWITCH codifica-o como `%2B`, e um `+` cru é
        // o do número E.164, não um espaço.
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn var(vars: &Value, key: &str) -> Option<String> {
    vars.get(key)
        .and_then(|v| match v {
            Value::String(s) => Some(pct_decode(s)),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .filter(|s| !s.is_empty())
}

fn epoch(vars: &Value, key: &str) -> Option<DateTime<Utc>> {
    var(vars, key)
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v > 0)
        .and_then(|v| Utc.timestamp_opt(v, 0).single())
}

fn num(vars: &Value, key: &str) -> Option<f64> {
    var(vars, key).and_then(|v| v.parse::<f64>().ok())
}

fn protocol(msg: impl Into<String>) -> PortError {
    PortError::Protocol(msg.into())
}

/// Causa Q.850 → resultado do produto, quando nenhuma variável nossa o disse.
/// Atendida = houve `answer_epoch`: uma chamada atendida e desligada em menos
/// de um segundo tem `billsec` 0 (medido no FreeSWITCH 1.11.3).
pub fn outcome_from_cause(cause: Option<&str>, answered: bool) -> CallOutcome {
    if answered {
        return CallOutcome::Answered;
    }
    match cause.unwrap_or("") {
        "NO_ANSWER" | "NO_USER_RESPONSE" | "ORIGINATOR_CANCEL" | "ALLOTTED_TIMEOUT" => {
            CallOutcome::NoAnswer
        }
        "USER_BUSY" | "CALL_REJECTED" => CallOutcome::Busy,
        "NORMAL_CLEARING" => CallOutcome::NoAnswer,
        _ => CallOutcome::Failed,
    }
}

impl CdrSource for FreeswitchJsonCdr {
    fn parse(&self, payload: &[u8]) -> Result<CallDetail, PortError> {
        let root: Value =
            serde_json::from_slice(payload).map_err(|e| protocol(format!("JSON inválido: {e}")))?;
        let vars = root
            .get("variables")
            .ok_or_else(|| protocol("CDR sem «variables»"))?;
        let source_call_id = var(vars, "uuid").ok_or_else(|| protocol("CDR sem «uuid»"))?;
        if source_call_id.len() > 128 {
            return Err(protocol("uuid demasiado longo"));
        }
        let direction = match var(vars, "delonix_direction")
            .or_else(|| var(vars, "direction"))
            .as_deref()
        {
            // No FreeSWITCH, `inbound` é o canal que ENTROU no FS. Uma chamada
            // de saída nossa nasce de um `originate`, que é `outbound`.
            Some("outbound") => Direction::Outbound,
            _ => Direction::Inbound,
        };
        let started_at =
            epoch(vars, "start_epoch").ok_or_else(|| protocol("CDR sem start_epoch"))?;
        let ended_at = epoch(vars, "end_epoch").unwrap_or(started_at);
        let answered_at = epoch(vars, "answer_epoch");
        let duration_secs = var(vars, "duration")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or_else(|| (ended_at - started_at).num_seconds())
            .max(0);
        let billsec = var(vars, "billsec")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
            .max(0);
        let hangup_cause = var(vars, "hangup_cause");
        let outcome = var(vars, "delonix_outcome")
            .and_then(|o| CallOutcome::parse(&o))
            .unwrap_or_else(|| {
                outcome_from_cause(
                    hangup_cause.as_deref(),
                    answered_at.is_some() || billsec > 0,
                )
            });
        let trunk_id = var(vars, "delonix_trunk_id")
            .and_then(|v| Uuid::parse_str(&v).ok())
            .or_else(|| var(vars, "sip_gateway_name").and_then(|g| trunk_id_from_gateway(&g)));
        let emergency = var(vars, "delonix_emergency").as_deref() == Some("true");
        // Emergência nunca gravada, mesmo que a variável diga o contrário.
        let recorded = !emergency && var(vars, "delonix_record").as_deref() == Some("true");
        let packets = num(vars, "rtp_audio_in_packet_count");
        let skipped = num(vars, "rtp_audio_in_skip_packet_count");
        let loss_pct = match (packets, skipped) {
            (Some(p), Some(s)) if p + s > 0.0 => Some((s / (p + s)) * 100.0),
            _ => None,
        };
        // O FreeSWITCH publica a VARIÂNCIA do intervalo entre pacotes (ms²);
        // a raiz da máxima é o que se mostra como jitter. Não é o jitter do
        // RFC 3550 — ver ADR-0009 §6.
        let jitter_ms = num(vars, "rtp_audio_in_jitter_max_variance")
            .filter(|v| *v >= 0.0)
            .map(f64::sqrt);
        let clip = |s: Option<String>, n: usize| s.map(|v| v.chars().take(n).collect::<String>());
        Ok(CallDetail {
            source_call_id,
            org_id: var(vars, "delonix_org_id").and_then(|v| Uuid::parse_str(&v).ok()),
            call_id: var(vars, "delonix_call_id").and_then(|v| Uuid::parse_str(&v).ok()),
            direction,
            from_number: clip(
                var(vars, "caller_id_number")
                    .or_else(|| var(vars, "effective_caller_id_number"))
                    .or_else(|| var(vars, "sip_from_user")),
                32,
            )
            .unwrap_or_default(),
            to_number: clip(
                var(vars, "delonix_dialed")
                    .or_else(|| var(vars, "destination_number"))
                    .or_else(|| var(vars, "sip_to_user")),
                32,
            )
            .unwrap_or_default(),
            trunk_id,
            room_code: clip(var(vars, "delonix_room_code"), 64),
            outcome,
            hangup_cause: clip(hangup_cause, 64),
            started_at,
            answered_at,
            ended_at,
            duration_secs,
            billsec,
            recorded,
            emergency,
            rule_position: var(vars, "delonix_rule_position").and_then(|v| v.parse().ok()),
            jitter_ms,
            loss_pct,
            mos: num(vars, "rtp_audio_in_mos"),
            destination_label: clip(var(vars, "delonix_destination_label"), 120),
        })
    }
}

/// O que se lê de uma entrega ANTES de a interpretar.
pub struct Envelope {
    json: Vec<u8>,
    variables: Value,
}

impl Envelope {
    /// O módulo pode enviar `cdr=<json>` em form-urlencoded ou JSON cru.
    #[must_use]
    pub fn open(body: &[u8]) -> Self {
        let json = match body.strip_prefix(b"cdr=") {
            Some(rest) => pct_decode(&String::from_utf8_lossy(rest)).into_bytes(),
            None => body.to_vec(),
        };
        let root = serde_json::from_slice::<Value>(&json).unwrap_or_default();
        let variables = root.get("variables").cloned().unwrap_or_default();
        Self { json, variables }
    }

    /// Saiu por um gateway, seja ele nosso ou não.
    #[must_use]
    pub fn left_by_gateway(&self) -> bool {
        var(&self.variables, "sip_gateway_name").is_some()
    }

    /// A perna de quem marcou: o custo e o ASR estão nas pernas dos troncos. MAS
    /// nunca uma que saiu por um gateway: a marca é uma variável de canal, e uma
    /// perna de tronco que volte a passar pelo plano (uma transferência) fica
    /// com ela — ignorá-la era uma chamada cobrável sem registo (R292).
    #[must_use]
    pub fn is_callers_leg(&self) -> bool {
        let marked = var(&self.variables, "delonix_cdr_skip").as_deref() == Some("true");
        marked && !self.left_by_gateway()
    }

    /// No dial-in pelo IVR herdado, a organização vem da sala de voz.
    #[must_use]
    pub fn voice_room(&self) -> Option<Uuid> {
        let id = var(&self.variables, "delonix_voice_room_id")?;
        Uuid::parse_str(&id).ok()
    }

    pub fn detail(&self) -> Result<CallDetail, PortError> {
        FreeswitchJsonCdr.parse(&self.json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> serde_json::Value {
        serde_json::json!({
            "core-uuid": "x",
            "variables": {
                "uuid": "a1b2c3",
                "direction": "outbound",
                "start_epoch": "1789000000",
                "answer_epoch": "1789000003",
                "end_epoch": "1789000128",
                "duration": "128",
                "billsec": "125",
                "hangup_cause": "NORMAL_CLEARING",
                "caller_id_number": "%2B244222000000",
                "destination_number": "244923447108",
                "sip_gateway_name": "dlx-00000000-0000-0000-0000-000000000001",
                "delonix_org_id": "00000000-0000-0000-0000-00000000000a",
                "delonix_record": "true",
                "delonix_emergency": "false",
                "delonix_rule_position": "0",
                "rtp_audio_in_packet_count": "990",
                "rtp_audio_in_skip_packet_count": "10",
                "rtp_audio_in_jitter_max_variance": "36",
                "rtp_audio_in_mos": "4.4"
            }
        })
    }

    #[test]
    fn parses_mod_json_cdr() {
        let d = FreeswitchJsonCdr
            .parse(sample().to_string().as_bytes())
            .unwrap();
        assert_eq!(d.source_call_id, "a1b2c3");
        assert_eq!(d.direction, Direction::Outbound);
        assert_eq!(d.from_number, "+244222000000");
        assert_eq!(d.billsec, 125);
        assert_eq!(d.outcome, CallOutcome::Answered);
        assert_eq!(
            d.trunk_id,
            Some(Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap())
        );
        assert!(d.recorded);
        assert_eq!(d.loss_pct, Some(1.0));
        assert_eq!(d.jitter_ms, Some(6.0));
        assert_eq!(d.rule_position, Some(0));
    }

    #[test]
    fn emergency_cdr_is_never_recorded() {
        let mut v = sample();
        v["variables"]["delonix_emergency"] = "true".into();
        let d = FreeswitchJsonCdr.parse(v.to_string().as_bytes()).unwrap();
        assert!(d.emergency && !d.recorded);
    }

    #[test]
    fn outcomes_and_garbage() {
        assert_eq!(
            outcome_from_cause(Some("USER_BUSY"), false),
            CallOutcome::Busy
        );
        assert_eq!(
            outcome_from_cause(Some("NO_ANSWER"), false),
            CallOutcome::NoAnswer
        );
        assert_eq!(
            outcome_from_cause(Some("NORMAL_TEMPORARY_FAILURE"), false),
            CallOutcome::Failed
        );
        let mut v = sample();
        v["variables"]["delonix_outcome"] = "wrong_pin".into();
        v["variables"]["billsec"] = "0".into();
        v["variables"]["answer_epoch"] = "0".into();
        let d = FreeswitchJsonCdr.parse(v.to_string().as_bytes()).unwrap();
        assert_eq!(d.outcome, CallOutcome::WrongPin);
        assert!(FreeswitchJsonCdr.parse(b"{}").is_err());
        assert!(FreeswitchJsonCdr.parse(b"nope").is_err());
        assert_eq!(pct_decode("%2B244%20x"), "+244 x");
        assert_eq!(pct_decode("100%"), "100%");
    }

    #[test]
    fn a_trunk_leg_is_never_taken_for_the_callers() {
        let mut v = sample();
        v["variables"]["delonix_cdr_skip"] = "true".into();
        assert!(!Envelope::open(v.to_string().as_bytes()).is_callers_leg());
        v["variables"]["sip_gateway_name"] = "".into();
        assert!(Envelope::open(v.to_string().as_bytes()).is_callers_leg());
    }

    #[test]
    fn a_form_body_opens_like_the_raw_one() {
        let form = b"cdr=%7B%22variables%22%3A%7B%22sip_gateway_name%22%3A%22x%22%7D%7D";
        assert!(Envelope::open(form).left_by_gateway());
        assert!(!Envelope::open(b"nope").left_by_gateway());
    }
}
