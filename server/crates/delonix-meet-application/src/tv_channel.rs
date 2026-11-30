//! Casos de uso dos canais de TV (RFC-0001, Fase 1).
//!
//! Tudo o que o handler fazia — validar, decidir entre `404` e `409`, escrever
//! a trilha — vive aqui, sem SQL e sem HTTP. O handler ficou com o que é
//! mesmo do transporte: extrair, autorizar, mapear o estado.

use chrono::{DateTime, Utc};
use delonix_meet_core::{
    page::{Page, PageRequest},
    DomainError,
};
use delonix_meet_domain::content::tv_channel as rules;
use delonix_meet_facade::tv_channel::{
    CreateTvChannelReq, TvChannel, TvChannelPage, TvChannels, UpdateTvChannelReq, NOT_FOUND,
};
use delonix_meet_facade::Caller;
use seiva_ports::{AuditEntry, AuditSink, IdGenerator};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A posição guardada no `page_token`. A forma não muda desde a primeira
/// versão: um token emitido antes desta migração continua a ser lido.
#[derive(Serialize, Deserialize)]
struct Cursor {
    at: DateTime<Utc>,
    id: Uuid,
}

/// O caso de uso dos canais, sobre os seus portos. Genérico e não `dyn`: o
/// compilador vê o tipo concreto na composição, e um teste injecta duplos.
pub struct TvChannelService<R, T, A, G> {
    pub repository: R,
    pub timezones: T,
    pub audit: A,
    pub ids: G,
}

/// A entidade do domínio vista do lado do fio. É aqui — e só aqui — que o
/// domínio se transforma em contrato: um campo novo na entidade não chega ao
/// cliente sem passar por esta função.
fn to_dto(c: rules::TvChannel) -> TvChannel {
    TvChannel {
        id: c.id,
        org_id: c.org_id,
        slug: c.slug,
        name: c.name,
        description: c.description,
        timezone: c.timezone,
        visibility: c.visibility.as_str().to_string(),
        status: c.status,
        recording_retention_days: c.recording_retention_days,
        version: c.version,
        created_by: c.created_by,
        created_at: c.created_at,
        updated_at: c.updated_at,
    }
}

/// Uma avaria da persistência nunca sai em detalhe para o cliente: vira um
/// erro interno com o código genérico, como qualquer outra.
fn boom(e: rules::RepositoryError) -> DomainError {
    DomainError::internal(e)
}

/// «Não existe» — e um canal de outra organização responde exactamente o
/// mesmo, que é o que esconde a existência (invariante 2 do `AGENTS.md`).
fn nao_existe() -> DomainError {
    DomainError::not_found(NOT_FOUND)
}

impl<R, T, A, G> TvChannelService<R, T, A, G>
where
    R: rules::TvChannelRepository,
    T: rules::TimezoneCatalog,
    A: AuditSink,
    G: IdGenerator,
{
    /// O fuso tem de existir na base IANA — a mesma que a grelha de
    /// programação vai usar para converter horários (RF-14).
    async fn require_known_timezone(&self, tz: &str) -> Result<(), DomainError> {
        if self.timezones.knows(tz).await.map_err(boom)? {
            return Ok(());
        }
        Err(
            DomainError::invalid(
                "tv.channel.unknown_timezone",
                format!("o fuso «{tz}» não existe na base IANA"),
            )
            .with_field("timezone", "nome IANA, por exemplo Africa/Luanda"),
        )
    }

    /// Regista na trilha imutável. Uma trilha que falha não desfaz o que já foi
    /// feito, mas também não passa em silêncio — o adaptador avisa no log.
    async fn record(&self, caller: &Caller, action: &str, summary: String) {
        let entry = AuditEntry::new(caller.user_id().to_string(), action, "ok")
            .in_tenant(Some(caller.org_id().to_string()))
            .with_detail("summary", summary)
            .redacted();
        let _ = self.audit.record(&entry).await;
    }

    async fn fetch(&self, caller: &Caller, id: Uuid) -> Result<rules::TvChannel, DomainError> {
        self.repository
            .get(caller.org_id(), id)
            .await
            .map_err(boom)?
            .ok_or_else(nao_existe)
    }
}

impl<R, T, A, G> TvChannels for TvChannelService<R, T, A, G>
where
    R: rules::TvChannelRepository,
    T: rules::TimezoneCatalog,
    A: AuditSink,
    G: IdGenerator,
{
    async fn list(
        &self,
        caller: &Caller,
        page: PageRequest,
    ) -> Result<TvChannelPage, DomainError> {
        let size = page.size();
        let cursor: Option<Cursor> = page.cursor()?;
        // Lê uma linha a mais do que cabe na página: é assim que se sabe se há
        // página seguinte sem um `COUNT` por cima da tabela.
        let rows = self
            .repository
            .list(
                caller.org_id(),
                cursor.map(|c| rules::ChannelCursor { at: c.at, id: c.id }),
                size as i64 + 1,
            )
            .await
            .map_err(boom)?;
        let p = Page::from_overfetch(rows, size, |c| Cursor {
            at: c.created_at,
            id: c.id,
        });
        Ok(TvChannelPage {
            items: p.items.into_iter().map(to_dto).collect(),
            next_page_token: p.next_page_token,
        })
    }

    async fn create(
        &self,
        caller: &Caller,
        cmd: CreateTvChannelReq,
    ) -> Result<TvChannel, DomainError> {
        // Valida TUDO antes de escrever.
        let new = rules::NewTvChannel::validated(
            Uuid::from_bytes(self.ids.new_id().0),
            caller.org_id(),
            caller.user_id(),
            &cmd.slug,
            &cmd.name,
            cmd.description.as_deref(),
            cmd.timezone.as_deref(),
            cmd.visibility.as_deref(),
            cmd.recording_retention_days,
        )?;
        self.require_known_timezone(&new.timezone).await?;

        let channel = self.repository.create(&new).await.map_err(|e| match e {
            rules::CreateError::SlugTaken => DomainError::conflict(
                "tv.channel.slug_taken",
                "já existe um canal com este endereço nesta organização",
            )
            .with_field("slug", "já em uso"),
            rules::CreateError::Repository(e) => boom(e),
        })?;
        self.record(
            caller,
            "tv.channel.created",
            format!("{} ({})", channel.id, channel.slug),
        )
        .await;
        Ok(to_dto(channel))
    }

    async fn get(&self, caller: &Caller, channel_id: Uuid) -> Result<TvChannel, DomainError> {
        Ok(to_dto(self.fetch(caller, channel_id).await?))
    }

    async fn update(
        &self,
        caller: &Caller,
        channel_id: Uuid,
        cmd: UpdateTvChannelReq,
    ) -> Result<TvChannel, DomainError> {
        let patch = rules::TvChannelPatch::validated(
            cmd.name.as_deref(),
            cmd.description.as_deref(),
            cmd.timezone.as_deref(),
            cmd.visibility.as_deref(),
            cmd.recording_retention_days,
        )?;
        if let Some(tz) = patch.timezone.as_deref() {
            self.require_known_timezone(tz).await?;
        }
        let updated = self
            .repository
            .update(caller.org_id(), channel_id, cmd.version, &patch)
            .await
            .map_err(boom)?;
        let Some(channel) = updated else {
            // Nada alterado: ou não existe (404), ou a versão está velha (409).
            let actual = self.fetch(caller, channel_id).await?;
            return Err(DomainError::conflict(
                "tv.channel.version_conflict",
                format!(
                    "o canal foi alterado por outra pessoa (versão {} em vez de {}) — releia e volte a tentar",
                    actual.version, cmd.version
                ),
            ));
        };
        self.record(
            caller,
            "tv.channel.updated",
            format!("{channel_id} v{}", channel.version),
        )
        .await;
        Ok(to_dto(channel))
    }

    async fn delete(&self, caller: &Caller, channel_id: Uuid) -> Result<(), DomainError> {
        match self
            .repository
            .delete_if_idle(caller.org_id(), channel_id)
            .await
            .map_err(boom)?
        {
            rules::DeleteOutcome::Deleted { slug } => {
                self.record(
                    caller,
                    "tv.channel.deleted",
                    format!("{channel_id} ({slug})"),
                )
                .await;
                Ok(())
            }
            // Nada apagado: não existe (404) ou está em emissão (409).
            rules::DeleteOutcome::Refused => {
                self.fetch(caller, channel_id).await?;
                Err(DomainError::conflict(
                    "tv.channel.on_air",
                    "o canal tem uma emissão por terminar — pare-a antes de o apagar",
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seiva_testing::{RecordingAuditSink, SequenceIdGenerator};
    use std::sync::Mutex;

    /// Repositório em memória: só guarda e devolve, sem uma regra sua. As
    /// regras são do domínio e do caso de uso — é isso que estes testes medem.
    #[derive(Default)]
    struct FakeRepo {
        canais: Mutex<Vec<rules::TvChannel>>,
        /// Canais que uma emissão por terminar prende.
        no_ar: Mutex<Vec<Uuid>>,
    }

    impl FakeRepo {
        fn com(canal: rules::TvChannel) -> Self {
            Self {
                canais: Mutex::new(vec![canal]),
                no_ar: Mutex::new(Vec::new()),
            }
        }
    }

    fn canal(org: Uuid, id: Uuid, slug: &str, version: i32) -> rules::TvChannel {
        rules::TvChannel {
            id,
            org_id: org,
            slug: slug.to_string(),
            name: "Canal".into(),
            description: String::new(),
            timezone: rules::DEFAULT_TIMEZONE.into(),
            visibility: rules::Visibility::Private,
            status: "draft".into(),
            recording_retention_days: None,
            version,
            created_by: Uuid::nil(),
            created_at: DateTime::<Utc>::MIN_UTC,
            updated_at: DateTime::<Utc>::MIN_UTC,
        }
    }

    #[async_trait::async_trait]
    impl rules::TvChannelRepository for FakeRepo {
        async fn list(
            &self,
            org_id: Uuid,
            _after: Option<rules::ChannelCursor>,
            limit: i64,
        ) -> Result<Vec<rules::TvChannel>, rules::RepositoryError> {
            Ok(self
                .canais
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.org_id == org_id)
                .take(limit as usize)
                .cloned()
                .collect())
        }

        async fn create(
            &self,
            new: &rules::NewTvChannel,
        ) -> Result<rules::TvChannel, rules::CreateError> {
            let mut canais = self.canais.lock().unwrap();
            if canais
                .iter()
                .any(|c| c.org_id == new.org_id && c.slug == new.slug)
            {
                return Err(rules::CreateError::SlugTaken);
            }
            let c = rules::TvChannel {
                id: new.id,
                org_id: new.org_id,
                slug: new.slug.clone(),
                name: new.name.clone(),
                description: new.description.clone(),
                timezone: new.timezone.clone(),
                visibility: new.visibility,
                status: "draft".into(),
                recording_retention_days: new.recording_retention_days,
                version: 1,
                created_by: new.created_by,
                created_at: DateTime::<Utc>::MIN_UTC,
                updated_at: DateTime::<Utc>::MIN_UTC,
            };
            canais.push(c.clone());
            Ok(c)
        }

        async fn get(
            &self,
            org_id: Uuid,
            id: Uuid,
        ) -> Result<Option<rules::TvChannel>, rules::RepositoryError> {
            Ok(self
                .canais
                .lock()
                .unwrap()
                .iter()
                .find(|c| c.id == id && c.org_id == org_id)
                .cloned())
        }

        async fn update(
            &self,
            org_id: Uuid,
            id: Uuid,
            expected_version: i32,
            patch: &rules::TvChannelPatch,
        ) -> Result<Option<rules::TvChannel>, rules::RepositoryError> {
            let mut canais = self.canais.lock().unwrap();
            let Some(c) = canais
                .iter_mut()
                .find(|c| c.id == id && c.org_id == org_id && c.version == expected_version)
            else {
                return Ok(None);
            };
            if let Some(n) = &patch.name {
                c.name = n.clone();
            }
            if let Some(v) = patch.visibility {
                c.visibility = v;
            }
            c.version += 1;
            Ok(Some(c.clone()))
        }

        async fn delete_if_idle(
            &self,
            org_id: Uuid,
            id: Uuid,
        ) -> Result<rules::DeleteOutcome, rules::RepositoryError> {
            if self.no_ar.lock().unwrap().contains(&id) {
                return Ok(rules::DeleteOutcome::Refused);
            }
            let mut canais = self.canais.lock().unwrap();
            let Some(i) = canais
                .iter()
                .position(|c| c.id == id && c.org_id == org_id)
            else {
                return Ok(rules::DeleteOutcome::Refused);
            };
            Ok(rules::DeleteOutcome::Deleted {
                slug: canais.remove(i).slug,
            })
        }
    }

    /// Catálogo de fusos com uma lista fixa.
    struct Fusos(&'static [&'static str]);

    #[async_trait::async_trait]
    impl rules::TimezoneCatalog for Fusos {
        async fn knows(&self, name: &str) -> Result<bool, rules::RepositoryError> {
            Ok(self.0.contains(&name))
        }
    }

    type Servico = TvChannelService<FakeRepo, Fusos, RecordingAuditSink, SequenceIdGenerator>;

    fn servico(repo: FakeRepo) -> Servico {
        TvChannelService {
            repository: repo,
            timezones: Fusos(&["Africa/Luanda", "UTC"]),
            audit: RecordingAuditSink::new(),
            ids: SequenceIdGenerator::new(),
        }
    }

    fn quem(org: Uuid) -> Caller {
        Caller::verified(Uuid::from_u128(7), org)
    }

    fn pedido(slug: &str) -> CreateTvChannelReq {
        CreateTvChannelReq {
            slug: slug.into(),
            name: "  TV Alfa ".into(),
            description: None,
            timezone: None,
            visibility: None,
            recording_retention_days: None,
        }
    }

    #[tokio::test]
    async fn cria_com_as_omissoes_e_deixa_rasto() {
        let org = Uuid::from_u128(1);
        let s = servico(FakeRepo::default());
        let c = s.create(&quem(org), pedido("tv-alfa")).await.unwrap();

        assert_eq!(c.name, "TV Alfa", "o nome vem aparado");
        assert_eq!(c.visibility, "private");
        assert_eq!(c.timezone, "Africa/Luanda");
        assert_eq!(c.status, "draft");
        assert_eq!(c.version, 1);

        let rasto = s.audit.entries();
        assert_eq!(rasto.len(), 1);
        assert_eq!(rasto[0].operation, "tv.channel.created");
        assert_eq!(rasto[0].tenant.as_deref(), Some(org.to_string().as_str()));
    }

    #[tokio::test]
    async fn um_fuso_que_a_base_nao_conhece_nao_passa() {
        let s = servico(FakeRepo::default());
        let mut req = pedido("tv-alfa");
        req.timezone = Some("Africa/Lisboa".into());
        let e = s.create(&quem(Uuid::from_u128(1)), req).await.unwrap_err();
        assert_eq!(e.code, "tv.channel.unknown_timezone");
        assert!(s.audit.entries().is_empty(), "o que não grava não se audita");
    }

    #[tokio::test]
    async fn o_endereco_repetido_e_conflito() {
        let s = servico(FakeRepo::default());
        let quem = quem(Uuid::from_u128(1));
        s.create(&quem, pedido("tv-alfa")).await.unwrap();
        let e = s.create(&quem, pedido("tv-alfa")).await.unwrap_err();
        assert_eq!(e.code, "tv.channel.slug_taken");
    }

    #[tokio::test]
    async fn um_canal_de_outra_organizacao_e_um_que_nao_existe_respondem_o_mesmo() {
        let alfa = Uuid::from_u128(1);
        let beta = Uuid::from_u128(2);
        let id = Uuid::from_u128(10);
        let s = servico(FakeRepo::com(canal(alfa, id, "tv-alfa", 1)));

        let alheio = s.get(&quem(beta), id).await.unwrap_err();
        let nenhum = s.get(&quem(beta), Uuid::from_u128(99)).await.unwrap_err();
        assert_eq!(alheio.code, nenhum.code);
        assert_eq!(alheio.kind, nenhum.kind);
        assert_eq!(alheio.code, NOT_FOUND);
    }

    #[tokio::test]
    async fn uma_versao_velha_da_conflito_e_uma_inexistente_da_404() {
        let org = Uuid::from_u128(1);
        let id = Uuid::from_u128(10);
        let s = servico(FakeRepo::com(canal(org, id, "tv-alfa", 3)));
        let alterar = |v| UpdateTvChannelReq {
            version: v,
            name: Some("Outro".into()),
            description: None,
            timezone: None,
            visibility: None,
            recording_retention_days: None,
        };

        let e = s.update(&quem(org), id, alterar(1)).await.unwrap_err();
        assert_eq!(e.code, "tv.channel.version_conflict");
        assert!(e.message.contains("versão 3 em vez de 1"));

        let e = s
            .update(&quem(org), Uuid::from_u128(99), alterar(1))
            .await
            .unwrap_err();
        assert_eq!(e.code, NOT_FOUND);

        let ok = s.update(&quem(org), id, alterar(3)).await.unwrap();
        assert_eq!(ok.version, 4, "a versão sobe a cada alteração");
    }

    #[tokio::test]
    async fn um_canal_em_emissao_nao_se_apaga() {
        let org = Uuid::from_u128(1);
        let id = Uuid::from_u128(10);
        let repo = FakeRepo::com(canal(org, id, "tv-alfa", 1));
        repo.no_ar.lock().unwrap().push(id);
        let s = servico(repo);

        let e = s.delete(&quem(org), id).await.unwrap_err();
        assert_eq!(e.code, "tv.channel.on_air");

        s.repository.no_ar.lock().unwrap().clear();
        s.delete(&quem(org), id).await.unwrap();
        assert_eq!(s.audit.entries().last().unwrap().operation, "tv.channel.deleted");
        assert_eq!(s.delete(&quem(org), id).await.unwrap_err().code, NOT_FOUND);
    }
}
