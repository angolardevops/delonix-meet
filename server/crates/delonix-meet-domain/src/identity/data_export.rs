//! «Os meus dados» — a exportação pessoal.
//!
//! Um pedido é um trabalho assíncrono (`queued` → `running` → `ready` |
//! `failed`, e `ready` → `expired`). O resultado é UM ficheiro ZIP com:
//! o perfil e as preferências, as gravações que a pessoa carregou (como
//! LINKS, não como bytes — são as maiores coisas da conta e já têm rota
//! própria com as regras de acesso de sempre), as transcrições dessas
//! gravações, o registo de actividade em que a pessoa é o ACTOR, e o uso de
//! armazenamento (G3).
//!
//! O que nunca entra: dados em que a pessoa não é dona nem actora — gravações
//! de outros partilhadas com ela, a trilha de outros membros, contactos.
//!
//! Regras sem IO:
//! - limite de pedidos ([`check_rate`]): um trabalho activo de cada vez e no
//!   máximo [`MAX_PER_DAY`] por 24 h — uma exportação lê a conta inteira;
//! - validade do ficheiro ([`FILE_TTL_HOURS`]) e do link temporário
//!   ([`LINK_TTL_SECS`]), assinado por HMAC como os quadros (G11).

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use delonix_meet_core::{crypto, jobs::Retry, DomainError, ErrorKind};
use serde_json::{json, Value};
use uuid::Uuid;

pub const MAX_PER_DAY: i64 = 3;
/// Depois disto o ficheiro é apagado e o pedido fica `expired`.
pub const FILE_TTL_HOURS: i64 = 48;
/// Validade de um link de descarga. Pede-se outro enquanto o ficheiro existir.
pub const LINK_TTL_SECS: i64 = 15 * 60;
/// Um trabalho `running` mais velho do que isto foi abandonado por um processo
/// que morreu: volta a `queued`.
pub const LEASE_SECS: i64 = 15 * 60;
/// Tecto de linhas de actividade exportadas (as mais recentes).
pub const MAX_ACTIVITY_ROWS: i64 = 50_000;

pub const KEY_PURPOSE: &str = "delonix.data_export.link.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Queued,
    Running,
    Ready,
    Failed,
    Expired,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Queued => "queued",
            Status::Running => "running",
            Status::Ready => "ready",
            Status::Failed => "failed",
            Status::Expired => "expired",
        }
    }

    pub fn parse(s: &str) -> Option<Status> {
        [
            Status::Queued,
            Status::Running,
            Status::Ready,
            Status::Failed,
            Status::Expired,
        ]
        .into_iter()
        .find(|x| x.as_str() == s)
    }

    pub fn is_active(self) -> bool {
        matches!(self, Status::Queued | Status::Running)
    }
}

/// `active`: pedidos `queued`/`running` da pessoa; `last_24h`: pedidos criados
/// nas últimas 24 h (qualquer estado). Devolve os segundos a esperar, no erro.
pub fn check_rate(
    active: i64,
    last_24h: i64,
    oldest_in_window: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<(), DomainError> {
    if active > 0 {
        return Err(DomainError::conflict(
            "data_export.already_running",
            "já há uma exportação em curso: espere que termine",
        ));
    }
    if last_24h >= MAX_PER_DAY {
        let retry = oldest_in_window
            .map(|t| (t + Duration::hours(24) - now).num_seconds().max(1))
            .unwrap_or(3600);
        return Err(DomainError::new(
            ErrorKind::ResourceExhausted,
            "data_export.rate_limited",
            format!(
                "no máximo {MAX_PER_DAY} exportações por 24 h; tente daqui a {} min",
                (retry.max(1) as u64).div_ceil(60)
            ),
        ));
    }
    Ok(())
}

fn message(id: Uuid, exp: i64) -> String {
    format!("{KEY_PURPOSE}:{id}:{exp}")
}

pub fn signed_path(key: &[u8], id: Uuid, exp: i64) -> String {
    format!(
        "/api/users/me/data-exports/{id}/content?exp={exp}&sig={}",
        hex::encode(crypto::hmac_sha256(key, message(id, exp)))
    )
}

pub fn verify(key: &[u8], id: Uuid, exp: &str, sig: &str, now: i64) -> bool {
    let Ok(exp) = exp.parse::<i64>() else {
        return false;
    };
    if exp <= now || exp - now > LINK_TTL_SECS {
        return false;
    }
    let Ok(given) = hex::decode(sig) else {
        return false;
    };
    crypto::ct_eq(&given, &crypto::hmac_sha256(key, message(id, exp)))
}

/// Três tentativas, 30 s e 2 min entre elas.
///
/// Curto de propósito: a pessoa está à espera do ficheiro. Uma hora de espera,
/// como nos webhooks, seria pior do que falhar depressa e deixá-la pedir outra.
pub const RETRY: Retry = Retry {
    max_attempts: 3,
    delays: &[30, 120],
    jitter: 0.2,
};

/// Um pedido de exportação.
#[derive(Debug, Clone)]
pub struct Export {
    pub id: Uuid,
    pub status: String,
    pub error: Option<String>,
    pub size_bytes: Option<i64>,
    pub summary: Value,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
}

impl Export {
    /// Até quando vale um link pedido agora: nunca para além do ficheiro.
    pub fn link_expiry(&self, now: DateTime<Utc>) -> Result<i64, DomainError> {
        let file_until = self
            .expires_at
            .filter(|t| self.status == Status::Ready.as_str() && *t > now);
        let Some(until) = file_until else {
            return Err(DomainError::conflict(
                "data_export.not_ready",
                format!("a exportação está «{}»", self.status),
            ));
        };
        Ok((now.timestamp() + LINK_TTL_SECS).min(until.timestamp()))
    }
}

/// Os pedidos recentes de uma pessoa, para o limite ([`check_rate`]).
#[derive(Debug, Clone, Default)]
pub struct Recent {
    pub active: i64,
    pub last_24h: i64,
    pub oldest: Option<DateTime<Utc>>,
}

pub fn not_found() -> DomainError {
    DomainError::not_found("data_export.not_found")
}

/// Um pedido levado da fila.
#[derive(Debug, Clone, Copy)]
pub struct Job {
    pub id: Uuid,
    pub user_id: Uuid,
}

/// Uma gravação que a pessoa carregou.
#[derive(Debug, Clone)]
pub struct OwnRecording {
    pub id: Uuid,
    pub filename: String,
    pub size_bytes: i64,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub transcript: String,
}

impl OwnRecording {
    fn has_transcript(&self) -> bool {
        !self.transcript.trim().is_empty()
    }
}

/// Uma linha da auditoria em que a pessoa é o ACTOR.
#[derive(Debug, Clone)]
pub struct OwnAction {
    pub action: String,
    pub target: String,
    pub created_at: DateTime<Utc>,
}

/// O que já existe noutras rotas da conta, na mesma forma.
#[derive(Debug, Clone)]
pub struct AccountSnapshot {
    pub profile: Value,
    pub preferences: Value,
    pub usage: Value,
}

pub struct PersonalData {
    pub account: AccountSnapshot,
    pub recordings: Vec<OwnRecording>,
    pub activity: Vec<OwnAction>,
}

/// O conteúdo do ZIP e o resumo que fica no pedido.
#[derive(Debug)]
pub struct Contents {
    pub files: Vec<(String, Vec<u8>)>,
    pub summary: Value,
}

/// Acções cujo alvo é a própria conta. Nas outras (p.ex. `member.added`) o alvo é
/// outra pessoa, e não sai.
const SELF_TARGET_PREFIXES: &[&str] = &[
    "auth.",
    "session.",
    "profile.",
    "security.",
    "personal_room.",
    "data_export.",
];

fn activity_line(a: &OwnAction) -> Value {
    if SELF_TARGET_PREFIXES.iter().any(|p| a.action.starts_with(p)) {
        json!({"action": a.action, "target": a.target, "created_at": a.created_at})
    } else {
        json!({"action": a.action, "target_redacted": true, "created_at": a.created_at})
    }
}

/// As gravações vão como links: os bytes são o grosso da conta e a descarga
/// continua sujeita às regras de acesso de sempre.
fn recording_line(r: &OwnRecording) -> Value {
    let id = r.id;
    json!({
        "id": id, "filename": r.filename, "size_bytes": r.size_bytes, "status": r.status,
        "created_at": r.created_at,
        "link": format!("/api/recordings/{id}/content"),
        "transcript_file": r.has_transcript().then(|| format!("transcripts/{id}.txt")),
    })
}

/// Monta os ficheiros da exportação.
///
/// **Limite honesto:** a transcrição de uma reunião contém a fala de outras
/// pessoas. Vai, porque a gravação é de quem a carregou e o ecrã promete
/// «gravações e transcrições»; o manifesto di-lo.
pub fn compose(
    user_id: Uuid,
    data: PersonalData,
    now: DateTime<Utc>,
) -> serde_json::Result<Contents> {
    let recordings: Vec<Value> = data.recordings.iter().map(recording_line).collect();
    let activity: Vec<Value> = data.activity.iter().map(activity_line).collect();
    let transcripts: Vec<(String, Vec<u8>)> = data
        .recordings
        .into_iter()
        .filter(OwnRecording::has_transcript)
        .map(|r| {
            (
                format!("transcripts/{}.txt", r.id),
                r.transcript.into_bytes(),
            )
        })
        .collect();
    let summary = json!({
        "recordings": recordings.len(),
        "transcripts": transcripts.len(),
        "activity_events": activity.len(),
    });
    let manifest = json!({
        "format": "delonix-meet.personal-export.v1",
        "user_id": user_id,
        "generated_at": now,
        "contents": ["profile.json", "preferences.json", "recordings.json", "transcripts/", "activity.json", "storage_usage.json"],
        "notes": "As gravações vão como links (descarga com sessão). As transcrições podem conter a fala de outros participantes da reunião.",
        "summary": summary,
    });
    let account = data.account;
    let documents = [
        ("manifest.json", manifest),
        ("profile.json", account.profile),
        ("preferences.json", account.preferences),
        ("recordings.json", Value::Array(recordings)),
        ("activity.json", Value::Array(activity)),
        ("storage_usage.json", account.usage),
    ];
    let mut files = Vec::new();
    for (name, document) in documents {
        files.push((name.to_string(), serde_json::to_vec_pretty(&document)?));
    }
    files.extend(transcripts);
    Ok(Contents { files, summary })
}

#[async_trait]
pub trait ExportRepository: Send + Sync {
    async fn recent(&self, user_id: Uuid) -> Result<Recent, DomainError>;
    /// Dois pedidos ao mesmo tempo: a base é o árbitro (`data_export.already_running`).
    async fn request(&self, user_id: Uuid) -> Result<Export, DomainError>;
    async fn list(
        &self,
        user_id: Uuid,
        before: Option<(DateTime<Utc>, Uuid)>,
        limit: i64,
    ) -> Result<Vec<Export>, DomainError>;
    /// Só um pedido da própria pessoa.
    async fn one(&self, user_id: Uuid, id: Uuid) -> Result<Option<Export>, DomainError>;
    /// Pronta e dentro do prazo, seja de quem for: quem pergunta tem a assinatura.
    async fn is_ready(&self, id: Uuid) -> Result<bool, DomainError>;
}

#[async_trait]
pub trait ExportQueue: Send + Sync {
    /// Devolve à fila o que um processo morto deixou a meio. O que já gastou as
    /// tentativas fecha `failed`: ficar «em curso» impedia a pessoa de pedir outra.
    async fn recover(&self) -> Result<(), DomainError>;
    async fn claim(&self) -> Result<Option<Job>, DomainError>;
    async fn recordings(&self, user_id: Uuid) -> Result<Vec<OwnRecording>, DomainError>;
    async fn activity(&self, user_id: Uuid) -> Result<Vec<OwnAction>, DomainError>;
    async fn complete(&self, id: Uuid, size: i64, summary: &Value) -> Result<(), DomainError>;
    /// Volta à fila com espera ([`RETRY`]), ou desiste se já não há tentativas.
    async fn fail(&self, id: Uuid) -> Result<(), DomainError>;
    /// Marca `expired` o que venceu e diz o quê.
    async fn expire(&self) -> Result<Vec<Uuid>, DomainError>;
}

/// O perfil, as preferências e o uso da conta.
#[async_trait]
pub trait AccountSource: Send + Sync {
    async fn snapshot(&self, user_id: Uuid) -> Result<AccountSnapshot, DomainError>;
}

/// Onde os ficheiros vivem.
#[async_trait]
pub trait ExportFiles: Send + Sync {
    /// Escreve tudo ou nada: um ficheiro a meio nunca fica com o nome final.
    async fn write(&self, id: Uuid, files: Vec<(String, Vec<u8>)>) -> Result<i64, DomainError>;
    async fn read(&self, id: Uuid) -> Option<Vec<u8>>;
    async fn drop_partial(&self, id: Uuid);
    async fn remove(&self, id: Uuid);
}

/// Começa a tratar da fila já, sem esperar pela volta periódica.
pub trait ExportWaker: Send + Sync {
    fn wake(&self);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn export(status: &str, expires_at: Option<DateTime<Utc>>) -> Export {
        Export {
            id: Uuid::nil(),
            status: status.into(),
            error: None,
            size_bytes: None,
            summary: json!({}),
            created_at: Utc::now(),
            completed_at: None,
            expires_at,
        }
    }

    #[test]
    fn a_link_never_outlives_the_file() {
        let now = Utc::now();
        let soon = now + Duration::minutes(1);
        let late = now + Duration::hours(5);
        let until = |e| export("ready", Some(e)).link_expiry(now).unwrap();
        assert_eq!(until(soon), soon.timestamp());
        assert_eq!(until(late), now.timestamp() + LINK_TTL_SECS);
        for e in [
            export("ready", Some(now)),
            export("queued", Some(late)),
            export("ready", None),
        ] {
            assert_eq!(
                e.link_expiry(now).unwrap_err().code,
                "data_export.not_ready"
            );
        }
    }

    #[test]
    fn the_target_of_an_act_on_someone_else_is_left_out() {
        let act = |action: &str| OwnAction {
            action: action.into(),
            target: "bento@alfa.test".into(),
            created_at: Utc::now(),
        };
        let data = PersonalData {
            account: AccountSnapshot {
                profile: json!({}),
                preferences: json!({}),
                usage: json!({}),
            },
            recordings: vec![],
            activity: vec![act("member.added"), act("profile.updated")],
        };
        let c = compose(Uuid::nil(), data, Utc::now()).unwrap();
        let (_, bytes) = c.files.iter().find(|(n, _)| n == "activity.json").unwrap();
        let lines: Vec<Value> = serde_json::from_slice(bytes).unwrap();
        assert_eq!(lines[0]["target_redacted"], true);
        assert!(lines[0].get("target").is_none());
        assert_eq!(lines[1]["target"], "bento@alfa.test");
        assert_eq!(c.summary["activity_events"], 2);
    }

    #[test]
    fn one_active_and_three_per_day() {
        let now = Utc::now();
        assert!(check_rate(0, 0, None, now).is_ok());
        assert!(check_rate(0, 2, Some(now), now).is_ok());
        assert_eq!(
            check_rate(1, 0, None, now).unwrap_err().code,
            "data_export.already_running"
        );
        let e = check_rate(0, 3, Some(now - Duration::hours(23)), now).unwrap_err();
        assert_eq!(e.code, "data_export.rate_limited");
        assert_eq!(e.kind, ErrorKind::ResourceExhausted);
        assert!(e.message.contains("60 min"), "{}", e.message);
    }

    #[test]
    fn signed_link_is_bound_to_id_and_time() {
        let key = [7u8; 32];
        let id = Uuid::new_v4();
        let now = 1_000_000;
        let exp = now + 60;
        let path = signed_path(&key, id, exp);
        let sig = path.rsplit("sig=").next().unwrap();
        assert!(verify(&key, id, &exp.to_string(), sig, now));
        assert!(
            !verify(&key, Uuid::new_v4(), &exp.to_string(), sig, now),
            "outro id"
        );
        assert!(
            !verify(&[8u8; 32], id, &exp.to_string(), sig, now),
            "outra chave"
        );
        assert!(!verify(&key, id, &exp.to_string(), sig, exp), "expirado");
        assert!(!verify(&key, id, "abc", sig, now));
        let far = now + LINK_TTL_SECS + 1;
        let far_sig = signed_path(&key, id, far);
        assert!(
            !verify(
                &key,
                id,
                &far.to_string(),
                far_sig.rsplit("sig=").next().unwrap(),
                now
            ),
            "validade acima do tecto é recusada mesmo bem assinada"
        );
    }

    #[test]
    fn statuses_roundtrip() {
        for s in ["queued", "running", "ready", "failed", "expired"] {
            assert_eq!(Status::parse(s).unwrap().as_str(), s);
        }
        assert!(Status::Queued.is_active() && !Status::Ready.is_active());
    }
}
