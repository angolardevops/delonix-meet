//! Canais de TV pela Internet (RFC-0001, Fase 1).
//!
//! Um canal é uma identidade persistente da organização — nome, endereço,
//! fuso, visibilidade e política de gravação — que existe entre emissões. As
//! regras de FORMA vivem aqui, sem IO; o adaptador Postgres e o HTTP só as
//! chamam. O fuso, que só a base sabe validar por inteiro (a lista IANA), é
//! verificado no adaptador.
//!
//! Chama-se `TvChannel` e não `Channel` porque `conferencing::channels::Channel`
//! já é o canal de LIGAÇÃO de um participante (app, SIP, telefone…).
//!
//! **Camada `domain` do módulo-piloto Seiva** (ver
//! `docs/padrao-seiva-no-delonix-meet.md`): aqui vivem a entidade, as regras de
//! forma e os PORTOS de saída (DDD clássico — a interface do repositório é da
//! linguagem do domínio). Não há IO: o adaptador Postgres está em
//! `delonix-meet-store` e o caso de uso em `delonix-meet-application`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use uuid::Uuid;

pub const MAX_NAME: usize = 120;
pub const MAX_DESCRIPTION: usize = 1000;
pub const MIN_SLUG: usize = 3;
pub const MAX_SLUG: usize = 63;
pub const MAX_TIMEZONE: usize = 64;
pub const MAX_RETENTION_DAYS: i32 = 3650;
/// Luanda: o fuso do mercado de origem. É só a omissão; o canal guarda o seu.
pub const DEFAULT_TIMEZONE: &str = "Africa/Luanda";

/// Quem pode ver o canal. `restricted` exige autorização por espectador (RF-12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Public,
    Private,
    Restricted,
}

impl Visibility {
    pub const ALL: [&'static str; 3] = ["public", "private", "restricted"];

    pub fn parse(s: &str) -> Result<Self, DomainError> {
        Ok(match s {
            "public" => Self::Public,
            "private" => Self::Private,
            "restricted" => Self::Restricted,
            other => {
                return Err(DomainError::invalid(
                    "tv.channel.invalid_visibility",
                    format!(
                        "visibilidade inválida «{other}» — válidas: {}",
                        Self::ALL.join(", ")
                    ),
                )
                .with_field("visibility", Self::ALL.join(" | ")))
            }
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
            Self::Restricted => "restricted",
        }
    }
}

pub fn validate_name(raw: &str) -> Result<String, DomainError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(DomainError::invalid(
            "tv.channel.invalid_name",
            format!("o nome tem de ter entre 1 e {MAX_NAME} caracteres, sem controlo"),
        )
        .with_field("name", format!("1 a {MAX_NAME} caracteres")));
    }
    Ok(name.to_string())
}

pub fn validate_description(raw: &str) -> Result<String, DomainError> {
    let d = raw.trim();
    if d.chars().count() > MAX_DESCRIPTION {
        return Err(DomainError::invalid(
            "tv.channel.invalid_description",
            format!("a descrição não pode passar de {MAX_DESCRIPTION} caracteres"),
        )
        .with_field("description", format!("até {MAX_DESCRIPTION} caracteres")));
    }
    Ok(d.to_string())
}

/// `a-z`, `0-9` e `-`; sem hífen nas pontas nem hífenes seguidos. Vai num URL
/// público, por isso é estrito: não se normaliza em silêncio, recusa-se.
pub fn validate_slug(raw: &str) -> Result<String, DomainError> {
    let s = raw.trim();
    let ok = (MIN_SLUG..=MAX_SLUG).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--");
    if !ok {
        return Err(DomainError::invalid(
            "tv.channel.invalid_slug",
            format!(
                "o endereço tem de ter {MIN_SLUG} a {MAX_SLUG} caracteres, só a-z, 0-9 e hífen \
                 (sem hífen nas pontas nem repetido)"
            ),
        )
        .with_field("slug", "a-z, 0-9 e hífen"));
    }
    Ok(s.to_string())
}

/// Forma do nome de um fuso IANA (`Area/Local`, ou `UTC`). Que ele EXISTA
/// confirma-o o adaptador contra `pg_timezone_names`.
pub fn validate_timezone_shape(raw: &str) -> Result<String, DomainError> {
    let tz = raw.trim();
    let ok = !tz.is_empty()
        && tz.len() <= MAX_TIMEZONE
        && tz
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'+' | b'-'))
        && !tz.starts_with('/')
        && !tz.ends_with('/')
        && !tz.contains("//");
    if !ok {
        return Err(DomainError::invalid(
            "tv.channel.invalid_timezone",
            "fuso inválido — use um nome IANA, por exemplo Africa/Luanda",
        )
        .with_field("timezone", "nome IANA"));
    }
    Ok(tz.to_string())
}

pub fn validate_retention_days(days: i32) -> Result<i32, DomainError> {
    if !(1..=MAX_RETENTION_DAYS).contains(&days) {
        return Err(DomainError::invalid(
            "tv.channel.invalid_retention",
            format!("a retenção tem de ser de 1 a {MAX_RETENTION_DAYS} dias"),
        )
        .with_field(
            "recording_retention_days",
            format!("1 a {MAX_RETENTION_DAYS}"),
        ));
    }
    Ok(days)
}

// ============================================================================
//  Entidade
// ============================================================================

/// Um canal, como o domínio o conhece. Não leva `serde`, `sqlx` nem `utoipa`:
/// o adaptador Postgres (`delonix-meet-store`) e o DTO de fio
/// (`delonix-meet-facade`) convertem para cá e daqui.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvChannel {
    pub id: Uuid,
    pub org_id: Uuid,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub timezone: String,
    pub visibility: Visibility,
    /// `draft` | `idle` | `on_air` | `degraded` | `suspended`. Só leitura: quem
    /// o muda é o motor de emissão, não esta superfície.
    pub status: String,
    pub recording_retention_days: Option<i32>,
    pub version: i32,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Um canal por criar, com TODAS as regras de forma já cumpridas: este tipo só
/// se constrói por [`NewTvChannel::validated`], por isso o adaptador que o
/// recebe não tem de voltar a validar nada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTvChannel {
    pub id: Uuid,
    pub org_id: Uuid,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub timezone: String,
    pub visibility: Visibility,
    pub recording_retention_days: Option<i32>,
    pub created_by: Uuid,
}

impl NewTvChannel {
    /// Valida a forma de tudo o que o cliente mandou e devolve o comando
    /// pronto. O fuso só fica validado À FORMA: que EXISTA na base IANA é uma
    /// pergunta ao [`TimezoneCatalog`], que o caso de uso faz a seguir.
    #[allow(clippy::too_many_arguments)]
    pub fn validated(
        id: Uuid,
        org_id: Uuid,
        created_by: Uuid,
        slug: &str,
        name: &str,
        description: Option<&str>,
        timezone: Option<&str>,
        visibility: Option<&str>,
        recording_retention_days: Option<i32>,
    ) -> Result<Self, DomainError> {
        Ok(Self {
            id,
            org_id,
            created_by,
            slug: validate_slug(slug)?,
            name: validate_name(name)?,
            description: validate_description(description.unwrap_or(""))?,
            timezone: validate_timezone_shape(timezone.unwrap_or(DEFAULT_TIMEZONE))?,
            visibility: Visibility::parse(visibility.unwrap_or("private"))?,
            recording_retention_days: recording_retention_days
                .map(validate_retention_days)
                .transpose()?,
        })
    }
}

/// O que uma alteração pode mexer. Cada campo a `None` fica como está; o
/// endereço (`slug`) não está aqui porque é a identidade pública do canal.
/// `recording_retention_days` tem dois níveis: `None` não mexe, `Some(None)`
/// limpa (volta à política da organização).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TvChannelPatch {
    pub name: Option<String>,
    pub description: Option<String>,
    pub timezone: Option<String>,
    pub visibility: Option<Visibility>,
    pub recording_retention_days: Option<Option<i32>>,
}

impl TvChannelPatch {
    /// Valida a forma de cada campo presente.
    pub fn validated(
        name: Option<&str>,
        description: Option<&str>,
        timezone: Option<&str>,
        visibility: Option<&str>,
        recording_retention_days: Option<Option<i32>>,
    ) -> Result<Self, DomainError> {
        Ok(Self {
            name: name.map(validate_name).transpose()?,
            description: description.map(validate_description).transpose()?,
            timezone: timezone.map(validate_timezone_shape).transpose()?,
            visibility: visibility.map(Visibility::parse).transpose()?,
            recording_retention_days: match recording_retention_days {
                None => None,
                Some(None) => Some(None),
                Some(Some(d)) => Some(Some(validate_retention_days(d)?)),
            },
        })
    }
}

/// A posição de onde a página seguinte continua: a chave de ordenação do
/// último canal lido (`created_at`, `id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelCursor {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

// ============================================================================
//  Portos de saída (DDD clássico: a interface do repositório é do domínio)
// ============================================================================

/// Uma operação de persistência falhou. Fala na linguagem do domínio: o
/// adaptador traduz o erro do sqlx para aqui, e o caso de uso traduz daqui
/// para [`DomainError`] — nenhum dos dois conhece o outro.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RepositoryError(pub String);

impl RepositoryError {
    pub fn new(detail: impl std::fmt::Display) -> Self {
        Self(detail.to_string())
    }
}

/// O que pode correr mal ao criar: ou o endereço já existe nesta organização
/// (regra de unicidade que só a base sabe arbitrar em concorrência), ou é uma
/// avaria.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CreateError {
    #[error("endereço já em uso")]
    SlugTaken,
    #[error(transparent)]
    Repository(#[from] RepositoryError),
}

/// O que aconteceu a um pedido de apagar. A distinção entre «não existe» e
/// «está em emissão» é de quem decide o estado HTTP, não do adaptador.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// Apagado; leva o endereço, que é o que a trilha de auditoria regista.
    Deleted { slug: String },
    /// Nada apagado: ou não existe, ou tem emissão por terminar.
    Refused,
}

/// Persistência dos canais de uma organização. Pequeno e por agregado: nenhum
/// método serve dois agregados, e toda a assinatura leva o `org_id` — o
/// isolamento entre organizações é do tipo, não da memória de quem escreve o
/// SQL (invariante 2 do `AGENTS.md`).
#[async_trait]
pub trait TvChannelRepository: Send + Sync {
    /// Página de canais ordenada por `(created_at, id)`, a começar depois de
    /// `after`. Lê `limit` linhas; quem pagina pede uma a mais.
    async fn list(
        &self,
        org_id: Uuid,
        after: Option<ChannelCursor>,
        limit: i64,
    ) -> Result<Vec<TvChannel>, RepositoryError>;

    /// Grava um canal novo (nasce em `draft`, versão 1).
    async fn create(&self, new: &NewTvChannel) -> Result<TvChannel, CreateError>;

    /// Um canal desta organização, ou nada.
    async fn get(&self, org_id: Uuid, id: Uuid) -> Result<Option<TvChannel>, RepositoryError>;

    /// Altera SE a versão ainda for `expected_version`, subindo-a. Devolve
    /// `None` quando nada se alterou — não existe, ou a versão está velha; é o
    /// caso de uso que relê para saber qual dos dois.
    async fn update(
        &self,
        org_id: Uuid,
        id: Uuid,
        expected_version: i32,
        patch: &TvChannelPatch,
    ) -> Result<Option<TvChannel>, RepositoryError>;

    /// Apaga SE não houver emissão por terminar. Um canal em emissão não se
    /// apaga: o `ON DELETE CASCADE` levava a sessão e o executor ficava a
    /// emitir para um canal que já não existe.
    async fn delete_if_idle(
        &self,
        org_id: Uuid,
        id: Uuid,
    ) -> Result<DeleteOutcome, RepositoryError>;
}

/// A lista de fusos IANA que esta instalação reconhece. É um porto à parte e
/// não um método do repositório: não é dos canais, é do relógio do sistema, e
/// a grelha de programação vai fazer-lhe a mesma pergunta (RF-14).
#[async_trait]
pub trait TimezoneCatalog: Send + Sync {
    async fn knows(&self, name: &str) -> Result<bool, RepositoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_e_estrito() {
        for ok in ["tv-angola", "canal1", "a1b", "abc"] {
            assert_eq!(validate_slug(ok).unwrap(), ok);
        }
        for mau in [
            "",
            "ab",
            "-abc",
            "abc-",
            "a--b",
            "TV-Angola",
            "tv angola",
            "tv_angola",
            "tv/angola",
            "canal.ao",
            "çanal",
        ] {
            let e = validate_slug(mau).unwrap_err();
            assert_eq!(e.code, "tv.channel.invalid_slug", "{mau:?}");
        }
        assert!(validate_slug(&"a".repeat(MAX_SLUG + 1)).is_err());
        assert!(validate_slug(&"a".repeat(MAX_SLUG)).is_ok());
    }

    #[test]
    fn nome_e_descricao_tem_limites() {
        assert_eq!(validate_name("  Canal Um ").unwrap(), "Canal Um");
        assert!(validate_name("   ").is_err());
        assert!(validate_name("a\nb").is_err());
        assert!(validate_name(&"x".repeat(MAX_NAME + 1)).is_err());
        assert!(validate_description(&"x".repeat(MAX_DESCRIPTION)).is_ok());
        assert!(validate_description(&"x".repeat(MAX_DESCRIPTION + 1)).is_err());
    }

    #[test]
    fn visibilidade_recusa_o_desconhecido() {
        for v in Visibility::ALL {
            assert_eq!(Visibility::parse(v).unwrap().as_str(), v);
        }
        let e = Visibility::parse("publico").unwrap_err();
        assert_eq!(e.code, "tv.channel.invalid_visibility");
    }

    #[test]
    fn fuso_tem_forma_iana() {
        for ok in [
            "Africa/Luanda",
            "UTC",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT+1",
        ] {
            assert!(validate_timezone_shape(ok).is_ok(), "{ok}");
        }
        for mau in [
            "",
            "/UTC",
            "Africa/",
            "Africa//Luanda",
            "Africa/Lu anda",
            "../etc/passwd;",
        ] {
            assert!(validate_timezone_shape(mau).is_err(), "{mau:?}");
        }
    }

    #[test]
    fn retencao_dentro_do_intervalo() {
        assert!(validate_retention_days(0).is_err());
        assert!(validate_retention_days(1).is_ok());
        assert!(validate_retention_days(MAX_RETENTION_DAYS).is_ok());
        assert!(validate_retention_days(MAX_RETENTION_DAYS + 1).is_err());
    }
}
