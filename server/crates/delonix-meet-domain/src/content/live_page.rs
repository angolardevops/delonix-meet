//! Páginas de emissão: o link próprio de uma emissão ao vivo.
//!
//! Aqui vivem as regras e os portos, sem IO: quem pode ver, quando é que uma
//! página está mesmo no ar, que ficheiros se servem, e a assinatura do acesso
//! aos segmentos de uma página da organização.

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use delonix_meet_core::{crypto, DomainError};
use uuid::Uuid;

pub use super::tv_channel::RepositoryError;

pub const MAX_TITLE: usize = 120;
/// Sem sinal de vida durante isto, a emissão acabou — mesmo que ninguém o
/// tenha escrito (o pod morreu a meio).
pub const STALE_AFTER_SECS: i64 = 30;
/// De quanto em quanto tempo quem emite diz que está vivo.
pub const HEARTBEAT_SECS: u64 = 10;
/// Validade do acesso aos segmentos de uma página da organização. Quem sai da
/// organização deixa de ver, no máximo, ao fim disto.
pub const ACCESS_TTL_SECS: i64 = 4 * 60 * 60;
/// Propósito da subchave do acesso (ver `crypto::derive_key`).
pub const KEY_PURPOSE: &str = "live-page.hls-access.v1";
/// O acesso de uma página `link`: igual para todos, para uma cache o poder
/// partilhar entre espectadores.
pub const OPEN_ACCESS: &str = "open";

/// Quem pode ver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// Quem tiver o link, sem conta.
    Link,
    /// Só membros activos da organização, com sessão.
    Organization,
}

impl Visibility {
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        match s {
            "link" => Ok(Self::Link),
            "organization" => Ok(Self::Organization),
            other => Err(DomainError::invalid(
                "live.page.invalid_visibility",
                format!("visibilidade inválida «{other}» — válidas: link, organization"),
            )
            .with_field("visibility", "link | organization")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Organization => "organization",
        }
    }
}

pub fn validate_title(raw: &str) -> Result<String, DomainError> {
    let title = raw.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE || title.chars().any(char::is_control)
    {
        return Err(DomainError::invalid(
            "live.page.invalid_title",
            format!("o título tem de ter entre 1 e {MAX_TITLE} caracteres, sem controlo"),
        )
        .with_field("title", format!("1 a {MAX_TITLE} caracteres")));
    }
    Ok(title.to_string())
}

/// Em que pé está a página, visto de fora.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Ainda não emitiu.
    Waiting,
    Live,
    Ended,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Live => "live",
            Self::Ended => "ended",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePage {
    pub id: Uuid,
    pub org_id: Uuid,
    pub slug: String,
    pub title: String,
    pub visibility: Visibility,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
    /// A emissão actual, ou a última.
    pub run_id: Option<Uuid>,
    pub started_at: Option<DateTime<Utc>>,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
}

impl LivePage {
    pub fn state(&self, now: DateTime<Utc>) -> State {
        let Some(started) = self.started_at else {
            return State::Waiting;
        };
        let seen = self.last_seen_at.unwrap_or(started);
        if self.ended_at.is_some() || now - seen > Duration::seconds(STALE_AFTER_SECS) {
            State::Ended
        } else {
            State::Live
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLivePage {
    pub id: Uuid,
    pub org_id: Uuid,
    pub slug: String,
    pub title: String,
    pub visibility: Visibility,
    pub created_by: Uuid,
}

/// Um ficheiro que se pode servir. Tudo o resto é recusado ANTES de haver um
/// caminho em disco: o nome vem do URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaFile {
    Playlist,
    Segment(u32),
}

pub const PLAYLIST: &str = "index.m3u8";

impl MediaFile {
    pub fn parse(name: &str) -> Option<Self> {
        if name == PLAYLIST {
            return Some(Self::Playlist);
        }
        let n = name.strip_prefix("seg_")?.strip_suffix(".ts")?;
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        n.parse().ok().map(Self::Segment)
    }

    /// O nome em disco, feito a partir do que se leu — nunca o texto do URL.
    pub fn file_name(self) -> String {
        match self {
            Self::Playlist => PLAYLIST.to_string(),
            Self::Segment(n) => format!("seg_{n}.ts"),
        }
    }
}

fn message(page_id: Uuid, exp: i64) -> String {
    format!("live-page:{page_id}:{exp}")
}

/// O acesso assinado (`<prazo>-<assinatura>`) aos segmentos de UMA página. Vai
/// no caminho e não na query: os segmentos resolvem-se relativos à playlist e
/// herdam-no, também no leitor nativo do Safari, que não aceita cabeçalhos.
pub fn sign_access(key: &[u8], page_id: Uuid, now: i64) -> String {
    let exp = now + ACCESS_TTL_SECS;
    let sig = hex::encode(crypto::hmac_sha256(key, message(page_id, exp)));
    format!("{exp}-{sig}")
}

/// Este `access` abre esta página, agora?
pub fn access_is_valid(key: &[u8], page: &LivePage, access: &str, now: i64) -> bool {
    if page.visibility == Visibility::Link {
        return access == OPEN_ACCESS;
    }
    let Some((exp, sig)) = access.split_once('-') else {
        return false;
    };
    let (Ok(exp), Ok(given)) = (exp.parse::<i64>(), hex::decode(sig)) else {
        return false;
    };
    if exp <= now || exp - now > ACCESS_TTL_SECS {
        return false;
    }
    crypto::ct_eq(&given, &crypto::hmac_sha256(key, message(page.id, exp)))
}

/// Posição numa listagem ordenada por `(created_at, id)`.
#[derive(Debug, Clone, Copy)]
pub struct PageCursor {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

/// Persistência das páginas. As operações de gestão levam sempre o `org_id`.
/// As que não o levam (`by_slug`, `by_id`) servem o espectador e o arranque da
/// emissão, onde a organização é o que se quer descobrir.
#[async_trait]
pub trait LivePageRepository: Send + Sync {
    /// `created_by` restringe às páginas dessa pessoa.
    async fn list(
        &self,
        org_id: Uuid,
        created_by: Option<Uuid>,
        after: Option<PageCursor>,
        limit: i64,
    ) -> Result<Vec<LivePage>, RepositoryError>;
    async fn create(&self, new: &NewLivePage) -> Result<LivePage, RepositoryError>;
    async fn get(&self, org_id: Uuid, id: Uuid) -> Result<Option<LivePage>, RepositoryError>;
    async fn update(
        &self,
        org_id: Uuid,
        id: Uuid,
        title: Option<&str>,
        visibility: Option<Visibility>,
    ) -> Result<Option<LivePage>, RepositoryError>;
    /// Apaga, se não estiver no ar. `false` = não apagou nada.
    async fn delete_if_idle(&self, org_id: Uuid, id: Uuid) -> Result<bool, RepositoryError>;
    async fn by_slug(&self, slug: &str) -> Result<Option<LivePage>, RepositoryError>;
    async fn by_id(&self, id: Uuid) -> Result<Option<LivePage>, RepositoryError>;
    /// Começa uma emissão nova, se não houver uma viva. Atómico: duas salas a
    /// pedir a mesma página ao mesmo tempo dão UMA emissão. `None` = ocupada.
    async fn begin_run(
        &self,
        org_id: Uuid,
        id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<LivePage>, RepositoryError>;
    /// Sinal de vida e fim: só valem para a emissão que os manda.
    async fn touch_run(&self, id: Uuid, run_id: Uuid) -> Result<(), RepositoryError>;
    async fn end_run(&self, id: Uuid, run_id: Uuid) -> Result<(), RepositoryError>;
    /// Das emissões dadas, as que estão vivas.
    async fn live_runs(&self, runs: &[Uuid]) -> Result<Vec<Uuid>, RepositoryError>;
}

/// Quem é membro ACTIVO de uma organização — a resposta é sempre a do contexto
/// da organização, nunca uma consulta própria daqui.
#[async_trait]
pub trait Membership: Send + Sync {
    async fn is_member(&self, org_id: Uuid, user_id: Uuid) -> Result<bool, RepositoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &[u8] = b"subchave-de-teste";
    const NOW: i64 = 1_800_000_000;

    fn page(visibility: Visibility) -> LivePage {
        LivePage {
            id: Uuid::from_u128(1),
            org_id: Uuid::from_u128(2),
            slug: "0".repeat(20),
            title: "Aula".into(),
            visibility,
            created_by: Uuid::from_u128(3),
            created_at: DateTime::from_timestamp(NOW, 0).unwrap(),
            run_id: None,
            started_at: None,
            last_seen_at: None,
            ended_at: None,
        }
    }

    #[test]
    fn a_dead_broadcaster_does_not_leave_the_page_live_forever() {
        let t = |s: i64| DateTime::from_timestamp(NOW + s, 0).unwrap();
        let mut p = page(Visibility::Link);
        assert_eq!(p.state(t(0)), State::Waiting);
        p.started_at = Some(t(0));
        p.last_seen_at = Some(t(100));
        assert_eq!(p.state(t(100 + STALE_AFTER_SECS)), State::Live);
        assert_eq!(p.state(t(101 + STALE_AFTER_SECS)), State::Ended);
        p.ended_at = Some(t(101));
        assert_eq!(p.state(t(101)), State::Ended);
    }

    #[test]
    fn only_the_playlist_and_numbered_segments_are_served() {
        assert_eq!(MediaFile::parse("index.m3u8"), Some(MediaFile::Playlist));
        assert_eq!(MediaFile::parse("seg_12.ts"), Some(MediaFile::Segment(12)));
        for bad in [
            "",
            "seg_.ts",
            "seg_-1.ts",
            "seg_+1.ts",
            "seg_1.ts.tmp",
            "../index.m3u8",
            "seg_../../x.ts",
            "seg_99999999999.ts",
            "INDEX.M3U8",
        ] {
            assert_eq!(MediaFile::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn organization_access_is_signed_per_page_and_expires() {
        let p = page(Visibility::Organization);
        let a = sign_access(KEY, p.id, NOW);
        assert!(access_is_valid(KEY, &p, &a, NOW));
        assert!(
            !access_is_valid(KEY, &p, &a, NOW + ACCESS_TTL_SECS),
            "vencido"
        );
        assert!(!access_is_valid(b"outra", &p, &a, NOW), "outra chave");
        assert!(!access_is_valid(KEY, &p, OPEN_ACCESS, NOW), "acesso aberto");
        let mut other = p.clone();
        other.id = Uuid::from_u128(9);
        assert!(!access_is_valid(KEY, &other, &a, NOW), "outra página");
        let far = sign_access(KEY, p.id, NOW + 60);
        assert!(!access_is_valid(KEY, &p, &far, NOW), "prazo acima do tecto");
        for bad in ["", "-", "x-y", "1-", "999999999999-00"] {
            assert!(!access_is_valid(KEY, &p, bad, NOW), "{bad}");
        }
    }

    #[test]
    fn making_a_page_private_closes_the_open_access() {
        assert!(access_is_valid(
            KEY,
            &page(Visibility::Link),
            OPEN_ACCESS,
            NOW
        ));
        assert!(!access_is_valid(
            KEY,
            &page(Visibility::Organization),
            OPEN_ACCESS,
            NOW
        ));
    }

    #[test]
    fn titles_are_trimmed_and_bounded() {
        assert_eq!(validate_title("  Aula 1 ").unwrap(), "Aula 1");
        assert!(validate_title("  ").is_err());
        assert!(validate_title(&"x".repeat(MAX_TITLE + 1)).is_err());
        assert!(validate_title("a\nb").is_err());
    }
}
