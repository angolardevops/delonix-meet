//! A cadeia da dobragem ao vivo: frase → tradução → voz → pista (ADR-0030).
//!
//! # O que já existia, e por isso não se refez
//!
//! **O ASR não é nosso.** Cada cliente transcreve o PRÓPRIO microfone e manda
//! a frase final em `ClientMsg::Transcript` — o servidor já a recebe, já a
//! passa pelo DLP e já a difunde. A dobragem entra DEPOIS dessa limpeza, e é
//! uma propriedade que vale a pena dizer em voz alta: **o que o DLP mascarou
//! na legenda fica mascarado também na voz**. Montar um segundo ASR do lado do
//! servidor seria pagar duas vezes pela mesma frase e abrir um caminho em que
//! a voz podia dizer o que a legenda escondeu.
//!
//! **A tradução também não.** `ai::translate` fala com o Ollama in-cluster.
//!
//! O que esta peça acrescenta é o fim da cadeia: pedir a voz ao `tts-server`,
//! partir o PCM em quadros de 20 ms, codificá-los em Opus e empurrá-los pela
//! fila que o SFU devolveu.
//!
//! # Três decisões que são regras, e não configuração
//!
//! 1. **Uma fila por língua, com fundo.** Se a síntese se atrasar, as frases
//!    novas NÃO se acumulam sem limite: a mais velha cai e fica no log. Uma
//!    dobragem três frases atrasada já não é dobragem — é confusão, e o
//!    ouvinte não tem como saber que está a ouvir o passado.
//! 2. **Nunca se corta uma frase a meio, e uma falha DIZ-SE.** Se a tradução ou
//!    a voz não respondem, aquela frase não se diz e a pista passa a
//!    [`TrackState::Stalled`]: o cliente repõe o original, que tinha baixado,
//!    até a dobragem voltar a falar.
//! 3. **O ritmo é o do áudio, não o da CPU.** Os quadros saem a 20 ms de
//!    intervalo, como sairiam de um microfone. Despejá-los o mais depressa
//!    possível encheria o jitter buffer do ouvinte e dava fala acelerada.

use crate::error::ApiError;
use crate::sfu::BridgePacket;
use crate::signaling::ServerMsg;
use crate::AppState;
use delonix_meet_core::DomainError;
use delonix_meet_domain::conferencing::dubbing as rules;
use delonix_meet_domain::identity::authorization::{Capability, ResourceScope};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;
use webrtc::rtp::header::Header;

/// Opus é sempre 48 kHz na sala, e o `tts-server` entrega já nessa taxa.
const TAXA: u32 = 48_000;
/// 20 ms — o mesmo quadro do resto do áudio desta casa.
const AMOSTRAS_POR_QUADRO: usize = (TAXA / 50) as usize;
/// O payload type do Opus, como a ponte o usa.
const OPUS_PT: u8 = 111;

/// Quantas frases esperam pela voz antes de a mais velha cair.
///
/// Duas, e não vinte: ver a decisão 1 do cabeçalho. Com o tecto de três
/// línguas (ADR-0030) são seis frases em voo no pior caso.
const FILA: usize = 2;

/// Uma frase mais velha do que isto já não se dobra: quem a ouvisse estaria a
/// ouvir o passado sem o saber.
const MAX_AGE: Duration = Duration::from_secs(15);

/// Quanto uma frase espera por uma vaga de inferência antes de desistir.
const SLOT_WAIT: Duration = Duration::from_secs(8);

/// Uma frase da sala, na língua de quem a disse e já limpa pelo DLP.
#[derive(Clone)]
struct Phrase {
    text: String,
    heard_at: Instant,
}

/// O que a pista está a fazer — é o que o cliente lê para saber se pode baixar
/// o original (ADR-0030, «Risco que se nomeia»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrackState {
    /// Ligada, ainda sem nada dito.
    Waiting,
    /// A última frase saiu.
    Live,
    /// A última frase falhou: ouve-se o original.
    Stalled,
}

/// Uma língua ligada numa sala, como a sala a vê.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DubTrack {
    pub lang: String,
    pub state: TrackState,
    /// Atraso MEDIDO da última frase: do fim da fala ao primeiro som.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
}

/// Pede a voz ao `tts-server` e devolve o PCM 16-bit mono a 48 kHz.
///
/// `None` quando a dobragem está desligada (sem `TTS_URL`), quando o serviço
/// recusa, ou quando o corpo não é um WAV que saibamos ler — e em qualquer
/// desses casos a frase não se diz (decisão 2).
pub async fn sintetiza(state: &AppState, texto: &str, lang: &str) -> Option<Vec<i16>> {
    let base = state.config.tts_url.as_deref()?;
    let url = format!("{}/synthesize", base.trim_end_matches('/'));
    // A credencial é o MESMO segredo que o whisper-server valida: um token
    // curto, assinado por nós, para o serviço saber que o pedido é do
    // servidor e não de quem alcançou o caminho.
    let token = ficha_de_servico(state)?;
    let resp = state
        .outbound
        .operator()
        .post(&url)
        .bearer_auth(token)
        .json(&serde_json::json!({ "text": texto, "lang": lang }))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        tracing::warn!(%lang, status = %resp.status(), "dobragem: o tts-server recusou a frase");
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    pcm_de_wav(&bytes)
}

/// Uma ficha curta para o `tts-server`, assinada com o `JWT_SECRET`.
///
/// O serviço valida-a como o `whisper-server` valida a dele: sem segredo, nada
/// é aceite. Não é um token de utilizador — a dobragem não age por ninguém,
/// di-la a frase que a sala já difundiu.
fn ficha_de_servico(state: &AppState) -> Option<String> {
    use jsonwebtoken::{encode, EncodingKey, Header as JwtHeader};
    #[derive(serde::Serialize)]
    struct Claims<'a> {
        typ: &'a str,
        exp: u64,
    }
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs()
        + 60;
    encode(
        &JwtHeader::default(),
        &Claims {
            typ: "service",
            exp,
        },
        &EncodingKey::from_secret(state.config.jwt_secret.as_bytes()),
    )
    .ok()
}

/// Extrai as amostras de um WAV PCM 16-bit mono a 48 kHz.
///
/// Lê o cabeçalho em vez de assumir 44 bytes: um WAV com um bloco `LIST` antes
/// do `data` — que algumas bibliotecas escrevem — daria ruído branco se se
/// saltasse um número fixo.
pub fn pcm_de_wav(bytes: &[u8]) -> Option<Vec<i16>> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut i = 12;
    while i + 8 <= bytes.len() {
        let id = &bytes[i..i + 4];
        let tam = u32::from_le_bytes(bytes[i + 4..i + 8].try_into().ok()?) as usize;
        let corpo = i + 8;
        if id == b"data" {
            let fim = corpo.saturating_add(tam).min(bytes.len());
            let n = (fim - corpo) / 2;
            return Some(
                (0..n)
                    .map(|i| i16::from_le_bytes([bytes[corpo + 2 * i], bytes[corpo + 2 * i + 1]]))
                    .collect(),
            );
        }
        i = corpo + tam + (tam & 1); // os blocos RIFF alinham a par
    }
    None
}

/// Parte o PCM em quadros de 20 ms, **enchendo o último com silêncio**.
///
/// A sobra não se deita fora: numa frase de 4,13 s sobram 631 amostras (13 ms
/// de fala), e cortá-las comia a última sílaba. Também não se emite um quadro
/// curto — o Opus recusa um tamanho que não seja dos dele.
pub fn quadros(pcm: &[i16]) -> Vec<Vec<i16>> {
    let mut v: Vec<Vec<i16>> = pcm
        .chunks(AMOSTRAS_POR_QUADRO)
        .map(|c| {
            let mut q = c.to_vec();
            q.resize(AMOSTRAS_POR_QUADRO, 0);
            q
        })
        .collect();
    if v.last().is_some_and(|q| q.iter().all(|&s| s == 0)) && v.len() > 1 {
        // Um quadro inteiramente silencioso no fim não acrescenta nada.
        v.pop();
    }
    v
}

/// Uma língua ligada numa sala. Largar isto pára as duas tarefas, o que fecha a
/// fila de RTP, e o SFU retira a publicação sozinho — é assim que desligar uma
/// língua liberta a vaga de imediato, mesmo a meio de uma frase.
struct Pista {
    /// `broadcast` e não `mpsc` por uma razão só: cheia, deita fora a frase
    /// MAIS VELHA (decisão 1). Um `mpsc` recusava a nova e dizia a antiga.
    tx: broadcast::Sender<Phrase>,
    status: Arc<Mutex<(TrackState, Option<u64>)>>,
    tasks: [tokio::task::AbortHandle; 2],
}

impl Drop for Pista {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// Arranca a cadeia de uma língua.
///
/// `prepare` leva a frase à voz (tradução + síntese; `None` = falhou) e
/// `on_change` é chamado sempre que o estado ou o atraso mudam. Recebem-se como
/// argumentos para a cadeia se poder provar sem LLM nem `tts-server`.
///
/// UMA tarefa prepara, em série, e outra diz. Em série de propósito: preparar
/// cada frase na sua tarefa deixava a segunda, mais curta, passar à frente.
fn start_track<P, Fut, C>(
    lang: String,
    rtp: mpsc::Sender<BridgePacket>,
    ssrc: u32,
    prepare: P,
    on_change: C,
) -> Pista
where
    P: Fn(String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Option<Vec<i16>>> + Send,
    C: Fn() + Send + Sync + 'static,
{
    let (tx, mut phrases) = broadcast::channel::<Phrase>(FILA);
    let (voice_tx, mut voice_rx) = mpsc::channel::<(Vec<i16>, Instant)>(1);
    let status = Arc::new(Mutex::new((TrackState::Waiting, None)));
    let report = {
        let status = status.clone();
        Arc::new(move |state: TrackState, delay: Option<u64>| {
            *status.lock().unwrap_or_else(|e| e.into_inner()) = (state, delay);
            on_change();
        })
    };

    let preparing = {
        let (lang, report) = (lang.clone(), report.clone());
        tokio::spawn(async move {
            loop {
                let phrase = match phrases.recv().await {
                    Ok(p) => p,
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(%lang, perdidas = n, "dobragem: fila cheia, frases velhas descartadas");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                if phrase.heard_at.elapsed() > MAX_AGE {
                    tracing::warn!(%lang, "dobragem: frase velha demais, descartada");
                    continue;
                }
                match prepare(phrase.text).await {
                    Some(pcm) if !pcm.is_empty() => {
                        if voice_tx.send((pcm, phrase.heard_at)).await.is_err() {
                            return;
                        }
                    }
                    // Dizer o original na pista da tradução seria pior do que
                    // o silêncio: quem a escolheu já o tem, baixado.
                    _ => {
                        tracing::warn!(%lang, "dobragem: frase calada (tradução ou voz falhou)");
                        report(TrackState::Stalled, None);
                    }
                }
            }
        })
    };

    let speaking = tokio::spawn(async move {
        let Ok(mut enc) = opus_rs::OpusEncoder::new(TAXA as i32, 1, opus_rs::Application::Voip)
        else {
            tracing::error!(%lang, "dobragem: codificador Opus não arrancou — pista morta");
            report(TrackState::Stalled, None);
            return;
        };
        enc.bitrate_bps = 32_000;
        let mut ts: u32 = 0;
        let mut seq: u16 = 0;
        let mut spoke_until: Option<Instant> = None;
        while let Some((pcm, heard_at)) = voice_rx.recv().await {
            // O relógio RTP anda também durante o silêncio entre frases. Sem
            // isto a frase seguinte chegava com o carimbo do fim da anterior, e
            // o jitter buffer lia os segundos calados como atraso da rede.
            if let Some(end) = spoke_until {
                let silent = (end.elapsed().as_millis() / 20) as u32;
                ts = ts.wrapping_add(silent.wrapping_mul(AMOSTRAS_POR_QUADRO as u32));
            }
            let mut first = true;
            let mut clock = tokio::time::interval(Duration::from_millis(20));
            clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            for q in quadros(&pcm) {
                clock.tick().await; // decisão 3: o ritmo é o do áudio
                let pcm_f: Vec<f32> = q.iter().map(|&s| s as f32 / 32768.0).collect();
                let mut out = vec![0u8; 1500];
                let Ok(n) = enc.encode(&pcm_f, AMOSTRAS_POR_QUADRO, &mut out) else {
                    report(TrackState::Stalled, None);
                    break;
                };
                out.truncate(n);
                let packet = webrtc::rtp::packet::Packet {
                    header: Header {
                        version: 2,
                        // O começo de um período de fala — é o que diz ao
                        // ouvinte que isto é uma elocução nova e não a
                        // continuação da anterior.
                        marker: first,
                        payload_type: OPUS_PT,
                        sequence_number: seq,
                        timestamp: ts,
                        ssrc,
                        ..Default::default()
                    },
                    payload: bytes::Bytes::from(out),
                };
                seq = seq.wrapping_add(1);
                ts = ts.wrapping_add(AMOSTRAS_POR_QUADRO as u32);
                if rtp.send(BridgePacket { packet, level: 40 }).await.is_err() {
                    return; // a pista saiu da sala
                }
                if first {
                    first = false;
                    let delay = heard_at.elapsed().as_millis() as u64;
                    report(TrackState::Live, Some(delay));
                }
            }
            spoke_until = Some(Instant::now());
        }
    });

    Pista {
        tx,
        status,
        tasks: [preparing.abort_handle(), speaking.abort_handle()],
    }
}

/// Frase → tradução → voz, com uma vaga de inferência na mão.
///
/// A vaga é repartida por inquilino (`fair_slots`): uma organização com muitas
/// salas dobradas não deixa as outras à espera do modelo, que é um só.
async fn prepare(
    state: Arc<AppState>,
    tenant: Uuid,
    lang: String,
    text: String,
) -> Option<Vec<i16>> {
    let Ok(Ok(_slot)) = tokio::time::timeout(SLOT_WAIT, state.dub_slots.acquire(tenant)).await
    else {
        tracing::warn!(%tenant, %lang, "dobragem: sem vaga de inferência a tempo");
        return None;
    };
    let translated = crate::ai::translate(&state, &text, rules::base_language(&lang)).await?;
    sintetiza(&state, &translated, &lang).await
}

/// Um identificador estável para o publicador sintético de uma língua numa
/// sala. Estável de propósito: uma reentrada não cria um segundo publicador
/// para a mesma língua.
///
/// Derivado com o `sha2` que o repositório já usa, e **marcado como versão 8**
/// — «personalizado», na RFC 9562. Um v5 exigiria ligar mais uma funcionalidade
/// do crate (e o SHA-1 que vem com ela); dizer que é v5 sem o ser seria pior do
/// que ambas as coisas.
pub fn dub_id(room_id: Uuid, lang: &str) -> Uuid {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(room_id.as_bytes());
    h.update(b"/dub/");
    h.update(lang.as_bytes());
    let d = h.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&d[..16]);
    b[6] = (b[6] & 0x0f) | 0x80; // versão 8
    b[8] = (b[8] & 0x3f) | 0x80; // variante RFC
    Uuid::from_bytes(b)
}

/// As línguas activas de cada sala, e a ponta por onde se lhes dão frases.
///
/// Vive aqui e não no SFU porque é estado de PRODUTO (que línguas a sala
/// oferece), não de media. O SFU sabe encaminhar uma pista; quem decide que
/// ela existe é isto.
#[derive(Default)]
pub struct Registo {
    salas: dashmap::DashMap<Uuid, std::collections::HashMap<String, Pista>>,
    /// Ligar é verificar o tecto e SÓ DEPOIS publicar, com um `await` no meio:
    /// sem isto, dois pedidos ao mesmo tempo passavam ambos na verificação.
    turning_on: tokio::sync::Mutex<()>,
}

impl Registo {
    /// Liga uma língua numa sala. Recusa pelas regras do domínio — incluindo o
    /// tecto de [`rules::MAX_LINGUAS`].
    async fn turn_on(
        &self,
        state: &Arc<AppState>,
        room_id: Uuid,
        tenant: Uuid,
        lang: &str,
    ) -> Result<(), DomainError> {
        let _guard = self.turning_on.lock().await;
        rules::pode_acrescentar(&self.activas(room_id), lang)?;
        let id = dub_id(room_id, lang);
        // O SSRC vem do mesmo sítio que o id: estável por (sala, língua), para
        // uma reentrada não parecer uma fonte nova ao ouvinte.
        let ssrc = u32::from_be_bytes(id.as_bytes()[0..4].try_into().unwrap_or([0; 4]));
        let rtp = state.sfu.publish_dub_audio(room_id, id, lang).await;
        let pista = {
            let (st, l) = (state.clone(), lang.to_string());
            let changed = state.clone();
            start_track(
                lang.to_string(),
                rtp,
                ssrc,
                move |text| prepare(st.clone(), tenant, l.clone(), text),
                move || announce(&changed, room_id),
            )
        };
        self.salas
            .entry(room_id)
            .or_default()
            .insert(lang.into(), pista);
        tracing::info!(%room_id, %lang, "dobragem: língua ligada");
        Ok(())
    }

    /// Desliga uma língua e **liberta a vaga de imediato** — o tecto é de
    /// línguas activas, não de línguas já pedidas (ADR-0030).
    fn turn_off(&self, room_id: Uuid, lang: &str) {
        let empty = match self.salas.get_mut(&room_id) {
            Some(mut m) => {
                if m.remove(lang).is_some() {
                    tracing::info!(%room_id, %lang, "dobragem: língua desligada");
                }
                m.is_empty()
            }
            None => false,
        };
        if empty {
            self.salas.remove_if(&room_id, |_, m| m.is_empty());
        }
    }

    /// As línguas ligadas numa sala, com o estado de cada uma.
    pub fn tracks(&self, room_id: Uuid) -> Vec<DubTrack> {
        let mut v: Vec<DubTrack> = self
            .salas
            .get(&room_id)
            .map(|m| {
                m.iter()
                    .map(|(lang, p)| {
                        let (state, delay_ms) = *p.status.lock().unwrap_or_else(|e| e.into_inner());
                        DubTrack {
                            lang: lang.clone(),
                            state,
                            delay_ms,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        v.sort_by(|a, b| a.lang.cmp(&b.lang));
        v
    }

    fn activas(&self, room_id: Uuid) -> Vec<String> {
        self.tracks(room_id).into_iter().map(|t| t.lang).collect()
    }

    /// A sala esvaziou: todas as pistas saem, e com elas a inferência.
    pub fn close(&self, room_id: Uuid) {
        self.salas.remove(&room_id);
    }

    /// Uma frase final, dita em `spoken`, para as línguas ligadas na sala.
    ///
    /// A tradução é por LÍNGUA e não por ouvinte — é a §2 do ADR aplicada ao
    /// texto: três línguas são três pedidos ao LLM, não um por pessoa. Não
    /// bloqueia: só enfileira.
    pub fn say(&self, room_id: Uuid, text: &str, spoken: Option<&str>) {
        let Some(m) = self.salas.get(&room_id) else {
            return;
        };
        for (_, pista) in m
            .iter()
            .filter(|(lang, _)| rules::needs_dubbing(spoken, lang))
        {
            let _ = pista.tx.send(Phrase {
                text: text.to_string(),
                heard_at: Instant::now(),
            });
        }
    }
}

// ---------- O que a sala pede e vê ----------

/// As línguas que ESTA instalação sabe dobrar agora. Vazio sem `TTS_URL` ou sem
/// `OLLAMA_URL`: sem voz ou sem tradução não se oferece a língua, em vez de a
/// oferecer e calar.
fn available(state: &AppState) -> Vec<String> {
    if state.config.tts_url.is_none() || state.config.ollama_url.is_none() {
        return Vec::new();
    }
    rules::CATALOGO
        .iter()
        .map(|v| v.lingua.to_string())
        .collect()
}

/// O estado da dobragem numa sala, pronto a enviar.
pub fn snapshot(state: &AppState, room_id: Uuid, error: Option<&str>) -> ServerMsg {
    ServerMsg::DubLanguages {
        tracks: state.dub.tracks(room_id),
        available: available(state),
        error: error.map(str::to_string),
    }
}

/// Há alguma coisa a dizer a quem entra? Uma instalação sem dobragem não envia
/// nada — o silêncio é o caso normal.
pub fn offered(state: &AppState) -> bool {
    !available(state).is_empty()
}

fn announce(state: &AppState, room_id: Uuid) {
    state
        .hub
        .broadcast_all(room_id, snapshot(state, room_id, None));
}

/// O anfitrião liga ou desliga uma língua na sala.
///
/// Quem chama já verificou que é o anfitrião. O estado novo vai a toda a gente;
/// uma RECUSA vai só a quem pediu, com o código — ligar e nunca se ouvir é a
/// avaria que o ADR nomeia como a pior desta frente.
pub async fn set_language(
    state: &Arc<AppState>,
    room_id: Uuid,
    peer_id: Uuid,
    user_id: Uuid,
    lang: &str,
    on: bool,
) {
    if !on {
        state.dub.turn_off(room_id, lang);
        state.sfu.end_dub(room_id, lang).await;
        announce(state, room_id);
        return;
    }
    if let Err(e) = turn_on_checked(state, room_id, user_id, lang).await {
        tracing::info!(%room_id, %lang, code = e.code(), "dobragem: recusada");
        state
            .hub
            .send_to(room_id, peer_id, snapshot(state, room_id, Some(e.code())));
        return;
    }
    announce(state, room_id);
    // AQUECER o modelo antes da primeira frase: medido a 2026-10-14, a primeira
    // tradução com o modelo FRIO levou 19 segundos, contra 0,48 s de mediana
    // depois. Despachado: ligar a língua não espera pelo modelo.
    let (state, lang) = (state.clone(), lang.to_string());
    tokio::spawn(async move {
        let _ = crate::ai::translate(&state, "ok", rules::base_language(&lang)).await;
    });
}

async fn turn_on_checked(
    state: &Arc<AppState>,
    room_id: Uuid,
    user_id: Uuid,
    lang: &str,
) -> Result<(), ApiError> {
    if !offered(state) {
        return Err(DomainError::precondition(
            "dubbing.unavailable",
            "esta instalação não tem dobragem (TTS_URL e OLLAMA_URL)",
        )
        .into());
    }
    let room = crate::rooms::room_by_id(&state.db, room_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    if room.e2ee {
        // A voz nasce no servidor, que não tem a chave: a pista iria em claro
        // e o cliente, fail-closed, deitava-a fora. Recusa-se antes.
        return Err(DomainError::precondition(
            "dubbing.e2ee",
            "uma sala cifrada ponta a ponta não se dobra no servidor",
        )
        .into());
    }
    // Quem paga é a organização da sala. Uma conta particular não tem
    // organização: o `resolve_tenant` devolve o próprio dono, e aí a sala é
    // dele e não há papel que consultar.
    let tenant = match state.hub.room_tenant(room_id) {
        Some(t) => t,
        None => crate::signaling::resolve_tenant(state, room_id)
            .await
            .ok_or(ApiError::NotFound)?,
    };
    if tenant != user_id {
        crate::org::require_capability(
            state,
            tenant,
            user_id,
            Capability::StudioGenerateCaptions,
            ResourceScope::Organization,
        )
        .await?;
    }
    state.dub.turn_on(state, room_id, tenant, lang).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sobra_de_amostras_nao_se_perde() {
        // 4,13 s a 48 kHz = 198 391 amostras: 206 quadros inteiros e 631 de
        // sobra. A sobra é a última sílaba — cortá-la ouve-se.
        let pcm: Vec<i16> = (0..198_391).map(|i| (i % 100) as i16).collect();
        let q = quadros(&pcm);
        assert_eq!(q.len(), 207, "206 inteiros + 1 com a sobra");
        assert!(q.iter().all(|f| f.len() == AMOSTRAS_POR_QUADRO));
        // A sobra está lá, e o resto do último quadro é silêncio.
        assert_eq!(q[206][630], pcm[198_390]);
        assert_eq!(q[206][631], 0);
    }

    #[test]
    fn um_quadro_exacto_nao_ganha_um_quadro_de_silencio() {
        let pcm: Vec<i16> = vec![7; AMOSTRAS_POR_QUADRO * 3];
        assert_eq!(quadros(&pcm).len(), 3);
    }

    #[test]
    fn o_wav_le_se_pelo_cabecalho_e_nao_por_um_salto_fixo() {
        // Um WAV com um bloco LIST antes do `data` — saltar 44 bytes daria
        // ruído branco.
        let amostras: Vec<i16> = vec![-5, 0, 5, 10];
        let dados: Vec<u8> = amostras.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&0u32.to_le_bytes());
        w.extend_from_slice(b"WAVE");
        w.extend_from_slice(b"fmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&[0u8; 16]);
        w.extend_from_slice(b"LIST");
        w.extend_from_slice(&4u32.to_le_bytes());
        w.extend_from_slice(b"INFO");
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(dados.len() as u32).to_le_bytes());
        w.extend_from_slice(&dados);
        assert_eq!(pcm_de_wav(&w), Some(amostras));
    }

    #[test]
    fn o_que_nao_e_wav_nao_passa_por_audio() {
        assert_eq!(pcm_de_wav(b"nao-e-um-webm"), None);
        assert_eq!(pcm_de_wav(b""), None);
        assert_eq!(pcm_de_wav(b"RIFF____WAVE"), None, "WAVE sem bloco data");
    }

    #[test]
    fn o_publicador_de_uma_lingua_e_estavel_e_distinto_por_lingua() {
        let sala = Uuid::new_v4();
        assert_eq!(dub_id(sala, "en-US"), dub_id(sala, "en-US"));
        assert_ne!(dub_id(sala, "en-US"), dub_id(sala, "fr-FR"));
        assert_ne!(dub_id(sala, "en-US"), dub_id(Uuid::new_v4(), "en-US"));
    }

    /// 40 ms de som: dois quadros, para o teste não esperar por uma frase.
    fn short_voice() -> Vec<i16> {
        vec![1000; AMOSTRAS_POR_QUADRO * 2]
    }

    // Sem `Debug` em `Phrase` de propósito: é texto de uma reunião, e um
    // `{:?}` distraído punha-o no log.
    fn speak(p: &Pista, text: &str) {
        let sent = p.tx.send(Phrase {
            text: text.into(),
            heard_at: Instant::now(),
        });
        assert!(sent.is_ok(), "a pista já não ouve");
    }

    async fn until(what: &str, mut ok: impl FnMut() -> bool) {
        for _ in 0..500 {
            if ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("não aconteceu a tempo: {what}");
    }

    fn state_of(p: &Pista) -> TrackState {
        p.status.lock().unwrap().0
    }

    #[tokio::test]
    async fn uma_frase_dita_poe_a_pista_ao_vivo_com_o_atraso_medido() {
        let (rtp, mut out) = mpsc::channel(64);
        let p = start_track(
            "pt-PT".into(),
            rtp,
            7,
            |_| async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Some(short_voice())
            },
            || {},
        );
        assert_eq!(state_of(&p), TrackState::Waiting);
        speak(&p, "bonjour");
        let first = out.recv().await.unwrap();
        assert!(first.packet.header.marker, "começo de fala");
        assert!(!out.recv().await.unwrap().packet.header.marker);
        until("ao vivo", || state_of(&p) == TrackState::Live).await;
        let delay = p.status.lock().unwrap().1.unwrap();
        assert!(delay >= 50, "o atraso inclui a preparação: {delay} ms");
    }

    #[tokio::test]
    async fn o_relogio_rtp_anda_durante_o_silencio_entre_frases() {
        let (rtp, mut out) = mpsc::channel(64);
        let p = start_track(
            "pt-PT".into(),
            rtp,
            7,
            |_| async { Some(short_voice()) },
            || {},
        );
        speak(&p, "um");
        out.recv().await.unwrap();
        let last = out.recv().await.unwrap().packet.header;
        tokio::time::sleep(Duration::from_millis(300)).await;
        speak(&p, "dois");
        let next = out.recv().await.unwrap().packet.header;
        assert_eq!(next.sequence_number, last.sequence_number + 1);
        let silent_ms = (next.timestamp - last.timestamp) / 48;
        assert!(silent_ms >= 260, "só andou {silent_ms} ms");
    }

    #[tokio::test]
    async fn uma_falha_diz_se_e_a_frase_seguinte_recupera() {
        let (rtp, mut out) = mpsc::channel(64);
        let changes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = changes.clone();
        let p = start_track(
            "pt-PT".into(),
            rtp,
            7,
            |t| async move { (t != "falha").then(short_voice) },
            move || {
                seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
        );
        speak(&p, "falha");
        until("parada", || state_of(&p) == TrackState::Stalled).await;
        assert!(out.try_recv().is_err(), "nada se diz de uma frase falhada");
        speak(&p, "ok");
        until("ao vivo", || state_of(&p) == TrackState::Live).await;
        assert_eq!(changes.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    /// A ordem mantém-se e, com a fila cheia, cai a frase MAIS VELHA.
    #[tokio::test]
    async fn com_a_fila_cheia_cai_a_mais_velha_e_a_ordem_mantem_se() {
        let (rtp, _out) = mpsc::channel(64);
        let said = Arc::new(Mutex::new(Vec::<String>::new()));
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let (s, g) = (said.clone(), gate.clone());
        let p = start_track(
            "pt-PT".into(),
            rtp,
            7,
            move |t| {
                let (s, g) = (s.clone(), g.clone());
                async move {
                    s.lock().unwrap().push(t);
                    g.acquire().await.unwrap().forget();
                    None
                }
            },
            || {},
        );
        speak(&p, "1");
        until("a primeira em preparação", || {
            said.lock().unwrap().len() == 1
        })
        .await;
        for t in ["2", "3", "4"] {
            speak(&p, t);
        }
        gate.add_permits(10);
        until("as que restam", || said.lock().unwrap().len() == 3).await;
        assert_eq!(*said.lock().unwrap(), ["1", "3", "4"]);
    }

    #[tokio::test]
    async fn largar_a_pista_fecha_a_fila_do_sfu_mesmo_a_meio_de_uma_frase() {
        let (rtp, mut out) = mpsc::channel(64);
        let p = start_track(
            "pt-PT".into(),
            rtp,
            7,
            |_| async { Some(vec![1; TAXA as usize * 30]) },
            || {},
        );
        speak(&p, "longa");
        out.recv().await.unwrap();
        drop(p);
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while out.recv().await.is_some() {}
        })
        .await;
        assert!(
            closed.is_ok(),
            "a frase de 30 s continuou depois de desligar"
        );
    }

    /// O outro defeito que calava tudo: a tradução só conhece o código curto,
    /// e recebia a etiqueta com região.
    #[test]
    fn a_traducao_conhece_a_lingua_de_cada_voz() {
        for v in rules::CATALOGO {
            assert!(
                crate::ai::supports_target(rules::base_language(v.lingua)),
                "{} não tem tradução",
                v.lingua
            );
        }
    }
}
