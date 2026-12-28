//! Correio, no bordo: por que relay se sai e o diálogo de SMTP. As regras estão em
//! `delonix_meet_domain::integration::mail`, a caixa de saída em
//! `delonix_meet_store::integration::mail`.
//!
//! Sai pelo relay da organização, se ela tiver um ligado, ou pelo do operador
//! (D7, ADR-0025). O host de uma organização foi escrito por um cliente e passa
//! sempre pela guarda de saída (ver `transport`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use lettre::message::header::ContentType;
use lettre::message::MessageBuilder;
use lettre::message::{MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use tokio::sync::Mutex;
use uuid::Uuid;

use delonix_meet_application::mail::MailSender;
use delonix_meet_core::DomainError;
pub use delonix_meet_domain::integration::mail::{Calendar, Outgoing, Purpose};
use delonix_meet_domain::integration::mail::{MailRelay, QueuedMail, SendError};
/// O `METHOD` de um calendário é definido no domínio (`scheduling::calendar`);
/// aqui só se re-exporta, para quem enfileira não precisar de dois caminhos.
pub use delonix_meet_domain::scheduling::calendar::Method as CalendarMethod;
pub use delonix_meet_store::integration::mail::sweep;
use delonix_meet_store::integration::mail::{self as store, PgMailQueue};

use crate::{error::ApiError, sessions::to_domain, AppState};

/// O relay DO OPERADOR está configurado?
///
/// É a resposta para o correio que não pertence a organização nenhuma. Para uma
/// mensagem de uma organização, a pergunta certa é [`enabled_for`]: desde o
/// SMTP por organização (ADR-0025), uma org com o seu próprio relay manda
/// correio mesmo que o operador não tenha nenhum.
pub fn enabled(state: &AppState) -> bool {
    state.config.smtp_host.is_some() && state.config.smtp_from.is_some()
}

/// O correio está configurado **para esta organização**: o relay dela, ou o do
/// operador.
pub async fn enabled_for(state: &AppState, org_id: Option<Uuid>) -> bool {
    if enabled(state) {
        return true;
    }
    match org_id {
        Some(org) => org_relay(state, org).await.is_some(),
        None => false,
    }
}

/// Enfileira uma mensagem. **Não envia**: o worker envia.
///
/// Separar as duas é o que torna a rota que chama isto rápida e honesta — uma
/// rota que esperasse pelo SMTP ficaria presa num relay lento, e um relay em
/// baixo passaria a ser um erro 500 na cara de quem pede a reposição.
///
/// Com o correio desligado devolve `mail.disabled` em vez de enfileirar
/// mensagens que ninguém vai enviar.
/// Devolve o id da mensagem criada, ou `None` quando a `dedupe_key` já tinha
/// mandado esta mensagem a este endereço — que não é um erro: é a defesa a
/// funcionar.
pub async fn enqueue(state: &AppState, msg: Outgoing<'_>) -> Result<Option<Uuid>, ApiError> {
    if !enabled_for(state, msg.org_id).await {
        return Err(DomainError::precondition(
            "mail.disabled",
            "o correio não está configurado neste servidor",
        )
        .into());
    }
    Ok(store::insert(&state.db, &msg).await?)
}

/// Por onde uma mensagem sai: o relay do operador, ou o da organização.
#[derive(Clone)]
pub(crate) struct Relay {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub starttls: bool,
    pub from: String,
    /// `true` quando o host foi escrito por um CLIENTE. Decide se a ligação
    /// passa pela guarda de saída: o relay do operador não precisa dela (ele
    /// declarou-o), o de uma organização precisa sempre.
    pub do_inquilino: bool,
}

/// O relay do operador, se estiver configurado.
pub(crate) fn operator_relay(state: &AppState) -> Option<Relay> {
    Some(Relay {
        host: state.config.smtp_host.clone()?,
        port: state.config.smtp_port,
        username: state.config.smtp_username.clone(),
        password: state.config.smtp_password.clone(),
        starttls: state.config.smtp_starttls,
        from: state.config.smtp_from.clone()?,
        do_inquilino: false,
    })
}

/// O relay desta organização, se tiver um LIGADO. A password abre-se aqui e
/// não sai deste módulo.
pub(crate) async fn org_relay(state: &AppState, org_id: Uuid) -> Option<Relay> {
    relay_da_org(state, org_id, true).await
}

/// O mesmo, **mesmo que esteja desligado**: serve a rota de verificação, que
/// existe para se provar uma configuração ANTES de a ligar.
pub(crate) async fn org_relay_any(state: &AppState, org_id: Uuid) -> Option<Relay> {
    relay_da_org(state, org_id, false).await
}

async fn relay_da_org(state: &AppState, org_id: Uuid, so_ligado: bool) -> Option<Relay> {
    let row = store::org_relay(&state.db, org_id, so_ligado).await;
    let row = row.ok().flatten()?;
    let password = if row.password_sealed.is_empty() {
        None
    } else {
        // Se a abertura falhar (chave rodada sem resselar), o relay fica
        // INUTILIZÁVEL em vez de tentar sem password: tentar sem ela seria
        // entregar a mensagem a um relay aberto, se houver.
        match crate::secrets_at_rest::open(&state.config, &row.password_sealed, &aad(org_id)) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!(%org_id, error = ?e,
                    "SMTP da organização: a password não abriu — o relay dela não é usado");
                return None;
            }
        }
    };
    Some(Relay {
        host: row.host,
        port: row.port.clamp(1, u16::MAX as i32) as u16,
        username: Some(row.username).filter(|u| !u.is_empty()),
        password,
        starttls: row.starttls,
        from: row.from_address,
        do_inquilino: true,
    })
}

/// O AAD da password selada: preso ao `org_id`, para uma linha copiada para
/// outra organização não se abrir. Pelo helper da casa, não por um `format!`
/// próprio — o formato do AAD é uma regra e tem um só dono.
pub(crate) fn aad(org_id: Uuid) -> String {
    crate::secrets_at_rest::aad("org_mail_settings", "password_sealed", org_id)
}

/// Um nome que não resolve pode ser o DNS em baixo, e isso passa sozinho. Um
/// destino que a guarda recusa não.
fn refused(e: ApiError) -> SendError {
    let e = to_domain(e);
    match e.code {
        "egress.host_unresolved" => SendError::transient(e.message),
        _ => SendError::permanent(e.message),
    }
}

/// Constrói o transporte para um relay.
///
/// **A diferença que importa está no `do_inquilino`.** Para o relay de uma
/// organização, o host foi escrito por um cliente, e por isso:
///
/// 1. passa pela guarda de saída (`resolve_tenant_target`), que resolve o nome
///    e aprova UM endereço;
/// 2. a ligação é feita a esse **endereço**, não ao nome — é isto que fecha a
///    janela do DNS rebinding, pela mesma razão que o `GuardedResolver` existe
///    para o HTTP;
/// 3. o certificado continua a ser validado contra o **NOME**, por
///    `TlsParameters::builder(nome)`. Ligar a um IP e validar o nome é o que dá
///    as duas garantias ao mesmo tempo.
///
/// O `builder_dangerous` tem esse nome por não pôr TLS sozinho; aqui o TLS é
/// posto explicitamente a seguir, excepto quando o relay o dispensa.
async fn transport(
    state: &AppState,
    r: &Relay,
) -> Result<AsyncSmtpTransport<Tokio1Executor>, SendError> {
    let mut b = if r.do_inquilino {
        let alvo = state
            .outbound
            .resolve_tenant_target(&r.host, r.port)
            .await
            .map_err(refused)?;
        let b = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(alvo.ip().to_string())
            .port(alvo.port());
        if r.starttls {
            let params = TlsParameters::builder(r.host.clone())
                .build()
                .map_err(|e| SendError::permanent(e.to_string()))?;
            b.tls(Tls::Required(params))
        } else {
            b
        }
    } else if r.starttls {
        AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&r.host)
            .map_err(|e| SendError::permanent(e.to_string()))?
            .port(r.port)
    } else {
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&r.host).port(r.port)
    }
    .timeout(Some(Duration::from_secs(20)));
    if let (Some(u), Some(p)) = (r.username.as_deref(), r.password.as_deref()) {
        b = b.credentials(Credentials::new(u.to_string(), p.to_string()));
    }
    Ok(b.build())
}

/// Liga-se ao relay e faz o diálogo de SMTP (incluindo a autenticação) **sem
/// mandar mensagem nenhuma**. É o que a rota de verificação usa: quem configura
/// um relay tem de poder saber se está certo sem esperar por um email perdido.
pub(crate) async fn test_relay(state: &AppState, r: &Relay) -> Result<(), String> {
    let tp = transport(state, r).await.map_err(|e| e.reason)?;
    match tp.test_connection().await {
        Ok(true) => Ok(()),
        Ok(false) => Err("o relay não respondeu ao diálogo de SMTP".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Põe o corpo na mensagem: texto simples, ou `multipart/alternative` com o
/// texto E o `text/calendar` quando a mensagem leva um convite.
///
/// **O `method` vai no `Content-Type` da parte**, e não só dentro do `.ics`: é
/// de lá que os clientes de correio o lêem. Um `REQUEST` sem ele é tratado como
/// um anexo qualquer — o convite aparece como ficheiro para descarregar em vez
/// de «aceitar/recusar», que é precisamente o que se está a corrigir.
///
/// A ordem das partes não é indiferente: num `multipart/alternative` o cliente
/// mostra a ÚLTIMA que entende, por isso o calendário vem depois do texto.
fn com_corpo(
    builder: MessageBuilder,
    body: &str,
    ics: Option<&str>,
    method: Option<&str>,
) -> Result<Message, lettre::error::Error> {
    let Some(ics) = ics else {
        return builder.body(body.to_owned());
    };
    // Vem da nossa própria base, mas escolhe-se de uma lista fechada: um valor
    // inesperado não vai montar um cabeçalho estranho.
    let method = match method {
        Some("PUBLISH") => "PUBLISH",
        Some("CANCEL") => "CANCEL",
        _ => "REQUEST",
    };
    let calendario = ContentType::parse(&format!("text/calendar; charset=utf-8; method={method}"))
        .expect("o Content-Type do calendário é construído de uma lista fechada");
    builder.multipart(
        MultiPart::alternative()
            .singlepart(
                SinglePart::builder()
                    .header(ContentType::TEXT_PLAIN)
                    .body(body.to_owned()),
            )
            .singlepart(
                SinglePart::builder()
                    .header(calendario)
                    .body(ics.to_owned()),
            ),
    )
}

/// O remetente e a ligação de um relay, ou porque é que não serve.
type Ready = Result<(String, AsyncSmtpTransport<Tokio1Executor>), SendError>;

/// Os relays de um lote. UM transporte por organização, não por mensagem:
/// construir o de um inquilino custa uma consulta de DNS, e um lote traz muitas
/// mensagens da mesma organização.
struct Relays<'a> {
    state: &'a AppState,
    open: Mutex<HashMap<Option<Uuid>, Ready>>,
}

impl Relays<'_> {
    /// O relay da organização, ou o do operador. A ordem é esta de propósito:
    /// quem configurou o seu próprio SMTP quer que o correio dele saia por lá.
    async fn connect(&self, org_id: Option<Uuid>) -> Ready {
        let own = match org_id {
            Some(org) => org_relay(self.state, org).await,
            None => None,
        };
        let Some(relay) = own.or_else(|| operator_relay(self.state)) else {
            return Err(SendError::permanent(
                "sem relay utilizável para esta organização",
            ));
        };
        match transport(self.state, &relay).await {
            Ok(tp) => Ok((relay.from, tp)),
            Err(e) => {
                tracing::warn!(org = ?org_id, error = %e.reason,
                    "correio: o relay desta organização não serve");
                Err(e)
            }
        }
    }

    async fn ready(&self, org_id: Option<Uuid>) -> Ready {
        let mut open = self.open.lock().await;
        if let Some(ready) = open.get(&org_id) {
            return ready.clone();
        }
        let ready = self.connect(org_id).await;
        open.insert(org_id, ready.clone());
        ready
    }
}

fn message(from: &str, m: &QueuedMail) -> Result<Message, SendError> {
    let wrong = |what: &str, e: String| SendError::permanent(format!("{what}: {e}"));
    let from = from.parse();
    let to = m.to.parse();
    let builder = Message::builder()
        .from(from.map_err(|e| wrong("remetente", format!("{e}")))?)
        .to(to.map_err(|e| wrong("destinatário", format!("{e}")))?)
        .subject(&m.subject);
    let ics = m.calendar_ics.as_deref();
    com_corpo(builder, &m.body, ics, m.calendar_method.as_deref())
        .map_err(|e| wrong("mensagem", e.to_string()))
}

#[async_trait::async_trait]
impl MailRelay for Relays<'_> {
    async fn send(&self, mail: &QueuedMail) -> Result<(), SendError> {
        let (from, tp) = self.ready(mail.org_id).await?;
        let sent = tp.send(message(&from, mail)?).await;
        // O relay pode estar em baixo: é a falha que a repetição existe para cobrir.
        sent.map(|_| ())
            .map_err(|e| SendError::transient(e.to_string()))
    }
}

/// Envia o que está na caixa de saída. Devolve quantas mensagens saíram.
pub async fn send_due(state: &Arc<AppState>) -> Result<usize, DomainError> {
    let sender = MailSender {
        queue: PgMailQueue::new(state.db.clone()),
        relay: Relays {
            state,
            open: Mutex::default(),
        },
    };
    sender.run_due().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_core::jobs::Failure;

    /// Uma falha momentânea do DNS perdia de vez o correio de uma organização.
    #[test]
    fn um_nome_que_nao_resolve_repete_se_e_um_destino_recusado_nao() {
        let e = |code| refused(DomainError::invalid(code, "x").into()).failure;
        assert_eq!(e("egress.host_unresolved"), Failure::Transient);
        assert_eq!(e("egress.destination_refused"), Failure::Permanent);
    }

    fn builder() -> MessageBuilder {
        Message::builder()
            .from("Delonix <nao-responder@exemplo.ao>".parse().unwrap())
            .to("maria@outra.ao".parse().unwrap())
            .subject("Convite: Revisão trimestral")
    }

    const ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nEND:VCALENDAR\r\n";

    fn texto(m: &Message) -> String {
        String::from_utf8_lossy(&m.formatted()).to_string()
    }

    #[test]
    fn sem_calendario_a_mensagem_sai_como_saia() {
        let m = com_corpo(builder(), "olá", None, None).unwrap();
        let s = texto(&m);
        assert!(!s.contains("multipart"), "{s}");
        assert!(!s.contains("text/calendar"), "{s}");
    }

    /// O `method` no `Content-Type` é o que distingue um convite de um anexo:
    /// é de lá que os clientes de correio o lêem.
    #[test]
    fn com_calendario_sai_multipart_com_o_method_no_content_type() {
        let m = com_corpo(builder(), "olá", Some(ICS), Some("REQUEST")).unwrap();
        let s = texto(&m);
        assert!(s.contains("multipart/alternative"), "{s}");
        assert!(s.contains("text/plain"), "{s}");
        assert!(
            s.contains("text/calendar; charset=utf-8; method=REQUEST"),
            "{s}"
        );
        assert!(s.contains("BEGIN:VCALENDAR"), "{s}");
    }

    #[test]
    fn o_cancelamento_leva_o_seu_method() {
        let s = texto(&com_corpo(builder(), "olá", Some(ICS), Some("CANCEL")).unwrap());
        assert!(s.contains("method=CANCEL"), "{s}");
    }

    /// A coluna é texto, por isso um valor inesperado é possível — e não pode
    /// montar um cabeçalho estranho nem fazer o envio entrar em pânico.
    #[test]
    fn um_method_desconhecido_cai_em_request() {
        for valor in [None, Some(""), Some("lixo; charset=x"), Some("REPLY")] {
            let s = texto(&com_corpo(builder(), "olá", Some(ICS), valor).unwrap());
            assert!(s.contains("method=REQUEST"), "{valor:?}: {s}");
            assert!(!s.contains("lixo"), "{valor:?}: {s}");
        }
    }

    /// Num `multipart/alternative` o cliente mostra a ÚLTIMA parte que entende.
    /// Com a ordem trocada, o convite perdia para o texto e voltava a ser um
    /// link que alguém copia à mão.
    #[test]
    fn o_calendario_vem_depois_do_texto() {
        let s = texto(&com_corpo(builder(), "olá", Some(ICS), Some("REQUEST")).unwrap());
        assert!(
            s.find("text/plain").unwrap() < s.find("text/calendar").unwrap(),
            "{s}"
        );
    }
}
