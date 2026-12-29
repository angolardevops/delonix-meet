use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Query, State,
    },
    response::Response,
};
use dashmap::DashMap;
use futures_util::{stream::SplitStream, SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    sync::Arc,
};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::{auth::verify_jwt, error::ApiError, AppState};

// ---------- Protocol ----------

/// O que a pessoa escolheu ao ser avisada de que está também ao telefone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKeep {
    /// Continuar só no browser: o telefone desliga (ou, se não houver como, fica sem som).
    Meet,
    /// Continuar nos dois (a pessoa assume o eco).
    Both,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ClientMsg {
    Offer {
        to: Uuid,
        sdp: String,
    },
    Answer {
        to: Uuid,
        sdp: String,
    },
    Ice {
        to: Uuid,
        candidate: serde_json::Value,
    },
    Chat {
        text: String,
        /// Fio: a mensagem a que esta responde. Tem de ser uma mensagem
        /// RECENTE desta sala (ver `CHAT_RECENT_CAP`); outra coisa é recusada.
        #[serde(default)]
        reply_to: Option<Uuid>,
        /// Identificador escolhido pelo CLIENTE, só para correlacionar a
        /// confirmação `chat-sent` com a mensagem que ele próprio desenhou.
        /// Um cliente antigo não o manda e não recebe confirmação nenhuma.
        #[serde(default)]
        client_id: Option<String>,
        /// Conversa directa: o `peer_id` de quem a recebe (tem de estar na
        /// sala). A mensagem vai SÓ a essa pessoa (e o remetente recebe a
        /// confirmação); ninguém mais a vê, nem o anfitrião, nem no histórico.
        #[serde(default)]
        to: Option<Uuid>,
    },
    /// Liga/desliga uma reacção (emoji) de ESTA conta a uma mensagem de chat.
    ChatReact {
        id: Uuid,
        emoji: String,
    },
    Reaction {
        emoji: String,
    },
    Hand {
        raised: bool,
    },
    /// Que língua de DOBRAGEM este cliente quer ouvir (`None` = só o original).
    ///
    /// É por ouvinte, não por sala: na mesma sala uma pessoa ouve o inglês,
    /// outra o francês e a maioria não ouve dobragem nenhuma. Quem escolhe uma
    /// língua baixa o original no seu lado — por isso o servidor nunca
    /// substitui uma frase por outra coisa quando a tradução falha (ADR-0030).
    DubListen {
        lang: Option<String>,
    },
    /// O ANFITRIÃO liga ou desliga uma língua na sala.
    ///
    /// Distinta da `DubListen` de propósito: ligar uma língua gasta inferência
    /// da organização (uma cadeia ASR→LLM→TTS), e é por isso uma decisão da
    /// sessão — como a gravação. Escolher ouvi-la não gasta nada.
    DubLanguage {
        lang: String,
        on: bool,
    },
    /// De que participantes este cliente quer receber VÍDEO (a página da
    /// grelha visível). O SFU deixa de enviar o resto — ver
    /// `SfuState::set_video_interest`. Áudio nunca depende disto.
    VideoInterest {
        peers: Vec<Uuid>,
        /// Camada DESEJADA por publicador (`"q"` | `"h"` | `"f"`), decidida no
        /// cliente — é lá que se sabe o tamanho a que o tile está desenhado, se
        /// a aba está em segundo plano, se a máquina está travada por CPU, a
        /// bateria e a poupança de dados. Ver `web/src/layerPolicy.ts`.
        ///
        /// Ausente (cliente antigo) => o servidor decide como sempre decidiu,
        /// pelo tamanho da sala. É uma SUGESTÃO: a perda medida por RTCP corta
        /// por cima dela, e o servidor limita quantas camadas altas um
        /// subscritor pode segurar.
        #[serde(default)]
        quality: Option<std::collections::HashMap<Uuid, String>>,
    },
    /// Estado local de câmara/microfone — os outros mostram avatar/ícone
    /// em vez de vídeo preto ou indicador de som errado.
    Media {
        cam: bool,
        mic: bool,
    },
    Recording {
        active: bool,
    },
    Transcript {
        text: String,
        /// O motor que produziu a frase (`web/src/legendasPref.ts`:
        /// `servidor` | `wasm` | `webspeech`). Ausente num cliente antigo.
        ///
        /// Serve UMA coisa: uma organização que proíba o motor de voz do
        /// browser (`organizations.allow_web_speech = false`) recusa a frase
        /// aqui, em vez de confiar que o browser cumpriu a política.
        ///
        /// LIMITE HONESTO, e não o escondas: um cliente hostil pode mentir
        /// neste campo, e nada no servidor o detecta — o áudio já foi à
        /// Google antes de a frase chegar. O que isto fecha é o caminho
        /// honesto (o nosso cliente, que não mente) e o que dá é a MEDIDA
        /// (`caption_engine_refused_total`). Uma organização que precise de
        /// garantia tem de impedir o acesso do browser à Google na rede; o
        /// produto não pode prometer o que não controla.
        #[serde(default)]
        engine: Option<String>,
        /// A língua em que se falou (BCP-47). Ausente num cliente antigo.
        #[serde(default)]
        lang: Option<String>,
    },
    /// Legenda ao vivo (parcial) — enquanto a pessoa ainda fala. Difundida a
    /// todos e substituída pela `Transcript` final; NUNCA persiste na ata.
    TranscriptInterim {
        text: String,
        /// Ver `Transcript::engine`.
        #[serde(default)]
        engine: Option<String>,
    },
    /// Anfitrião liga/desliga a transcrição PARTILHADA (Nota AI). Ao ligar,
    /// todos os clientes transcrevem o PRÓPRIO microfone e difundem as frases —
    /// capta todos os oradores, não só o mic de quem iniciou.
    TranscriptionToggle {
        on: bool,
    },
    // Só o anfitrião:
    Admit {
        to: Uuid,
    },
    Deny {
        to: Uuid,
    },
    /// Silencia TODA a gente menos quem manda (R92). É o controlo mais usado
    /// numa reunião com mais de meia dúzia de pessoas, e o único que o
    /// `ForceMute` um-a-um não substitui: numa sala de trinta, silenciar à mão
    /// é trinta cliques enquanto alguém deixa a obra a tocar em fundo.
    MuteAll {
        /// Se `false`, quem é silenciado NÃO se pode voltar a ligar sozinho —
        /// o par do «mute all and don't allow unmute». Sem isto, silenciar
        /// todos numa aula dura até a primeira pessoa carregar no botão.
        allow_unmute: bool,
    },
    /// Desliga a câmara de alguém. Par do `ForceMute` para vídeo.
    ForceCam {
        to: Uuid,
    },
    /// O Estúdio pôs/tirou este par do palco (câmara-telemóvel companion) —
    /// ver studio::SourcesPanel e a página do telemóvel. Anfitrião-only,
    /// dirigido só ao par: não é estado da sala, é um aviso "estás no ar".
    Tally {
        to: Uuid,
        live: bool,
    },
    /// Liga/desliga o chat para quem não é anfitrião.
    ChatToggle {
        on: bool,
    },
    /// Passa o papel de anfitrião a outra pessoa. Existe porque um anfitrião
    /// que precise de sair deixava a reunião sem ninguém a poder admitir,
    /// silenciar ou fechar.
    TransferHost {
        to: Uuid,
    },
    ForceMute {
        to: Uuid,
    },
    /// O anfitrião promove (ou revoga) um participante a co-anfitrião de
    /// ADMISSÕES: passa a ver a sala de espera e a admitir/recusar. Persiste em
    /// `room_admitters`, para quem cair e voltar recuperar o papel. Antes desta
    /// variante o web enviava a mensagem e o servidor recusava-a na
    /// desserialização («invalid message») — a funcionalidade estava a meio.
    PromoteAdmit {
        to: Uuid,
        allowed: bool,
    },
    Kick {
        to: Uuid,
    },
    /// A resposta de quem está na sala pelo browser E por um telefone (a mesma
    /// pessoa): ficar só aqui, ou nos dois. «Só no telefone» é o cliente a sair da
    /// sala: não precisa do servidor.
    DeviceChoice {
        phone_id: Uuid,
        keep: DeviceKeep,
    },
    // Controlos do anfitrião sobre a sala (em runtime):
    RoomLock {
        locked: bool,
    },
    HostShareOnly {
        on: bool,
    },
    // Ferramentas de reunião: sondagens, Q&A e temporizador.
    PollCreate {
        question: String,
        options: Vec<String>,
        /// Quiz: índice da resposta certa (opcional).
        #[serde(default)]
        correct_option: Option<usize>,
        /// Quiz com tempo: duração da votação em segundos (opcional).
        #[serde(default)]
        duration_secs: Option<u64>,
    },
    PollVote {
        poll: Uuid,
        option: usize,
    },
    PollClose {
        poll: Uuid,
    },
    QaAsk {
        text: String,
    },
    QaUpvote {
        id: Uuid,
    },
    QaAnswered {
        id: Uuid,
    },
    TimerSet {
        minutes: u32,
    },
    TimerClear,
    // Quadro branco colaborativo: traços com coordenadas normalizadas 0..1.
    WbStroke {
        stroke: WbStrokeData,
    },
    WbClear,
    /// Fecha o quadro branco em TODOS os participantes (não só localmente).
    WbClose,
    /// Gravação no servidor (só anfitrião, só salas SFU). Em salas E2EE o
    /// anfitrião cede a chave (base64) só para a duração da gravação.
    ServerRecord {
        active: bool,
        #[serde(default)]
        e2ee_key: Option<Secret>,
        /// O anfitrião confirmou o início. Só é exigido a quem tem «avisar
        /// antes de gravar» nas preferências de entrada; sem a preferência, o
        /// pedido antigo (sem este campo) grava como sempre.
        #[serde(default)]
        confirmed: bool,
    },
    /// Anuncia partilha de ecrã: a próxima track de vídeo sem rid é o ecrã.
    ScreenShare {
        on: bool,
    },
    BreakoutsCreate {
        count: u32,
        #[serde(default)]
        minutes: Option<u32>,
        /// `auto` (por omissão: distribui à vez) ou `manual` (cria as salas
        /// vazias; o anfitrião move as pessoas com `breakout-move-user`).
        #[serde(default)]
        assign: Option<String>,
    },
    BreakoutRename {
        code: String,
        label: String,
    },
    BreakoutAdd,
    /// Move um participante (identificado pelo username) para o grupo `code`
    /// — ou de volta à principal se `code` for o da sala-mãe.
    BreakoutMoveUser {
        name: String,
        code: String,
    },
    BreakoutsClose,
    Leave,
    // SFU mode: SDP/ICE exchanged with the server itself, not another peer.
    // ---- Estúdio de TV (ADR-0014 §2.2) ----
    /// Operador: fixa PROGRAMA e PRÉ. Só o anfitrião actual da sala do estúdio.
    StudioTally {
        #[serde(default)]
        program: Vec<Uuid>,
        #[serde(default)]
        preview: Vec<Uuid>,
    },
    /// Operador: um comando para a app de UMA fonte.
    StudioCommand {
        source_id: Uuid,
        command_id: String,
        command: delonix_meet_domain::studio::command::SourceCommand,
    },
    /// Telefone (fonte): o seu estado. O `source_id` vem do token, nunca daqui.
    StudioSourceStatus {
        status: delonix_meet_domain::studio::command::SourceStatus,
    },
    /// Telefone (fonte): resultado de um comando.
    StudioCommandResult {
        command_id: String,
        ok: bool,
        #[serde(default)]
        error: Option<String>,
    },
    SfuOffer {
        sdp: String,
    },
    SfuAnswer {
        sdp: String,
    },
    SfuIce {
        candidate: serde_json::Value,
    },
    RemoteControl {
        to: Uuid,
        action: String,
        payload: serde_json::Value,
    },
    /// Anfitrião autoriza/revoga a partilha de ecrã de um participante.
    ShareGrant {
        to: Uuid,
        allowed: bool,
    },
    /// Não-anfitrião pede ao anfitrião autorização para partilhar o ecrã.
    ShareRequest,
    /// Apresentador (ou anfitrião) abre o quadro branco em todos.
    WbOpen,

    // ---------- frontend/b1-sala ----------
    /// Só anfitrião: muda o papel de outro participante. `host` não se dá por
    /// aqui — isso é o `TransferHost`, que troca os dois de forma atómica.
    SetRole {
        to: Uuid,
        role: Role,
    },
    /// Só anfitrião: destaca um participante para TODA a sala (`None` limpa).
    Spotlight {
        #[serde(default)]
        peer: Option<Uuid>,
    },
    /// Anfitrião ou co-anfitrião: admite toda a gente que está à espera.
    AdmitAll,
    /// Só anfitrião: liga/desliga a sala de espera durante a reunião.
    WaitingRoom {
        on: bool,
    },
    /// Só anfitrião: esconde (ou volta a mostrar) uma pergunta do Q&A.
    QaHide {
        id: Uuid,
        #[serde(default = "verdadeiro")]
        hidden: bool,
    },
    /// Só anfitrião: destaca uma pergunta (`None` limpa o destaque).
    QaSpotlight {
        #[serde(default)]
        id: Option<Uuid>,
    },
    /// Apaga um objecto do quadro (autor ou anfitrião).
    WbErase {
        id: Uuid,
    },
    /// Move um objecto do quadro (autor ou anfitrião). Deslocamento em
    /// coordenadas normalizadas.
    WbTransform {
        id: Uuid,
        dx: f32,
        dy: f32,
    },
    /// Muda o texto de uma nota/caixa de texto (autor ou anfitrião).
    WbUpdate {
        id: Uuid,
        text: String,
    },
    /// Cursor/laser efémero — descartável e com travão por emissor.
    WbCursor {
        x: f32,
        y: f32,
        #[serde(default)]
        laser: bool,
        #[serde(default)]
        input: Option<String>,
    },
    /// Acrescenta uma página ao quadro (quem pode escrever).
    WbAddPage,
    /// Muda a página que TODA a sala vê (anfitrião ou apresentador).
    WbPage {
        page: u16,
    },
    /// Só anfitrião: restringe a escrita no quadro a quem tiver autorização.
    WbLock {
        on: bool,
    },
    /// Só anfitrião: autoriza/revoga a escrita de um participante no quadro.
    WbGrant {
        to: Uuid,
        allowed: bool,
    },
    /// Só anfitrião: mensagem para a sala principal e TODAS as salas de grupo.
    BreakoutsBroadcast {
        text: String,
    },
}

/// Papel de um participante na sala.
///
/// Só `host` e `cohost` têm efeito de autorização no servidor: o anfitrião
/// tem todos os controlos, o co-anfitrião admite e recusa da sala de espera
/// (é o mesmo estatuto que o `room_admitters` persiste). `speaker` e
/// `broadcast` são papéis de APRESENTAÇÃO (quem está no palco, quem vai para a
/// emissão) — o servidor guarda-os e difunde-os, não os usa para autorizar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Host,
    Cohost,
    Speaker,
    Broadcast,
    #[default]
    Attendee,
}

/// Como é que esta pessoa chegou à sala. Derivado no SERVIDOR (token de sala),
/// nunca declarado pelo cliente.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// Conta gerida por um fornecedor de identidade (OIDC ou Odoo).
    Sso,
    /// Conta local, autenticada por palavra-passe.
    Password,
    /// Sem pertença à organização do dono nem convite: entrou pelo link.
    Guest,
    /// Telefone (ponte PSTN).
    Pstn,
    /// Bot autorizado por chave de API.
    Bot,
}

/// Um destino de emissão tal como a SALA o vê: nome e estado. Nunca leva URL
/// nem chave — isso fica no módulo de emissão.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveDestination {
    pub label: String,
    /// `connecting` | `live` | `error` | `stopped` (texto livre curto; o
    /// módulo de emissão é a fonte).
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kbps: Option<u32>,
}

/// Estado AO VIVO da sala.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct LiveInfo {
    pub on: bool,
    #[serde(default)]
    pub destinations: Vec<LiveDestination>,
    /// Epoch ms de quando a sala entrou no ar.
    #[serde(default)]
    pub since: Option<i64>,
}

/// Serializa um `Secret` **de propósito**. Existe uma única chamada — o campo
/// `reconnect` do `Joined` — e é para ela que este nome é assim tão explícito:
/// quem acrescentar a segunda tem de escrever o nome outra vez e reparar no que
/// está a fazer.
fn serializa_segredo_deliberadamente<S>(v: &Option<Secret>, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match v {
        Some(sec) => s.serialize_str(sec.expose()),
        None => s.serialize_none(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ServerMsg {
    /// A DOBRAGEM desta sala: o que está ligado e como está, e o que se pode
    /// ligar. Vai a quem entra e a toda a gente quando muda; uma recusa vai só
    /// a quem pediu, com o código (`dubbing.too_many_languages`,
    /// `dubbing.no_voice`…) que o cliente traduz.
    DubLanguages {
        tracks: Vec<crate::dubbing::DubTrack>,
        /// As línguas com voz nesta instalação. Vazio = não há dobragem.
        available: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Joined {
        peer_id: Uuid,
        peers: Vec<PeerInfo>,
        /// Segredo para reclamar este lugar se o socket cair (R91). Vai
        /// SÓ para quem entrou, na sua própria mensagem de entrada — nunca
        /// num `PeerJoined`, que toda a sala recebe.
        ///
        /// O `Secret` NÃO implementa `Serialize` de propósito: é o que impede
        /// um segredo de escorregar para uma mensagem por acidente. Aqui a
        /// saída é deliberada e está isolada num serializador só deste campo,
        /// para o `Debug` redigido (R43) continuar a valer em todo o resto.
        #[serde(
            skip_serializing_if = "Option::is_none",
            serialize_with = "serializa_segredo_deliberadamente"
        )]
        reconnect: Option<Secret>,
        /// Esta mesma CONTA já estava na sala noutro dispositivo (R114).
        ///
        /// É o «companion mode» do Meet: entrar pelo portátil e pelo telemóvel
        /// ao mesmo tempo é útil — o telemóvel serve de comando e de câmara —
        /// mas os dois microfones no mesmo espaço físico fazem um ciclo de eco
        /// que estraga a reunião para toda a gente. Quem entra em segundo lugar
        /// entra SEM áudio, e é avisado de porquê.
        ///
        /// A decisão é do servidor porque só ele sabe quem já lá está: o
        /// cliente não tem como saber que a outra sessão é dele.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        companion: bool,
        /// Epoch ms de quando a sessão começou neste nó (primeira entrada na
        /// sala desde que ficou vazia). 0 = desconhecido (servidor antigo).
        #[serde(default)]
        started_at: i64,
    },
    PeerJoined {
        peer: PeerInfo,
    },
    /// A OUTRA sessão desta conta saiu da sala (R114).
    ///
    /// Vai só para quem tinha entrado como `companion`: sem isto, quem fechasse
    /// o portátil ficava com o telemóvel mudo e um aviso a falar de um
    /// dispositivo que já não está lá. Uma funcionalidade que se liga sozinha e
    /// não se desliga sozinha é meia funcionalidade.
    CompanionEnded,
    PeerLeft {
        peer_id: Uuid,
    },
    /// O socket deste participante caiu, mas o lugar dele está reservado
    /// (R91). É deliberadamente DIFERENTE de `PeerLeft`: o cliente mantém o
    /// retrato no sítio em vez de o remover e voltar a criar, e o anfitrião não
    /// vê uma saída seguida de um pedido novo de admissão.
    PeerReconnecting {
        peer_id: Uuid,
    },
    Offer {
        from: Uuid,
        sdp: String,
    },
    Answer {
        from: Uuid,
        sdp: String,
    },
    Ice {
        from: Uuid,
        candidate: serde_json::Value,
    },
    Chat {
        from: Uuid,
        username: String,
        text: String,
        /// Identificador da mensagem (é o da linha em `room_chat_messages`).
        #[serde(default)]
        id: Uuid,
        /// Epoch ms, carimbado no servidor.
        #[serde(default)]
        at: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<Uuid>,
        /// Conversa directa: `peer_id` e nome de quem a recebe. Ausente = pública.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_username: Option<String>,
    },
    /// Só para quem enviou: a mensagem `client_id` ficou com este `id`/`at`.
    ChatSent {
        client_id: String,
        id: Uuid,
        at: i64,
    },
    /// Contagem actual das reacções de uma mensagem de chat (estado completo,
    /// não diferença: quem a perder recebe a certa na seguinte).
    ChatReactions {
        id: Uuid,
        counts: std::collections::BTreeMap<String, u32>,
    },
    Reaction {
        from: Uuid,
        username: String,
        emoji: String,
    },
    Hand {
        from: Uuid,
        raised: bool,
    },
    Media {
        from: Uuid,
        cam: bool,
        mic: bool,
    },
    Recording {
        from: Uuid,
        username: String,
        active: bool,
    },
    Transcript {
        from: Uuid,
        username: String,
        text: String,
        /// A língua em que foi dita. É por ela que quem ouve a dobragem sabe
        /// que oradores baixar — e que não baixa quem já fala a sua língua.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lang: Option<String>,
    },
    /// Legenda ao vivo (parcial) de um orador — atualiza a legenda em tempo
    /// real; é substituída pela `Transcript` final.
    TranscriptInterim {
        from: Uuid,
        username: String,
        text: String,
    },
    /// Difusão: o anfitrião ligou/desligou a transcrição partilhada. Todos os
    /// clientes começam/param de transcrever o próprio microfone.
    Transcription {
        on: bool,
        by: String,
    },
    // Sala de espera:
    Waiting, // para o convidado: estás em espera
    WaitingJoin {
        peer: PeerInfo,
    },
    /// A quem foi promovido/revogado: passa (ou deixa) de poder admitir.
    AdmitRole {
        allowed: bool,
    },
    // para o anfitrião: alguém espera
    WaitingLeft {
        peer_id: Uuid,
    }, // para o anfitrião: desistiu
    Denied, // para o convidado: entrada recusada
    // Controlo do anfitrião:
    ForceMuted, // para o alvo: foste silenciado
    /// Para quem publicou: o SFU reteve a publicação (A-09). Num webinar, quem
    /// está fora de palco não chega a ninguém — e é dito, em vez de o deixar a
    /// mandar media para o vazio. `reason`: `stage.not_on_stage`.
    PublishRefused {
        reason: String,
    },
    /// Para o alvo: a câmara foi desligada por quem manda.
    ForceCamOff,
    /// Para o alvo: o Estúdio pôs/tirou-o do palco — a luz de tally.
    Tally {
        live: bool,
    },
    /// Para TODOS: silenciar geral. Cada cliente silencia-se a si próprio —
    /// o servidor não tem microfones. `allow_unmute` diz se o botão de voltar
    /// a ligar continua a funcionar.
    MutedAll {
        by: Uuid,
        allow_unmute: bool,
    },
    /// Mudança do papel de anfitrião, difundida a toda a sala: quem perde e
    /// quem ganha têm ambos de refazer a interface.
    HostChanged {
        from: Uuid,
        to: Uuid,
    },
    // ---- Estúdio de TV (ADR-0014 §2.2) ----
    /// Para os anfitriões: as fontes emparelhadas desta sala e o `peer_id` que
    /// liga cada uma às tracks do SFU.
    StudioSources {
        sources: Vec<crate::studio_realtime::SourceView>,
    },
    /// Para o telefone: o SEU tally.
    StudioTally {
        state: delonix_meet_domain::studio::tally::Tally,
    },
    /// Para o telefone: um comando já validado.
    StudioCommand {
        command_id: String,
        command: delonix_meet_domain::studio::command::SourceCommand,
    },
    /// Para os anfitriões: o estado de uma fonte.
    StudioSourceStatus {
        source_id: Uuid,
        status: delonix_meet_domain::studio::command::SourceStatus,
        /// Epoch ms.
        at: i64,
    },
    /// Para os anfitriões: o resultado de um comando.
    StudioCommandResult {
        source_id: Uuid,
        command_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Kicked, // para o alvo: foste removido
    /// Para o browser de quem está também ao telefone nesta sala: pergunta em que
    /// dispositivo continuar. `can_hangup`: o servidor consegue desligar a chamada
    /// (uma que a sala fez tocar); senão só a pode deixar sem som.
    DuplicateDevice {
        phone_id: Uuid,
        can_hangup: bool,
    },
    /// O que o servidor fez com a escolha: `hung_up` | `muted` | `both` | `gone`
    /// (a perna já não está cá, ou não é desta pessoa).
    DuplicateResolved {
        phone_id: Uuid,
        outcome: String,
    },
    /// A organização PERMITE o motor de voz do browser (a Web Speech do
    /// Chrome/Edge, que envia o áudio aos servidores da Google)?
    ///
    /// Só se envia quando a resposta é NÃO — como as `RoomSettings`, o
    /// silêncio é o caso normal e um cliente que nunca receba isto decide
    /// como sempre decidiu (e a sua própria ordem já não alcança a Google sem
    /// aceitação explícita).
    ///
    /// Vai à ENTRADA, antes de o microfone arrancar, e outra vez a quem tiver
    /// uma frase recusada (para mudar de motor sem recarregar a página).
    ///
    /// LIMITE, e não o escondas: a política é lida da base a cada entrada, por
    /// isso uma organização que a mude NO MEIO de uma reunião só alcança quem
    /// entrar depois. Para os que já estão na sala, o `recusa_motor` baseia-se
    /// na marca que a última entrada deixou — ela própria ainda `permitido`.
    /// Fechar isto exige propagar a mudança do `PATCH /api/orgs` às salas
    /// vivas de TODOS os nós (o `pubsub`), e é trabalho de outra sessão.
    CaptionPolicy {
        web_speech: bool,
    },
    /// Definições runtime da sala (lock, só-anfitrião-partilha).
    RoomSettings {
        locked: bool,
        host_share_only: bool,
        /// Chat aberto a quem não é anfitrião.
        #[serde(default = "verdadeiro")]
        chat_on: bool,
        /// Quem foi silenciado pode voltar a ligar-se sozinho.
        #[serde(default = "verdadeiro")]
        allow_unmute: bool,
        /// Sala de espera activa (valor de runtime, se o anfitrião o mudou).
        #[serde(default)]
        waiting_room: bool,
    },
    // Ferramentas: estado completo difundido a cada mudança.
    Polls {
        polls: Vec<PollView>,
    },
    Qa {
        questions: Vec<QaView>,
    },
    Timer {
        ends_at: Option<i64>,
    },
    ServerRecording {
        active: bool,
        by: String,
    },
    /// Só para o anfitrião que pediu: tem «avisar antes de gravar» ligado e o
    /// pedido não trazia `confirmed: true`. A gravação NÃO começou.
    RecordingConfirmationRequired,
    WbStroke {
        stroke: WbStrokeData,
    },
    WbClear,
    /// Fecha o quadro em todos os participantes.
    WbClose,
    /// Snapshot do quadro para quem entra a meio.
    WbState {
        strokes: Vec<WbStrokeData>,
    },
    /// Difusão fiável de quem está a apresentar (ecrã). Permite aos recetores
    /// definir/limpar a apresentação sem depender de eventos frágeis de track.
    Presenting {
        from: Uuid,
        on: bool,
    },
    // Breakout rooms:
    BreakoutMove {
        code: String,
        label: String,
        back: bool,
        ends_at: Option<i64>,
    },
    BreakoutsCreated {
        rooms: Vec<BreakoutInfo>,
        ends_at: Option<i64>,
    },
    Error {
        message: String,
    },
    SfuOffer {
        sdp: String,
    },
    SfuAnswer {
        sdp: String,
    },
    SfuIce {
        candidate: serde_json::Value,
    },
    RemoteControl {
        from: Uuid,
        action: String,
        payload: serde_json::Value,
    },
    /// Resposta do anfitrião a um pedido de partilha (ou grant direto).
    ShareGranted {
        allowed: bool,
    },
    /// Pedido de partilha de ecrã de um não-anfitrião (entregue aos anfitriões).
    ShareRequest {
        from: Uuid,
        username: String,
    },
    /// O apresentador abriu o quadro branco — abre em todos.
    WbOpen {
        by: String,
    },
    /// Este nó está a DRENAR (vai fechar). O cliente reconecta daqui a
    /// `reconnect_in_ms` — e, como o pod já saiu dos endpoints do balanceador,
    /// o hash por sala manda a sala INTEIRA para o mesmo pod novo. É isso que
    /// permite migrar sem partir o SFU, que é in-memory por pod (ADR-0001).
    ///
    /// NÃO é um erro nem um `kicked`: a chamada continua a funcionar até o
    /// cliente decidir migrar.
    Draining {
        reconnect_in_ms: u64,
    },

    // ---------- frontend/b1-sala ----------
    /// Papel de um participante mudou (difundido a toda a sala).
    PeerRole {
        peer_id: Uuid,
        role: Role,
        /// Pode admitir da sala de espera (anfitrião ou co-anfitrião).
        can_admit: bool,
    },
    /// Destaque para todos (`None` = sem destaque).
    Spotlight {
        peer: Option<Uuid>,
    },
    /// Estado AO VIVO da sala.
    Live {
        on: bool,
        destinations: Vec<LiveDestination>,
        since: Option<i64>,
    },
    /// Um objecto do quadro foi apagado.
    WbErase {
        id: Uuid,
    },
    /// Um objecto do quadro foi movido.
    WbTransform {
        id: Uuid,
        dx: f32,
        dy: f32,
    },
    /// O texto de um objecto do quadro mudou.
    WbUpdate {
        id: Uuid,
        text: String,
    },
    /// Cursor/laser de outro participante (efémero).
    WbCursor {
        from: Uuid,
        x: f32,
        y: f32,
        laser: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
    },
    /// Páginas do quadro: quantas há e qual está a ser mostrada a todos.
    WbPages {
        count: u16,
        current: u16,
    },
    /// Quem pode escrever no quadro. `restricted = false` → toda a gente.
    /// O anfitrião escreve sempre, esteja ou não na lista.
    WbWriters {
        restricted: bool,
        writers: Vec<Uuid>,
    },
    /// Mensagem do anfitrião à sala principal e a todas as salas de grupo.
    Announcement {
        from: String,
        text: String,
        at: i64,
    },
    /// Mudou o estado de um participante já na sala sem ele sair: rede fraca,
    /// passado a palco, identificado (nome novo). A sala inteira recebe.
    PeerUpdated {
        peer: PeerInfo,
    },
    /// «N na sala · M fora da app» e a contagem por origem (ADR-0010). Vai a
    /// toda a sala sempre que alguém de fora da app entra ou sai, e a quem
    /// entra se a sala tiver alguém de fora.
    ChannelSummary {
        in_room: u32,
        outside_app: u32,
        by_origin: Vec<OriginCount>,
    },
    /// Estado de um «adicionar por número» (a chamar, em chamada, recusou…).
    /// Só anfitriões e co-anfitriões: leva o número completo.
    DialOutUpdated {
        dial_out: DialOutView,
    },
    /// Custo desta sessão. Só anfitriões e co-anfitriões.
    SessionCost {
        cost: SessionCostView,
    },
}

/// Tipo de objecto do quadro.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WbKind {
    #[default]
    Stroke,
    Text,
    Note,
    Shape,
}

/// Formas aceites num objecto `shape`.
const WB_SHAPES: &[&str] = &["rect", "ellipse", "line", "arrow"];

/// Objecto do quadro branco: pontos normalizados (0..1), cor CSS e espessura.
///
/// Nasceu como «traço» e passou a objecto; os campos novos são todos
/// opcionais para um cliente antigo continuar a mandar `{pts, c, w}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WbStrokeData {
    pub pts: Vec<[f32; 2]>,
    pub c: String,
    pub w: f32,
    /// Identificador do objecto. Se o cliente não o mandar, o servidor gera.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
    #[serde(default)]
    pub kind: WbKind,
    /// Texto de `text`/`note`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Forma de `shape` (`rect`|`ellipse`|`line`|`arrow`); os dois pontos são
    /// os cantos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
    /// Autor (nome), carimbado pelo SERVIDOR — o que o cliente mandar é
    /// substituído.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// Página (0 = primeira).
    #[serde(default)]
    pub page: u16,
    /// Pressão por ponto (0..1), opcional; o mesmo comprimento de `pts`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p: Option<Vec<f32>>,
}

impl WbStrokeData {
    /// Forma válida para o `kind`? Recusar aqui é o que impede uma nota sem
    /// texto ou uma pressão com NaN de entrarem no estado da sala.
    pub(crate) fn is_valid(&self, pages: u16) -> bool {
        let pts_ok = self.pts.iter().all(|[x, y]| x.is_finite() && y.is_finite());
        let shape_ok = match self.kind {
            WbKind::Stroke => (2..=2000).contains(&self.pts.len()),
            WbKind::Text | WbKind::Note => {
                self.pts.len() == 1
                    && self
                        .text
                        .as_ref()
                        .is_some_and(|t| !t.trim().is_empty() && t.chars().count() <= 2000)
            }
            WbKind::Shape => {
                self.pts.len() == 2
                    && self
                        .shape
                        .as_deref()
                        .is_some_and(|s| WB_SHAPES.contains(&s))
            }
        };
        let pressure_ok = self.p.as_ref().is_none_or(|p| {
            p.len() == self.pts.len() && p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
        });
        pts_ok
            && shape_ok
            && pressure_ok
            && self.c.len() <= 24
            && self.w.is_finite()
            && self.page < pages
    }
}

// ---------- Ferramentas de reunião (estado em memória por sala) ----------

/// Vista pública de uma sondagem: contagens agregadas, sem revelar quem
/// votou em quê (o cliente lembra o próprio voto localmente).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PollView {
    pub id: Uuid,
    pub question: String,
    pub options: Vec<String>,
    pub counts: Vec<u32>,
    pub open: bool,
    pub by: String,
    /// Quiz: índice da resposta certa — SÓ revelado depois de fechar (None
    /// enquanto aberta, mesmo que exista, para ninguém fazer batota).
    pub correct: Option<usize>,
    /// Quiz com tempo: epoch ms do fim da votação (contagem no cliente).
    pub ends_at: Option<i64>,
    /// Totais revelados no fecho (0 enquanto aberta ou sem resposta certa).
    pub total_right: u32,
    pub total_wrong: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QaView {
    pub id: Uuid,
    pub text: String,
    pub by: String,
    pub upvotes: u32,
    pub answered: bool,
    /// Escondida pelo anfitrião. Só os anfitriões recebem perguntas escondidas.
    #[serde(default)]
    pub hidden: bool,
    /// Pergunta em destaque (no máximo uma por sala).
    #[serde(default)]
    pub spotlight: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PollState {
    pub id: Uuid,
    pub question: String,
    pub options: Vec<String>,
    pub votes: HashMap<Uuid, usize>,
    pub open: bool,
    pub by: String,
    // Quiz (serde default: polls antigas no Redis continuam a desserializar).
    #[serde(default)]
    pub correct: Option<usize>,
    #[serde(default)]
    pub ends_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QaState {
    pub id: Uuid,
    pub text: String,
    pub by: String,
    pub upvotes: std::collections::HashSet<Uuid>,
    pub answered: bool,
    // `serde(default)`: perguntas antigas no Redis continuam a desserializar.
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub spotlight: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakoutInfo {
    pub code: String,
    pub label: String,
    /// Quem está agora neste grupo (usernames) — para o anfitrião mover pessoas.
    pub people: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct BreakoutChild {
    pub id: Uuid,
    pub code: String,
    pub label: String,
}

/// Conjunto de salas de grupo ativas de uma sala principal.
pub struct BreakoutSet {
    pub parent_code: String,
    pub children: Vec<BreakoutChild>,
    /// Deadline (epoch segundos) do temporizador, se definido.
    pub ends_at: Option<i64>,
    /// Distingue gerações de grupos: um timer antigo não fecha grupos novos.
    pub nonce: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    pub peer_id: Uuid,
    pub username: String,
    pub host: bool,
    #[serde(default)]
    pub hand: bool,
    /// Estado de media conhecido (true até o peer dizer o contrário).
    pub cam: bool,
    pub mic: bool,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub is_pstn: bool,
    /// Convidado SEM conta (entrou por `guest-join`). O anfitrião tem de o
    /// ver assim na sala de espera e na lista — um nome escrito à mão não é
    /// uma identidade verificada. Não é o mesmo que `origin: "guest"`, que
    /// também marca quem TEM conta e entrou pelo link sem convite.
    #[serde(default)]
    pub is_guest: bool,
    /// Papel na sala. `host` sempre que `host` for `true`.
    #[serde(default)]
    pub role: Role,
    /// Pode admitir da sala de espera (anfitrião ou co-anfitrião).
    #[serde(default)]
    pub can_admit: bool,
    /// Como chegou (derivado do token no servidor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// Cargo na organização do dono da sala (`org_members.title`), se houver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Como esta pessoa está ligada (canal, rede, crachás — ADR-0010).
    /// Achatado: um cliente antigo continua a ler o mesmo objecto.
    #[serde(flatten)]
    pub seat: Seat,
}

/// Como um participante está ligado à sala (ADR-0010). Vai em cada `PeerInfo`,
/// que TODA a sala recebe: por isso o número vem sempre mascarado — o número
/// inteiro só chega aos anfitriões, pelo `dial-out-updated` e pela REST.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Seat {
    /// `app`, `sip_room`, `ip_camera`, `whatsapp` ou `phone`.
    #[serde(default)]
    pub channel: delonix_meet_domain::conferencing::channels::Channel,
    /// Rede de uma chamada telefónica: `unitel`, `africell`, `movicel`,
    /// `national`, `international`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier: Option<delonix_meet_domain::conferencing::channels::Carrier>,
    /// `+244 951 ***447`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number_masked: Option<String>,
    /// Crachá «Sem nome»: número sem contacto associado na organização.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub anonymous: bool,
    /// Crachá «Vídeo indisponível»: o canal não transporta vídeo.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub video_unavailable: bool,
    /// Crachá «Ligação fraca»: jitter/perda MEDIDOS no RTP da ponte.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub weak_link: bool,
    /// Passado a palco: o áudio desta pessoa nunca é suprimido pelo seletor
    /// de oradores.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_stage: bool,
    /// A chamada da ponte (o `dial-out`/perna) — é por este id que o anfitrião
    /// age sobre a pessoa pela REST.
    /// Nunca sai do servidor: é o alvo do `hupall`, e quem o sabe sabe qual chamada derrubar.
    #[serde(skip)]
    pub call_id: Option<Uuid>,
    /// A PESSOA de quem esta chamada é (o bilhete de identidade, ou o ramal que o
    /// anfitrião chamou). Nunca sai do servidor: serve para saber que a mesma
    /// pessoa está também no browser (`DuplicateDevice`), não para mostrar a ninguém.
    #[serde(skip)]
    pub member_id: Option<Uuid>,
}

impl Seat {
    pub fn outside_app(&self) -> bool {
        self.channel.outside_app()
    }

    /// Chave de agregação do cabeçalho «Como cada pessoa está ligada»: o canal,
    /// ou a rede para as chamadas telefónicas.
    pub fn origin(&self) -> &'static str {
        use delonix_meet_domain::conferencing::channels::Channel;
        match (self.channel, self.carrier) {
            (Channel::Phone, Some(c)) => c.as_str(),
            (c, _) => c.as_str(),
        }
    }
}

/// Contagem de uma origem no cabeçalho da sala.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OriginCount {
    /// `app`, `sip_room`, `ip_camera`, `whatsapp`, `unitel`, `africell`,
    /// `movicel`, `national`, `international`.
    pub origin: String,
    pub count: u32,
}

/// Estado de um «adicionar por número» visto pelo anfitrião.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DialOutView {
    pub id: Uuid,
    /// `voice`, `sms_pin`, `whatsapp_invite`, `whatsapp_voice`.
    pub kind: String,
    /// `phone` ou `whatsapp`.
    pub channel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub carrier: Option<String>,
    /// Número completo — este tipo só vai a anfitriões e co-anfitriões.
    pub number: String,
    pub number_masked: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// `queued`, `dialing`, `ringing`, `in_call`, `sent`, `ended`,
    /// `declined`, `no_answer`, `failed`, `cancelled`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_code: Option<String>,
    pub muted: bool,
    pub on_stage: bool,
    /// Tarifa em unidades mínimas por minuto (chamadas) ou por mensagem (SMS).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_minor: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// Duração em chamada, em segundos (0 se nunca atendeu).
    pub duration_secs: i64,
    /// Custo até agora, em unidades mínimas.
    pub cost_minor: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Custo desta sessão (só anfitriões).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionCostView {
    /// Um total por moeda, sem conversão.
    pub totals: Vec<CurrencyTotalView>,
    pub calls: u32,
    pub whatsapp: u32,
    pub sms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CurrencyTotalView {
    /// ISO 4217 (`AOA`, `USD`).
    pub currency: String,
    /// Unidades mínimas (cêntimos).
    pub amount_minor: i64,
}

/// O que se sabe de quem entra além do nome e do papel base. Vem do token de
/// sala (assinado pelo servidor) — nunca do cliente.
#[derive(Debug, Clone, Default)]
pub struct JoinExtras {
    pub role: Role,
    pub origin: Option<Origin>,
    pub title: Option<String>,
    /// Convidado sem conta: entra SEM papel nenhum, seja o que for que venha
    /// nos outros argumentos (ver `join_with`).
    pub is_guest: bool,
}

/// O que o `Hub::join` devolve.
///
/// Era um par `(roster, segredo)`. Passou a struct quando entrou a terceira
/// coisa: um tuplo de três valores sem relação entre si obriga quem lê a contar
/// posições, e o `companion` — o único que muda o comportamento de quem entra —
/// seria o mais fácil de trocar com o resto sem o compilador dizer nada.
pub struct Entrada {
    /// Quem já estava na sala.
    pub roster: Vec<PeerInfo>,
    /// Segredo para reclamar este lugar se o socket cair (R91).
    pub reconnect_secret: String,
    /// Esta CONTA já estava na sala noutro dispositivo (R114). Quem entra em
    /// segundo lugar entra sem áudio: dois microfones da mesma pessoa no mesmo
    /// espaço físico fazem um ciclo de eco.
    pub companion: bool,
    /// Epoch ms do início da sessão.
    pub started_at: i64,
}

// ---------- Hub (room registry, WS-agnostic and unit-testable) ----------

/// Acima deste número de participantes as legendas PARCIAIS deixam de ser
/// difundidas (a final continua). O fan-out é n×n e o ganho de ver a frase a
/// formar-se não compensa milhares de mensagens por segundo numa sala grande.
const INTERIM_MAX_ROOM: usize = 12;
/// Parciais por segundo aceites de CADA emissor (o cliente já se auto-limita a
/// 4/s; isto impede que um cliente alterado ou modificado inunde a sala).
const INTERIM_BURST: f64 = 8.0;
const INTERIM_PER_SEC: f64 = 4.0;

/// Uma `String` que carrega SEGREDO: nunca aparece num `Debug`, e os bytes são
/// limpos da memória quando é largada.
///
/// Existe por causa de uma armadilha concreta: o `ClientMsg` deriva `Debug`, e
/// a chave E2EE cedida pelo anfitrião viaja lá dentro. Hoje nenhum log imprime
/// a mensagem inteira — verificado —, mas basta um `tracing::debug!(?msg)`
/// acrescentado por boas razões num dia mau para a chave AES-256 da sala ir
/// parar ao ficheiro de log, em base64, pronta a ler. A garantia não pode
/// depender de ninguém se lembrar disto.
#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    /// Embrulha um segredo. O campo é privado de propósito: obriga a passar
    /// por aqui, e por aqui vê-se que o valor entra num tipo com `Debug`
    /// redigido e `Drop` que sobrescreve (R43).
    pub fn new(valor: String) -> Self {
        Self(valor)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Nem o comprimento: num campo de tamanho fixo (32 bytes em base64) o
        // comprimento não acrescenta nada e a ausência é mais fácil de auditar.
        f.write_str("[segredo redigido]")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // Sobrescreve antes de libertar. Não é uma garantia forte em Rust (a
        // String pode ter sido realocada antes disto, e o optimizador podia
        // eliminar a escrita se não fosse por volatile dentro do zeroize), mas
        // reduz a janela em que a chave fica legível em memória libertada.
        use zeroize::Zeroize;
        self.0.zeroize();
    }
}

impl ServerMsg {
    /// Esta mensagem pode perder-se sem quebrar o protocolo nem o estado?
    ///
    /// Só é `true` para o que é EFÉMERO e auto-substituível: a legenda parcial
    /// é substituída pela final, o traço de quadro só existe enquanto se
    /// desenha, e a reacção some ao fim de segundos. Tudo o resto — oferta,
    /// resposta, ICE, entrada/saída, admissão, definições da sala, estado das
    /// ferramentas — é PROTOCOLO ou ESTADO: perder uma mensagem dessas deixa o
    /// cliente a acreditar num sistema que já não existe, que é pior do que o
    /// desligar. Por isso o transbordo com uma destas fecha o socket.
    fn is_droppable(&self) -> bool {
        matches!(
            self,
            ServerMsg::TranscriptInterim { .. }
                | ServerMsg::WbStroke { .. }
                | ServerMsg::Reaction { .. }
                | ServerMsg::WbCursor { .. }
        )
    }
}

/// Fila de saída de UM socket de sinalização — **limitada**.
///
/// Porquê limitada: o `writer` só drena a fila ao ritmo a que o TCP do cliente
/// aceita bytes. Um cliente numa rede degradada (o caso normal do nosso
/// mercado), com a aba suspensa, ou parado num depurador, deixa de drenar — e
/// a sala continua a difundir-lhe traços de quadro, legendas e ICE. Com uma
/// fila ilimitada isso cresce até à memória do nó acabar: UM consumidor lento
/// derruba o pod e com ele TODAS as salas nesse pod (a afinidade por sala
/// concentra-as, ver ADR-0001). O limite troca essa falha global por uma
/// falha local e explícita.
///
/// Política no transbordo, por ordem:
///  1. mensagem descartável → descarta e conta (`ws_queue_dropped_total`);
///  2. mensagem de protocolo/estado → fecha o socket UMA vez
///     (`ws_slow_consumer_kills_total`) e o cliente reentra.
///
/// Nunca `send().await`: os emissores estão dentro do lock do `DashMap` das
/// salas (ver R16 — segurar o lock através de um `await` trava a sala inteira).
/// É sempre `try_send`.
#[derive(Clone)]
pub struct PeerTx {
    tx: mpsc::Sender<ServerMsg>,
    cap: usize,
    /// Acorda o laço de leitura do socket para ele terminar de forma ordenada.
    shutdown: Arc<tokio::sync::Notify>,
    /// Garante que um socket em transbordo só conta como UMA morte, por muitas
    /// difusões que ainda lhe sejam dirigidas antes de o laço reagir.
    killed: Arc<AtomicBool>,
    metrics: Arc<crate::metrics::Metrics>,
}

impl PeerTx {
    pub fn new(
        cap: usize,
        metrics: Arc<crate::metrics::Metrics>,
    ) -> (Self, mpsc::Receiver<ServerMsg>, Arc<tokio::sync::Notify>) {
        let (tx, rx) = mpsc::channel(cap);
        let shutdown = Arc::new(tokio::sync::Notify::new());
        (
            Self {
                tx,
                cap,
                shutdown: shutdown.clone(),
                killed: Arc::new(AtomicBool::new(false)),
                metrics,
            },
            rx,
            shutdown,
        )
    }

    /// Termina a sessão deste socket de forma ordenada (o laço de leitura acorda
    /// e corre a limpeza normal). Usado para expulsar uma fonte revogada
    /// (ADR-0014 §2.1): um `Kicked` só pede ao cliente que saia, e o telefone
    /// de uma fonte revogada não é de confiança para o fazer.
    pub fn terminate(&self) {
        self.shutdown.notify_one();
    }

    /// Entrega best-effort. `true` = entrou na fila.
    pub fn send(&self, msg: ServerMsg) -> bool {
        let droppable = msg.is_droppable();
        match self.tx.try_send(msg) {
            Ok(()) => {
                // Marca de água: quanto é que esta fila chegou a acumular.
                let used = self.cap.saturating_sub(self.tx.capacity()) as i64;
                self.metrics.ws_queue_high_water.fetch_max(used, Relaxed);
                true
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
            Err(mpsc::error::TrySendError::Full(_)) => {
                if droppable {
                    crate::metrics::Metrics::bump(&self.metrics.ws_queue_dropped_total);
                } else if !self.killed.swap(true, Relaxed) {
                    crate::metrics::Metrics::bump(&self.metrics.ws_slow_consumer_kills_total);
                    tracing::warn!(
                        cap = self.cap,
                        "consumidor lento: fila de saída cheia com mensagem de protocolo — a fechar o socket"
                    );
                    self.shutdown.notify_one();
                }
                false
            }
        }
    }
}

pub(crate) struct Peer {
    pub(crate) username: String,
    pub(crate) user_id: Uuid,
    pub(crate) is_host: bool,
    can_admit: bool,
    hand: bool,
    cam_on: bool,
    mic_on: bool,
    is_bot: bool,
    is_pstn: bool,
    /// Convidado sem conta: nunca anfitrião, nunca admite (ver `guests.rs`).
    is_guest: bool,
    /// Papel quando NÃO é anfitrião (o anfitrião é sempre `Role::Host`).
    role: Role,
    origin: Option<Origin>,
    title: Option<String>,
    /// Como está ligado (ADR-0010). `Seat::default()` = app.
    seat: Seat,
    tx: PeerTx,
    /// Travão das legendas parciais deste peer (ver `allow_interim`).
    interim: crate::rate_limit::TokenBucket,
    /// Travão dos cursores/laser do quadro deste peer.
    pub(crate) cursor: crate::rate_limit::TokenBucket,
    /// Segredo que permite a este participante RECLAMAR o seu lugar depois de
    /// o socket cair (R91). Opaco, aleatório, e nunca sai deste processo a não
    /// ser para o próprio dono, no `joined`.
    ///
    /// Porque não se reutiliza o token de sala: esse é uma capability sobre a
    /// SALA — quem o tiver entra como quem quiser. Este é sobre o LUGAR: prova
    /// que quem volta é quem estava, e é o que autoriza herdar o papel de
    /// anfitrião. Confundir os dois dá promoção a anfitrião por conhecer um
    /// link.
    reconnect_secret: Secret,
    /// `Some` desde que o socket caiu. Enquanto estiver dentro da janela de
    /// graça o lugar continua ocupado: o participante conta para a sala, o
    /// papel não se perde, e os outros veem-no «a voltar» em vez de sair.
    disconnected_at: Option<std::time::Instant>,
}

/// O que se herda ao reclamar um lugar. Só o papel e a identidade — nada de
/// estado de media, que se renegoceia do zero com o socket novo.
pub struct ReclaimedSeat {
    pub peer_id: Uuid,
    pub username: String,
    pub user_id: Uuid,
    pub is_host: bool,
    pub can_admit: bool,
    pub role: Role,
    /// A origem do LUGAR, não a do token com que se volta: um convidado que
    /// reclama o lugar continua convidado.
    pub is_guest: bool,
}

/// 32 bytes de `OsRng` em hexadecimal. Não é um JWT de propósito: não precisa
/// de ser lido por ninguém, não transporta afirmações, e um valor opaco não
/// tenta ninguém a decidir coisas a partir do que lá está dentro.
fn novo_segredo_de_reclamacao() -> String {
    delonix_meet_core::crypto::random_hex(32)
}

/// Tecto de pessoas à espera numa sala, neste nó. A sala de espera não tinha
/// limite: cada ligação de um token válido acrescentava uma entrada, e a lista
/// vai inteira para cada anfitrião a cada alteração.
pub const WAITING_ROOM_MAX: usize = 500;

struct WaitingPeer {
    username: String,
    admit_tx: oneshot::Sender<bool>,
    extras: JoinExtras,
    /// De quem é a espera (o `sub` do token de sala). Uma segunda ligação da
    /// mesma identidade SUBSTITUI a primeira em vez de se somar a ela. `None`
    /// só nos chamadores que não têm token (testes do hub).
    subject: Option<Uuid>,
    /// Epoch ms de quando começou a esperar.
    since: i64,
}

/// Quem está na sala de espera, visto por um anfitrião antes de entrar
/// (`GET /api/rooms/{code}/waiting`).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct WaitingView {
    pub peer_id: Uuid,
    pub username: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Convidado SEM conta (`guest-join`): o nome foi escrito à mão.
    pub is_guest: bool,
    pub since: i64,
}

/// Epoch em milissegundos.
pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Mensagens de chat recentes que se guardam por sala para validar fios e
/// reacções. Uma mensagem mais antiga do que isto já não aceita respostas nem
/// reacções ao vivo — continua no histórico.
const CHAT_RECENT_CAP: usize = 500;
/// Emojis diferentes por mensagem.
const CHAT_REACTION_KINDS_CAP: usize = 20;
/// Páginas do quadro por sala.
pub(crate) const WB_PAGES_CAP: u16 = 50;
/// Cursores/laser por emissor: rajada e ritmo sustentado (20 Hz chega para
/// um laser fluido; o cliente deve amostrar a esse ritmo).
const CURSOR_BURST: f64 = 30.0;
const CURSOR_PER_SEC: f64 = 20.0;
/// Destinos de emissão mostrados à sala.
const LIVE_DESTINATIONS_CAP: usize = 10;

/// As definições de sala vistas de fora. Os campos estão no sentido POSITIVO —
/// é assim que o cliente e a interface falam deles — mesmo que por dentro
/// sejam guardados invertidos (ver `Room::chat_blocked`).
pub struct RoomSettingsView {
    pub locked: bool,
    pub host_share_only: bool,
    pub chat_on: bool,
    pub allow_unmute: bool,
    pub waiting_room: bool,
}

impl Default for RoomSettingsView {
    fn default() -> Self {
        Self {
            locked: false,
            host_share_only: false,
            chat_on: true,
            allow_unmute: true,
            waiting_room: false,
        }
    }
}

impl RoomSettingsView {
    /// Diferente do normal? É a condição para mandar as definições a quem entra.
    pub fn is_default(&self) -> bool {
        !self.locked
            && !self.host_share_only
            && self.chat_on
            && self.allow_unmute
            && !self.waiting_room
    }

    pub fn to_msg(&self) -> ServerMsg {
        ServerMsg::RoomSettings {
            locked: self.locked,
            host_share_only: self.host_share_only,
            chat_on: self.chat_on,
            allow_unmute: self.allow_unmute,
            waiting_room: self.waiting_room,
        }
    }
}

/// `serde(default)` para campos booleanos que valem `true` quando ausentes —
/// um cliente antigo que não conheça o campo tem de continuar a ver o chat
/// aberto, não fechado.
fn verdadeiro() -> bool {
    true
}

#[derive(Default)]
pub(crate) struct Room {
    pub(crate) peers: HashMap<Uuid, Peer>,
    /// O inquilino da sala (a organização do dono, ou o dono se for um utilizador
    /// individual), marcado à criação. Só serve a admissão por capacidade
    /// (`admit_new_room`): saber quanto do nó cada inquilino ocupa.
    tenant: Option<Uuid>,
    waiting: HashMap<Uuid, WaitingPeer>,
    /// Reunião bloqueada: ninguém entra sem ser admitido (mesmo com link).
    locked: bool,
    /// Só o anfitrião pode partilhar ecrã.
    host_share_only: bool,
    /// A organização PROÍBE o motor de voz do browser
    /// (`organizations.allow_web_speech = false`).
    ///
    /// Guardado INVERTIDO, pela mesma razão do `chat_closed` abaixo: o `Room`
    /// deriva `Default`, um `bool` nasce `false`, e com `web_speech_allowed` o
    /// valor por omissão seria «proibido» — que é o oposto do que a migração
    /// 0125 decidiu e transformaria uma falha de leitura numa política nova.
    web_speech_forbidden: bool,
    /// A sala é de formato `broadcast` (webinar, A-09): só quem está em palco
    /// publica. Lido da base na entrada, como a política de legendas.
    broadcast: bool,
    /// Chat FECHADO a quem não é anfitrião (R92).
    ///
    /// Guardado invertido de propósito: o `Room` deriva `Default`, e um `bool`
    /// nasce `false`. Com `chat_on` o valor por omissão seria «chat fechado»,
    /// que é o oposto do que se quer, e a correcção seria um `impl Default`
    /// manual — que fica desactualizado assim que alguém acrescentar um campo
    /// e não reparar. Invertido, o valor por omissão está certo por
    /// construção. O mesmo para o `unmute_blocked`.
    chat_blocked: bool,
    /// Quem foi silenciado NÃO se pode voltar a ligar sozinho.
    unmute_blocked: bool,
    /// Autorizações de partilha de ecrã dadas pelo anfitrião (por peer).
    share_grants: HashSet<Uuid>,
    /// Quem está a apresentar agora — gateia controlo remoto e wb-open.
    pub(crate) presenter: Option<Uuid>,
    // Ferramentas de reunião:
    pub(crate) polls: Vec<PollState>,
    pub(crate) questions: Vec<QaState>,
    pub(crate) timer_ends_at: Option<i64>,
    /// Quadro branco: traços acumulados (repostos a quem entra).
    pub(crate) wb_strokes: Vec<WbStrokeData>,

    // ---------- frontend/b1-sala ----------
    /// Epoch ms da primeira entrada desde que a sala existe neste nó.
    started_at: i64,
    /// Destaque para todos.
    spotlight: Option<Uuid>,
    /// Estado AO VIVO (alimentado pelo módulo de emissão via `set_live`).
    live: Option<LiveInfo>,
    /// Sala de espera: `None` até alguém a definir (token do dono) ou o
    /// anfitrião a mudar em runtime.
    waiting_room: Option<bool>,
    /// Chat recente: ordem de chegada + conjunto, para validar fios/reacções.
    chat_recent: std::collections::VecDeque<Uuid>,
    /// Reacções por mensagem recente: emoji → contas.
    chat_reactions: HashMap<Uuid, std::collections::BTreeMap<String, HashSet<Uuid>>>,
    /// Conversas directas recentes: mensagem → as DUAS contas (remetente,
    /// destinatário). Só elas respondem, reagem e recebem as reacções.
    chat_private: HashMap<Uuid, (Uuid, Uuid)>,
    /// Autor (conta) de cada objecto do quadro — para apagar/mover/editar.
    pub(crate) wb_owner: HashMap<Uuid, Uuid>,
    /// Páginas do quadro além da primeira (total = 1 + isto).
    pub(crate) wb_extra_pages: u16,
    /// Página mostrada a todos.
    pub(crate) wb_page: u16,
    /// Escrita no quadro restrita a `wb_writers` (+ anfitrião).
    pub(crate) wb_restricted: bool,
    pub(crate) wb_writers: HashSet<Uuid>,
}

impl Peer {
    fn effective_role(&self) -> Role {
        if self.is_host {
            Role::Host
        } else {
            self.role
        }
    }

    /// Pode decidir sobre a sala de espera.
    fn admits(&self) -> bool {
        self.is_host || self.can_admit || self.role == Role::Cohost
    }

    fn info(&self, peer_id: Uuid) -> PeerInfo {
        PeerInfo {
            peer_id,
            username: self.username.clone(),
            host: self.is_host,
            hand: self.hand,
            cam: self.cam_on,
            mic: self.mic_on,
            is_bot: self.is_bot,
            is_pstn: self.is_pstn,
            is_guest: self.is_guest,
            role: self.effective_role(),
            can_admit: self.admits(),
            origin: self.origin,
            title: self.title.clone(),
            seat: self.seat.clone(),
        }
    }
}

impl Room {
    fn settings_view(&self) -> RoomSettingsView {
        RoomSettingsView {
            locked: self.locked,
            host_share_only: self.host_share_only,
            chat_on: !self.chat_blocked,
            allow_unmute: !self.unmute_blocked,
            waiting_room: self.waiting_room.unwrap_or(false),
        }
    }

    fn waiting_info(&self, peer_id: Uuid, w: &WaitingPeer) -> PeerInfo {
        let _ = self;
        PeerInfo {
            peer_id,
            username: w.username.clone(),
            host: false,
            hand: false,
            cam: true,
            mic: true,
            is_bot: false,
            is_pstn: w.extras.origin == Some(Origin::Pstn),
            is_guest: w.extras.is_guest,
            role: Role::Attendee,
            can_admit: false,
            origin: w.extras.origin,
            title: w.extras.title.clone(),
            seat: Seat::default(),
        }
    }

    pub(crate) fn wb_pages(&self) -> u16 {
        1 + self.wb_extra_pages
    }

    /// Pode escrever no quadro?
    pub(crate) fn wb_can_write(&self, peer_id: Uuid) -> bool {
        if !self.wb_restricted {
            return true;
        }
        self.peers.get(&peer_id).is_some_and(|p| p.is_host) || self.wb_writers.contains(&peer_id)
    }

    /// Pode alterar este objecto? O autor (mesma conta) ou o anfitrião — e,
    /// em modo restrito, só se ainda puder escrever.
    pub(crate) fn wb_can_edit(&self, peer_id: Uuid, object: Uuid) -> bool {
        let Some(p) = self.peers.get(&peer_id) else {
            return false;
        };
        if p.is_host {
            return true;
        }
        self.wb_can_write(peer_id) && self.wb_owner.get(&object) == Some(&p.user_id)
    }
}

/// Impor no SERVIDOR o que um cliente honraria sozinho.
///
/// O `ForceMute` do anfitrião é uma MENSAGEM ao alvo (`ServerMsg::ForceMuted`),
/// e um browser silencia-se a si próprio ao recebê-la. **Um telefone não tem
/// cliente**: a mensagem não chega a lado nenhum e o áudio continuava a entrar
/// na sala (R224). Para quem vem de fora da app, o silêncio faz-se na perna.
///
/// Fica atrás de uma porta para o `signaling` não depender do `phone_bridge` —
/// a dependência corre no sentido contrário, e é a ponte que se regista aqui
/// ao arrancar (`voice::start_phone_bridge`).
pub trait PhoneControl: Send + Sync {
    /// Não bloqueia: a implementação despacha e devolve.
    fn set_muted(&self, leg_id: Uuid, muted: bool);
}

/// Passar a palco no SFU o que o `Spotlight` só anunciava.
///
/// O `Spotlight` do anfitrião difunde «destaquem esta pessoa» e guardava-o na
/// sala — mas o SFU nunca o soube. Numa sala de cinco ou mais, o selector de
/// oradores encaminha só os três microfones mais altos, e podia **suprimir a
/// pessoa destacada** (R225). Implementado pelo SFU; registado no arranque.
pub trait StageControl: Send + Sync {
    /// Não bloqueia: a implementação despacha e devolve.
    fn set_pinned(&self, room_id: Uuid, publisher: Uuid, on: bool);
    /// Webinar (A-09): pôr um peer em palco ou tirá-lo. Fora de palco, nada do
    /// que publica chega a ninguém. Não bloqueia, como o `set_pinned`.
    fn set_on_stage(&self, room_id: Uuid, peer_id: Uuid, on: bool);
}

/// Num webinar (sala de formato `broadcast`, A-09), estes papéis estão em
/// palco: publicam. Quem entra como `Attendee` assiste — até o anfitrião o
/// promover. Fora de um webinar, o papel não decide quem publica.
pub(crate) fn em_palco(role: Role) -> bool {
    matches!(
        role,
        Role::Host | Role::Cohost | Role::Speaker | Role::Broadcast
    )
}

/// A dobragem ao vivo, vista de quem trata as mensagens da sala (ADR-0030).
///
/// Existe pela mesma razão que o [`StageControl`]: o `signaling` não conhece o
/// SFU, e esta é a costura por onde uma frase difundida chega à voz. **Não
/// bloqueia** — o caminho do WebSocket é quente e a síntese não é.
pub trait DubControl: Send + Sync {
    /// Uma frase final, já limpa pelo DLP, para as línguas activas da sala, com
    /// a língua em que foi dita (`None` = cliente antigo). Sem línguas activas
    /// não faz nada (que é o caso normal).
    fn say(&self, room_id: Uuid, text: &str, spoken: Option<&str>);
    /// A sala esvaziou: as pistas saem, e com elas a inferência que gastam.
    fn close(&self, room_id: Uuid);
}

#[derive(Default)]
pub struct SignalingHub {
    pub(crate) rooms: DashMap<Uuid, Room>,
    /// A ponte telefone↔sala, quando está a correr. `OnceLock` porque o `Hub`
    /// já está partilhado quando a ponte arranca.
    pub phone: std::sync::OnceLock<Arc<dyn PhoneControl>>,
    /// O SFU, para o palco valer de facto (R225). `OnceLock` pela mesma razão:
    /// quando se registam, o `Hub` já está dentro do `AppState`.
    pub stage: std::sync::OnceLock<Arc<dyn StageControl>>,
    /// A dobragem ao vivo. `None` enquanto ninguém a registar — e ficar `None`
    /// é o estado normal de uma instalação sem `TTS_URL`.
    pub dub: std::sync::OnceLock<Arc<dyn DubControl>>,
    pub bus: Option<Arc<crate::pubsub::PubSubBus>>,
    /// Escrita do chat na base de dados, FORA do caminho quente (fila
    /// limitada consumida por uma tarefa própria). `None` em testes.
    pub chat_store: Option<crate::room_chat::ChatStore>,
    /// Os contadores do `/metrics`. `None` nos testes que não os observam —
    /// quem os observa instala-os (ver `recusa_motor`).
    pub metrics: Option<Arc<crate::metrics::Metrics>>,
}

impl SignalingHub {
    /// Quantos participantes há na sala (0 se não existir).
    fn peer_count(&self, room_id: Uuid) -> usize {
        self.rooms.get(&room_id).map(|r| r.peers.len()).unwrap_or(0)
    }

    /// A frase vem do motor de voz do browser numa organização que o PROÍBE?
    ///
    /// `true` = recusada: não se difunde, conta-se no `/metrics`, e a política
    /// vai (outra vez) a quem a enviou, para o cliente mudar de motor. É o
    /// segundo envio descrito na `ServerMsg::CaptionPolicy` — o que alcança
    /// quem já estava na sala quando a organização mudou de política.
    ///
    /// Silenciosa para o resto da sala de propósito: a frase não aparece como
    /// erro aos outros participantes, porque o problema não é deles.
    fn recusa_motor(&self, room_id: Uuid, peer_id: Uuid, engine: Option<&str>) -> bool {
        if engine != Some("webspeech") || !self.web_speech_forbidden(room_id) {
            return false;
        }
        if let Some(m) = &self.metrics {
            crate::metrics::Metrics::bump(&m.caption_engine_refused_total);
        }
        self.send_to_local(
            room_id,
            peer_id,
            ServerMsg::CaptionPolicy { web_speech: false },
        );
        true
    }

    /// Consome um token do travão de legendas parciais deste peer.
    fn allow_interim(&self, room_id: Uuid, peer_id: Uuid) -> bool {
        match self.rooms.get_mut(&room_id) {
            Some(mut room) => room
                .peers
                .get_mut(&peer_id)
                .map(|p| p.interim.allow())
                .unwrap_or(false),
            None => false,
        }
    }

    /// Adds a peer to a room. Announces it to the others and returns the
    /// current roster (excluding the new peer itself). Hosts also receive
    /// the queue of guests already waiting.
    pub fn apply_redis_state(
        &self,
        room_id: Uuid,
        polls: Vec<PollState>,
        questions: Vec<QaState>,
        wb_strokes: Vec<WbStrokeData>,
        timer_ends_at: Option<i64>,
        locked: bool,
        host_share_only: bool,
    ) {
        let mut room = self.rooms.entry(room_id).or_default();
        // O Redis serve para uma sala que ACORDA neste nó (migração de pod): o
        // que ele guarda repõe-se. Numa sala que já tem gente aqui, a memória é
        // a verdade e o Redis está atrás dela — nem todos os estados são lá
        // escritos (o quadro, por exemplo, não é). Sobrescrever a cada entrada
        // apagava o quadro inteiro de uma sala activa sempre que alguém entrava:
        // quem chegava depois recebia um `wb-state` vazio e o servidor esquecia
        // os traços para toda a gente.
        if !room.peers.is_empty() {
            return;
        }
        // Mesmo numa sala vazia, o Redis só ACRESCENTA o que a memória não tem.
        if !polls.is_empty() || room.polls.is_empty() {
            room.polls = polls;
        }
        if !questions.is_empty() || room.questions.is_empty() {
            room.questions = questions;
        }
        if !wb_strokes.is_empty() || room.wb_strokes.is_empty() {
            room.wb_strokes = wb_strokes;
        }
        if timer_ends_at.is_some() {
            room.timer_ends_at = timer_ends_at;
        }
        room.locked = room.locked || locked;
        room.host_share_only = room.host_share_only || host_share_only;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn join(
        &self,
        room_id: Uuid,
        peer_id: Uuid,
        user_id: Uuid,
        username: String,
        is_host: bool,
        can_admit: bool,
        is_bot: bool,
        tx: PeerTx,
    ) -> Entrada {
        self.join_with(
            room_id,
            peer_id,
            user_id,
            username,
            is_host,
            can_admit,
            is_bot,
            tx,
            JoinExtras::default(),
        )
    }

    /// Como o `join`, com papel, origem e cargo. Um convidado sem conta
    /// (`extras.is_guest`) entra SEM papel nenhum, seja o que for que venha nos
    /// outros argumentos: a regra vive aqui, e não em quem chama.
    #[allow(clippy::too_many_arguments)]
    pub fn join_with(
        &self,
        room_id: Uuid,
        peer_id: Uuid,
        user_id: Uuid,
        username: String,
        is_host: bool,
        can_admit: bool,
        is_bot: bool,
        tx: PeerTx,
        extras: JoinExtras,
    ) -> Entrada {
        let is_guest = extras.is_guest;
        let (is_host, can_admit) = if is_guest {
            (false, false)
        } else {
            (is_host, can_admit)
        };
        // O segredo de reclamação nasce aqui e é a ÚNICA coisa que sai deste
        // método além do roster: quem entra leva-o, ninguém mais o vê.
        let segredo = novo_segredo_de_reclamacao();
        // Collect data and mutate under the DashMap write lock, then release
        // BEFORE broadcasting. Broadcasting calls broadcast_all_local which
        // calls self.rooms.get() — acquiring a read lock on the same shard
        // while a write lock is held causes a deadlock that hangs tokio threads.
        let (existing, announce, waiting_msgs, companion, started_at) = {
            let mut room = self.rooms.entry(room_id).or_default();
            // A MESMA conta já cá está? Decide-se DENTRO do lock de escrita: se
            // fosse uma pergunta separada antes do `join`, duas entradas
            // simultâneas do mesmo utilizador podiam ambas ler «não está» e
            // entrar as duas com microfone.
            //
            // Um lugar reservado por queda de socket (`disconnected_at`) NÃO
            // conta: é a mesma sessão a voltar por um `F5`, e trancar-lhe o
            // áudio seria castigar uma quebra de rede.
            let companion = room
                .peers
                .values()
                .any(|p| p.user_id == user_id && p.disconnected_at.is_none());
            // A sessão começa na primeira entrada; uma sala que só teve gente
            // à espera ainda não começou.
            if room.started_at == 0 {
                room.started_at = now_ms();
            }
            let existing: Vec<PeerInfo> = room.peers.iter().map(|(id, p)| p.info(*id)).collect();
            let origin = if is_bot {
                Some(Origin::Bot)
            } else {
                extras.origin
            };
            // Um anfitrião é `Host`; ninguém recebe `Host` por outra via. E um
            // convidado sem conta não entra como co-anfitrião.
            let role = if extras.role == Role::Host || (is_guest && extras.role == Role::Cohost) {
                Role::Attendee
            } else {
                extras.role
            };
            let novo = Peer {
                username,
                user_id,
                is_host,
                can_admit,
                hand: false,
                cam_on: true,
                mic_on: true,
                is_bot,
                is_pstn: origin == Some(Origin::Pstn),
                is_guest,
                role,
                origin,
                title: extras.title,
                seat: Seat::default(),
                tx: tx.clone(),
                interim: crate::rate_limit::TokenBucket::new(INTERIM_BURST, INTERIM_PER_SEC),
                cursor: crate::rate_limit::TokenBucket::new(CURSOR_BURST, CURSOR_PER_SEC),
                reconnect_secret: Secret::new(segredo.clone()),
                disconnected_at: None,
            };
            let announce = ServerMsg::PeerJoined {
                peer: novo.info(peer_id),
            };
            let waiting_msgs: Vec<ServerMsg> = if novo.admits() {
                room.waiting
                    .iter()
                    .map(|(id, w)| ServerMsg::WaitingJoin {
                        peer: room.waiting_info(*id, w),
                    })
                    .collect()
            } else {
                vec![]
            };
            room.peers.insert(peer_id, novo);
            (existing, announce, waiting_msgs, companion, room.started_at)
        }; // ← DashMap write lock released here
        self.broadcast_all(room_id, announce);
        // Um co-anfitrião de admissões que volta (papel persistido e lido do
        // token) tem de SABER que pode admitir: o cliente só assume esse poder
        // para o anfitrião.
        if can_admit && !is_host {
            let _ = tx.send(ServerMsg::AdmitRole { allowed: true });
        }
        for msg in waiting_msgs {
            let _ = tx.send(msg);
        }
        Entrada {
            roster: existing,
            reconnect_secret: segredo,
            companion,
            started_at,
        }
    }

    /// Diz a quem entrou quem está na sala AGORA, e não quando pediu para entrar.
    ///
    /// Entre o `join_with` e esta mensagem há esperas (a base, o Redis), e o
    /// cliente troca a lista dele por esta: quem entrasse nesse intervalo tinha
    /// já o `peer-joined` na fila e era apagado por uma lista antiga. Acontecia
    /// a quem atende uma chamada, que entra ao mesmo tempo que quem liga. A lista
    /// tira-se e envia-se com a sala na mão: quem entrar depois anuncia-se depois.
    pub fn send_joined(&self, room_id: Uuid, peer_id: Uuid, tx: &PeerTx, entrada: Entrada) {
        let room = self.rooms.get(&room_id);
        let peers = match &room {
            Some(r) => r
                .peers
                .iter()
                .filter(|(id, _)| **id != peer_id)
                .map(|(id, p)| p.info(*id))
                .collect(),
            None => entrada.roster,
        };
        let _ = tx.send(ServerMsg::Joined {
            peer_id,
            peers,
            reconnect: Some(Secret::new(entrada.reconnect_secret)),
            companion: entrada.companion,
            started_at: entrada.started_at,
        });
    }

    /// O socket caiu, mas o lugar NÃO se perde já (R91).
    ///
    /// Antes desta janela, um `F5` a meio de uma reunião era indistinguível de
    /// sair: o `peer_id` nasce por socket, o papel de anfitrião ia com ele, as
    /// autorizações de partilha desapareciam, e um convidado voltava a cair na
    /// sala de espera à espera de ser admitido outra vez.
    ///
    /// Devolve `true` se o lugar ficou reservado; `false` se não havia lugar
    /// nenhum (chamada repetida, ou já expirado).
    pub fn disconnect(&self, room_id: Uuid, peer_id: Uuid) -> bool {
        let marcado = self
            .rooms
            .get_mut(&room_id)
            .and_then(|mut r| {
                r.peers.get_mut(&peer_id).map(|p| {
                    p.disconnected_at = Some(std::time::Instant::now());
                })
            })
            .is_some();
        if marcado {
            // «A voltar», não «saiu». A diferença é visível: o retrato fica no
            // sítio em vez de desaparecer e reaparecer, e ninguém tem de ser
            // readmitido.
            self.broadcast_all(room_id, ServerMsg::PeerReconnecting { peer_id });
        }
        marcado
    }

    /// Tenta reclamar um lugar reservado. Devolve o `peer_id` original e o
    /// papel a herdar, ou `None` se o segredo não bate, se o lugar já expirou,
    /// ou se o dono do lugar está VIVO — que é o caso de um segredo roubado a
    /// tentar entrar por cima de quem está lá.
    pub fn reclaim(
        &self,
        room_id: Uuid,
        segredo: &str,
        janela: std::time::Duration,
    ) -> Option<ReclaimedSeat> {
        // Um segredo vazio nunca reclama nada. Sem isto, um cliente que envie
        // `?reconnect=` (vazio) entraria no lugar do primeiro peer da sala.
        if segredo.is_empty() {
            return None;
        }
        let mut room = self.rooms.get_mut(&room_id)?;
        let agora = std::time::Instant::now();
        let (peer_id, papel) = room.peers.iter().find_map(|(id, p)| {
            let caiu = p.disconnected_at?;
            if agora.duration_since(caiu) > janela {
                return None;
            }
            // Comparação em tempo constante: o segredo é uma credencial.
            if !delonix_meet_core::crypto::ct_eq(
                p.reconnect_secret.expose().as_bytes(),
                segredo.as_bytes(),
            ) {
                return None;
            }
            Some((
                *id,
                ReclaimedSeat {
                    peer_id: *id,
                    username: p.username.clone(),
                    user_id: p.user_id,
                    is_host: p.is_host,
                    can_admit: p.can_admit,
                    role: p.role,
                    is_guest: p.is_guest,
                },
            ))
        })?;
        // O lugar é consumido: remove-se a entrada antiga para o `join` que se
        // segue a recriar com o socket novo. Sem isto ficavam dois peers com o
        // mesmo id e o roster duplicava.
        room.peers.remove(&peer_id);
        Some(papel)
    }

    /// Varre os lugares reservados que passaram da janela e transforma-os em
    /// saídas a sério. Chamado periodicamente; devolve quantos expiraram E,
    /// à parte, as salas que ficaram vazias com isto — o chamador (o cron em
    /// `lib.rs`) é quem tem o `AppState` para avisar `meetings::on_room_emptied`
    /// (este módulo não conhece `meetings`, só `signaling`).
    pub fn expire_disconnected(&self, janela: std::time::Duration) -> (usize, Vec<Uuid>) {
        let agora = std::time::Instant::now();
        let mut expirados: Vec<(Uuid, Uuid)> = Vec::new();
        for room in self.rooms.iter() {
            for (peer_id, p) in room.peers.iter() {
                if let Some(caiu) = p.disconnected_at {
                    if agora.duration_since(caiu) > janela {
                        expirados.push((*room.key(), *peer_id));
                    }
                }
            }
        }
        // `leave` apaga também a cópia do lugar no Redis.
        let mut esvaziadas = Vec::new();
        for (room_id, peer_id) in &expirados {
            if self.leave(*room_id, *peer_id) {
                esvaziadas.push(*room_id);
            }
        }
        (expirados.len(), esvaziadas)
    }

    /// Há neste nó um peer com este id na sala — vivo ou com o lugar reservado?
    /// Serve para recusar a cópia do lugar guardada no Redis enquanto o dono
    /// ainda aqui está: um segredo copiado não pode expulsá-lo.
    pub fn peer_present(&self, room_id: Uuid, peer_id: Uuid) -> bool {
        self.rooms
            .get(&room_id)
            .is_some_and(|r| r.peers.contains_key(&peer_id))
    }

    /// Regista um convidado na fila de espera e avisa os anfitriões presentes.
    pub fn add_waiting(
        &self,
        room_id: Uuid,
        peer_id: Uuid,
        username: String,
        admit_tx: oneshot::Sender<bool>,
    ) {
        self.add_waiting_with(room_id, peer_id, username, JoinExtras::default(), admit_tx)
    }

    /// Como o `add_waiting`, com origem e cargo (o anfitrião vê quem é antes
    /// de admitir) — e com a marca de convidado sem conta (`extras.is_guest`).
    pub fn add_waiting_with(
        &self,
        room_id: Uuid,
        peer_id: Uuid,
        username: String,
        extras: JoinExtras,
        admit_tx: oneshot::Sender<bool>,
    ) {
        self.add_waiting_for(room_id, peer_id, None, username, extras, admit_tx);
    }

    /// Põe alguém à espera, com dono. Duas regras que a sala de espera não
    /// tinha, e sem as quais um só token a abrir ligações enchia a lista de
    /// toda a gente:
    ///
    /// - **uma espera por identidade:** se `subject` já estava à espera, a
    ///   entrada antiga sai e esta fica no lugar dela. O `admit_tx` antigo
    ///   cai sem decisão, e essa ligação termina como recusada — é a de um
    ///   separador que ficou para trás ou de um F5;
    /// - **um tecto por sala** ([`WAITING_ROOM_MAX`]): cheia, devolve `false`
    ///   e não regista nada. Quem chama fecha a ligação.
    pub fn add_waiting_for(
        &self,
        room_id: Uuid,
        peer_id: Uuid,
        subject: Option<Uuid>,
        username: String,
        extras: JoinExtras,
        admit_tx: oneshot::Sender<bool>,
    ) -> bool {
        // Insert under lock, broadcast after lock is released.
        let (replaced, info) = {
            let mut room = self.rooms.entry(room_id).or_default();
            let replaced: Vec<Uuid> = match subject {
                Some(s) => room
                    .waiting
                    .iter()
                    .filter(|(_, w)| w.subject == Some(s))
                    .map(|(id, _)| *id)
                    .collect(),
                None => Vec::new(),
            };
            for id in &replaced {
                room.waiting.remove(id);
            }
            if room.waiting.len() >= WAITING_ROOM_MAX {
                (replaced, None)
            } else {
                let w = WaitingPeer {
                    username,
                    admit_tx,
                    extras,
                    subject,
                    since: now_ms(),
                };
                let info = room.waiting_info(peer_id, &w);
                room.waiting.insert(peer_id, w);
                (replaced, Some(info))
            }
        };
        for peer_id in replaced {
            self.broadcast_admitters(room_id, ServerMsg::WaitingLeft { peer_id });
        }
        match info {
            Some(peer) => {
                self.broadcast_admitters(room_id, ServerMsg::WaitingJoin { peer });
                true
            }
            None => false,
        }
    }

    pub fn remove_waiting(&self, room_id: Uuid, peer_id: Uuid) {
        let removed = self
            .rooms
            .get_mut(&room_id)
            .map(|mut r| r.waiting.remove(&peer_id).is_some())
            .unwrap_or(false);
        if removed {
            self.broadcast_admitters(room_id, ServerMsg::WaitingLeft { peer_id });
        }
    }

    /// Quem está à espera nesta sala, neste nó.
    pub fn waiting_list(&self, room_id: Uuid) -> Vec<WaitingView> {
        self.rooms
            .get(&room_id)
            .map(|r| {
                let mut v: Vec<WaitingView> = r
                    .waiting
                    .iter()
                    .map(|(id, w)| WaitingView {
                        peer_id: *id,
                        username: w.username.clone(),
                        origin: w.extras.origin,
                        title: w.extras.title.clone(),
                        is_guest: w.extras.is_guest,
                        since: w.since,
                    })
                    .collect();
                v.sort_by_key(|w| w.since);
                v
            })
            .unwrap_or_default()
    }

    /// Decisão do anfitrião (ou co-anfitrião) sobre um convidado em espera.
    fn decide_waiting(&self, room_id: Uuid, host: Uuid, target: Uuid, admit: bool) {
        let admitted_tx = {
            let Some(mut room) = self.rooms.get_mut(&room_id) else {
                return;
            };
            if !room.peers.get(&host).map(|p| p.admits()).unwrap_or(false) {
                return; // só quem admite decide
            }
            room.waiting.remove(&target).map(|w| w.admit_tx)
        }; // ← DashMap write lock released here
        if let Some(tx) = admitted_tx {
            let _ = tx.send(admit);
            self.broadcast_admitters(room_id, ServerMsg::WaitingLeft { peer_id: target });
        }
    }

    /// Admite TODA a gente que está à espera. Devolve quantos.
    fn admit_all(&self, room_id: Uuid, host: Uuid) -> usize {
        let admitted: Vec<(Uuid, oneshot::Sender<bool>)> = {
            let Some(mut room) = self.rooms.get_mut(&room_id) else {
                return 0;
            };
            if !room.peers.get(&host).map(|p| p.admits()).unwrap_or(false) {
                return 0;
            }
            room.waiting
                .drain()
                .map(|(id, w)| (id, w.admit_tx))
                .collect()
        };
        let n = admitted.len();
        for (id, tx) in admitted {
            let _ = tx.send(true);
            self.broadcast_admitters(room_id, ServerMsg::WaitingLeft { peer_id: id });
        }
        n
    }

    /// Devolve `true` quando ESTA saída deixou a sala vazia (peers E sala de
    /// espera) — o sinal fiável de "a reunião acabou", independente de
    /// topologia (`mesh` ou `sfu`) e de ter havido media WebRTC negociada. O
    /// gatilho imediato em `handle_socket` (ligado a `state.sfu.remove_peer`)
    /// só existe para a gravação (`recorder::finalize`) e só dispara quando
    /// há mesmo uma sessão SFU — não serve para detectar sala vazia em geral.
    pub fn leave(&self, room_id: Uuid, peer_id: Uuid) -> bool {
        // Quem fica sozinho com a sua própria conta deixa de ser companion
        // (R114). Sem isto, fechar o portátil deixava o telemóvel mudo e com um
        // aviso a falar de um dispositivo que já não está lá — e ninguém liga o
        // áudio a um botão cuja explicação deixou de fazer sentido.
        //
        // Colhe-se DENTRO do mesmo lock que remove: perguntar depois olharia
        // para uma sala já sem o peer e não saberia de quem ele era.
        let mut orfaos: Vec<Uuid> = Vec::new();
        let mut spotlight_cleared = false;
        let mut era_de_fora = false;
        let mut segredo_do_lugar: Option<String> = None;
        let removed = self
            .rooms
            .get_mut(&room_id)
            .map(|mut r| {
                r.share_grants.remove(&peer_id);
                r.wb_writers.remove(&peer_id);
                if r.presenter == Some(peer_id) {
                    r.presenter = None;
                }
                if r.spotlight == Some(peer_id) {
                    r.spotlight = None;
                    spotlight_cleared = true;
                }
                let saiu = r.peers.remove(&peer_id);
                if let Some(p) = &saiu {
                    segredo_do_lugar = Some(p.reconnect_secret.expose().to_string());
                    era_de_fora = p.seat.outside_app();
                    let conta = p.user_id;
                    let restantes: Vec<Uuid> = r
                        .peers
                        .iter()
                        .filter(|(_, o)| o.user_id == conta && o.disconnected_at.is_none())
                        .map(|(id, _)| *id)
                        .collect();
                    // Exactamente UMA sessão de pé: ela deixa de ter com quem
                    // fazer eco. Com duas ou mais, o aviso continua certo.
                    if restantes.len() == 1 {
                        orfaos = restantes;
                    }
                }
                saiu.is_some()
            })
            .unwrap_or(false);
        for id in orfaos {
            self.send_to(room_id, id, ServerMsg::CompanionEnded);
        }
        // Quem sai, é expulso ou vê o lugar expirar NÃO pode voltar a reclamá-lo:
        // a cópia do lugar no Redis (`redis_state::seat_*`) apaga-se aqui, em
        // TODOS os caminhos, porque todos passam por `leave`. Sem isto, um
        // convidado expulso (`Kick`) voltava com o segredo que tinha, sem passar
        // pela sala de espera e com o papel que tinha: o lugar ficava 12 h no
        // Redis e `reclaim_from_redis` não olha à janela nem à identidade.
        if let (Some(segredo), Some(bus)) = (segredo_do_lugar, &self.bus) {
            let conn = bus.conn.clone();
            tokio::spawn(async move {
                crate::redis_state::seat_drop(conn, room_id, &segredo).await;
            });
        }
        let empty = self
            .rooms
            .get(&room_id)
            .map(|r| r.peers.is_empty() && r.waiting.is_empty())
            .unwrap_or(false);
        if removed {
            self.broadcast_all(room_id, ServerMsg::PeerLeft { peer_id });
            if era_de_fora && !empty {
                self.broadcast_all(room_id, self.channel_summary(room_id));
            }
        }
        if spotlight_cleared {
            self.broadcast_all(room_id, ServerMsg::Spotlight { peer: None });
        }
        if empty {
            self.rooms.remove_if(&room_id, |_, room| {
                room.peers.is_empty() && room.waiting.is_empty()
            });
            if let Some(d) = self.dub.get() {
                d.close(room_id);
            }
        }
        removed && empty
    }

    // ---------- Canais: participantes de fora da app (ADR-0010) ----------

    /// Põe na sala alguém que não entrou pela app: uma chamada telefónica, de
    /// WhatsApp ou uma sala SIP, ligada pela ponte de media. Não passa pela
    /// sala de espera: quem o pôs cá (o anfitrião que ligou, ou o PIN de uso
    /// único que o anfitrião enviou) JÁ é a admissão.
    ///
    /// O `tx` é uma fila cujo receptor a ponte esvazia: um telefone não lê
    /// mensagens de sinalização, mas a sala trata-o como qualquer peer.
    pub fn join_external(
        &self,
        room_id: Uuid,
        peer_id: Uuid,
        username: String,
        seat: Seat,
        tx: PeerTx,
    ) {
        let announce = {
            let mut room = self.rooms.entry(room_id).or_default();
            if room.started_at == 0 {
                room.started_at = now_ms();
            }
            let novo = Peer {
                username,
                // Uma chamada não é uma conta: o id da perna faz de conta
                // para o `companion` (R114) nunca a confundir com ninguém.
                user_id: peer_id,
                is_host: false,
                can_admit: false,
                hand: false,
                cam_on: false,
                mic_on: true,
                is_bot: false,
                is_pstn: seat.outside_app(),
                is_guest: false,
                role: Role::Attendee,
                origin: seat.outside_app().then_some(Origin::Pstn),
                title: None,
                seat,
                tx,
                interim: crate::rate_limit::TokenBucket::new(INTERIM_BURST, INTERIM_PER_SEC),
                cursor: crate::rate_limit::TokenBucket::new(CURSOR_BURST, CURSOR_PER_SEC),
                reconnect_secret: Secret::new(novo_segredo_de_reclamacao()),
                disconnected_at: None,
            };
            let info = novo.info(peer_id);
            room.peers.insert(peer_id, novo);
            ServerMsg::PeerJoined { peer: info }
        };
        self.broadcast_all(room_id, announce);
        self.broadcast_all(room_id, self.channel_summary(room_id));
    }

    /// Altera o estado de um participante de fora da app (nome, crachás,
    /// palco, microfone) e avisa a sala. Devolve o `PeerInfo` novo, ou `None`
    /// se não está cá.
    pub fn update_external(
        &self,
        room_id: Uuid,
        peer_id: Uuid,
        change: impl FnOnce(&mut Seat, &mut String, &mut bool),
    ) -> Option<PeerInfo> {
        let (info, mic_changed) = {
            let mut room = self.rooms.get_mut(&room_id)?;
            let p = room.peers.get_mut(&peer_id)?;
            let mic_before = p.mic_on;
            change(&mut p.seat, &mut p.username, &mut p.mic_on);
            (
                p.info(peer_id),
                (mic_before != p.mic_on).then_some(p.mic_on),
            )
        };
        if let Some(mic) = mic_changed {
            self.broadcast_all(
                room_id,
                ServerMsg::Media {
                    from: peer_id,
                    cam: false,
                    mic,
                },
            );
        }
        self.broadcast_all(room_id, ServerMsg::PeerUpdated { peer: info.clone() });
        Some(info)
    }

    /// As pernas de telefone desta PESSOA na sala: `(id da perna, id da chamada)`.
    pub fn phone_legs_of(&self, room_id: Uuid, member: Uuid) -> Vec<(Uuid, Option<Uuid>)> {
        self.rooms
            .get(&room_id)
            .map(|r| {
                r.peers
                    .iter()
                    .filter(|(_, p)| p.seat.outside_app() && p.seat.member_id == Some(member))
                    .map(|(id, p)| (*id, p.seat.call_id))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Os lugares de browser desta pessoa na sala (um telefone nunca conta).
    fn browser_seats_of(&self, room_id: Uuid, user_id: Uuid) -> Vec<Uuid> {
        self.rooms
            .get(&room_id)
            .map(|r| {
                r.peers
                    .iter()
                    .filter(|(_, p)| {
                        !p.seat.outside_app()
                            && !p.is_bot
                            && p.user_id == user_id
                            && p.disconnected_at.is_none()
                    })
                    .map(|(id, _)| *id)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A pessoa `member` está na sala pelo browser E por telefone: pergunta-lhe, no
    /// browser, em que dispositivo continuar. Com `only`, só a esse lugar (quem acabou
    /// de entrar); sem ele, a todos os seus browsers (chegou o telefone).
    /// Devolve quantas perguntas saíram.
    pub fn notify_duplicates(&self, room_id: Uuid, member: Uuid, only: Option<Uuid>) -> usize {
        let legs = self.phone_legs_of(room_id, member);
        if legs.is_empty() {
            return 0;
        }
        let mut n = 0;
        for seat in self.browser_seats_of(room_id, member) {
            if only.is_some_and(|o| o != seat) {
                continue;
            }
            for (leg, call) in &legs {
                self.send_to(
                    room_id,
                    seat,
                    ServerMsg::DuplicateDevice {
                        phone_id: *leg,
                        can_hangup: call.is_some(),
                    },
                );
                n += 1;
            }
        }
        n
    }

    /// O `Seat` de um participante na sala.
    pub fn seat_of(&self, room_id: Uuid, peer_id: Uuid) -> Option<Seat> {
        self.rooms
            .get(&room_id)
            .and_then(|r| r.peers.get(&peer_id).map(|p| p.seat.clone()))
    }

    /// «N na sala · M fora da app» e a contagem por origem. Ordem estável
    /// (app primeiro, depois por ordem alfabética), para a UI não reordenar
    /// os crachás a cada entrada.
    pub fn channel_summary(&self, room_id: Uuid) -> ServerMsg {
        let mut counts: std::collections::BTreeMap<&'static str, u32> = Default::default();
        let (mut in_room, mut outside) = (0u32, 0u32);
        if let Some(room) = self.rooms.get(&room_id) {
            for p in room.peers.values() {
                if p.is_bot {
                    continue;
                }
                in_room += 1;
                if p.seat.outside_app() {
                    outside += 1;
                }
                *counts.entry(p.seat.origin()).or_insert(0) += 1;
            }
        }
        let mut by_origin: Vec<OriginCount> = counts
            .into_iter()
            .map(|(origin, count)| OriginCount {
                origin: origin.to_string(),
                count,
            })
            .collect();
        by_origin.sort_by_key(|c| (c.origin != "app", c.origin.clone()));
        ServerMsg::ChannelSummary {
            in_room,
            outside_app: outside,
            by_origin,
        }
    }

    pub fn send_to(&self, room_id: Uuid, target: Uuid, msg: ServerMsg) -> bool {
        if let Some(bus) = &self.bus {
            let bus = bus.clone();
            let msg_clone = msg.clone();
            tokio::spawn(async move {
                bus.publish_signaling(
                    room_id,
                    &crate::pubsub::RedisRoomEvent::SendTo {
                        node_id: *crate::pubsub::NODE_ID,
                        to: target,
                        msg: msg_clone,
                    },
                )
                .await;
            });
        }
        self.send_to_local(room_id, target, msg)
    }

    pub fn send_to_local(&self, room_id: Uuid, target: Uuid, msg: ServerMsg) -> bool {
        self.rooms
            .get(&room_id)
            .and_then(|room| room.peers.get(&target).map(|p| p.tx.send(msg)))
            .unwrap_or(false)
    }

    pub fn broadcast(&self, room_id: Uuid, from: Uuid, msg: ServerMsg) {
        if let Some(bus) = &self.bus {
            let bus = bus.clone();
            let msg_clone = msg.clone();
            tokio::spawn(async move {
                bus.publish_signaling(
                    room_id,
                    &crate::pubsub::RedisRoomEvent::Broadcast {
                        node_id: *crate::pubsub::NODE_ID,
                        from,
                        msg: msg_clone,
                    },
                )
                .await;
            });
        }
        self.broadcast_local(room_id, from, msg)
    }

    pub fn broadcast_local(&self, room_id: Uuid, from: Uuid, msg: ServerMsg) {
        if let Some(room) = self.rooms.get(&room_id) {
            for (id, peer) in room.peers.iter() {
                if *id != from {
                    let _ = peer.tx.send(msg.clone());
                }
            }
        }
    }

    pub fn broadcast_all(&self, room_id: Uuid, msg: ServerMsg) {
        if let Some(bus) = &self.bus {
            let bus = bus.clone();
            let msg_clone = msg.clone();
            tokio::spawn(async move {
                bus.publish_signaling(
                    room_id,
                    &crate::pubsub::RedisRoomEvent::BroadcastAll {
                        node_id: *crate::pubsub::NODE_ID,
                        msg: msg_clone,
                    },
                )
                .await;
            });
        }
        self.broadcast_all_local(room_id, msg)
    }

    pub fn broadcast_all_local(&self, room_id: Uuid, msg: ServerMsg) {
        if let Some(room) = self.rooms.get(&room_id) {
            for peer in room.peers.values() {
                let _ = peer.tx.send(msg.clone());
            }
        }
    }

    /// Avisa TODAS as salas deste nó de que ele vai fechar. Devolve quantas.
    ///
    /// Não passa pelo Redis de propósito: isto é sobre ESTE pod a fechar, e
    /// difundir para os outros nós mandaria migrar quem não precisa.
    pub fn broadcast_draining(&self, reconnect_in_ms: u64) -> usize {
        let mut salas = 0;
        for room in self.rooms.iter() {
            salas += 1;
            for peer in room.peers.values() {
                peer.tx.send(ServerMsg::Draining { reconnect_in_ms });
            }
        }
        salas
    }

    /// Esta sala já existe neste nó?
    pub fn tem_sala(&self, room_id: Uuid) -> bool {
        self.rooms
            .get(&room_id)
            .is_some_and(|r| !r.peers.is_empty())
    }

    /// Participantes ligados a este nó. É o que diz se o drain já pode fechar.
    pub fn peers_ligados(&self) -> usize {
        self.rooms.iter().map(|r| r.peers.len()).sum()
    }

    /// Marca a que inquilino pertence a sala. A primeira marca fica: uma sala
    /// não muda de inquilino a meio.
    pub fn set_room_tenant(&self, room_id: Uuid, tenant: Uuid) {
        if let Some(mut r) = self.rooms.get_mut(&room_id) {
            if r.tenant.is_none() {
                r.tenant = Some(tenant);
            }
        }
    }

    /// Regista a política da organização sobre o motor de voz do browser.
    ///
    /// Ao contrário do inquilino, esta REESCREVE-SE a cada entrada: é lida da
    /// base no `join` e uma organização que mude de política alcança a sala na
    /// entrada seguinte, sem esperar que ela se esvazie.
    pub fn set_web_speech_forbidden(&self, room_id: Uuid, forbidden: bool) {
        if let Some(mut r) = self.rooms.get_mut(&room_id) {
            r.web_speech_forbidden = forbidden;
        }
    }

    /// Marca a sala como webinar (formato `broadcast`, A-09).
    pub fn set_broadcast(&self, room_id: Uuid, broadcast: bool) {
        if let Some(mut r) = self.rooms.get_mut(&room_id) {
            r.broadcast = broadcast;
        }
    }

    /// A sala é um webinar (formato `broadcast`)?
    pub fn is_broadcast(&self, room_id: Uuid) -> bool {
        self.rooms.get(&room_id).is_some_and(|r| r.broadcast)
    }

    /// O papel efectivo de um peer (o anfitrião é sempre `Host`).
    pub fn effective_role_of(&self, room_id: Uuid, peer_id: Uuid) -> Option<Role> {
        self.rooms
            .get(&room_id)
            .and_then(|r| r.peers.get(&peer_id).map(|p| p.effective_role()))
    }

    /// A organização desta sala proíbe o motor de voz do browser?
    pub fn web_speech_forbidden(&self, room_id: Uuid) -> bool {
        self.rooms
            .get(&room_id)
            .is_some_and(|r| r.web_speech_forbidden)
    }

    /// A ocupação deste nó vista por inquilino: `(participantes do inquilino,
    /// inquilinos com gente)`, contando o inquilino que pede mesmo sem gente.
    /// Salas sem marca contam como UM inquilino à parte: nunca se somam ao de
    /// ninguém.
    /// O inquilino já marcado numa sala deste nó, se a sala existe e foi marcada.
    pub fn room_tenant(&self, room_id: Uuid) -> Option<Uuid> {
        self.rooms.get(&room_id).and_then(|r| r.tenant)
    }

    /// Sockets de pessoas que esta conta tem ligados a este nó, em todas as
    /// salas, incluindo a sala de espera. Não conta lugares em graça (o socket já caiu), bots nem a ponte
    /// telefónica: o tecto é contra uma conta que acumula ligações, e esses são
    /// identidades de serviço emitidas pela organização.
    pub fn user_sockets(&self, user_id: Uuid) -> usize {
        self.rooms
            .iter()
            .map(|r| {
                let na_sala = r
                    .peers
                    .values()
                    .filter(|p| {
                        p.user_id == user_id
                            && p.disconnected_at.is_none()
                            && !p.is_bot
                            && !p.is_pstn
                    })
                    .count();
                // À espera de ser admitido também é um socket aberto.
                let a_espera = r
                    .waiting
                    .values()
                    .filter(|w| w.subject == Some(user_id))
                    .count();
                na_sala + a_espera
            })
            .sum()
    }

    /// Há nesta sala um lugar em graça que `segredo` reclamaria? Não o consome:
    /// só serve para não contar como ENTRADA NOVA, nas quotas, quem volta.
    pub fn seat_reclaimable(
        &self,
        room_id: Uuid,
        segredo: &str,
        janela: std::time::Duration,
    ) -> bool {
        if segredo.is_empty() {
            return false;
        }
        let Some(room) = self.rooms.get(&room_id) else {
            return false;
        };
        let agora = std::time::Instant::now();
        room.peers.values().any(|p| {
            p.disconnected_at.is_some_and(|caiu| {
                agora.duration_since(caiu) <= janela
                    && delonix_meet_core::crypto::ct_eq(
                        p.reconnect_secret.expose().as_bytes(),
                        segredo.as_bytes(),
                    )
            })
        })
    }

    pub fn tenant_load(&self, tenant: Uuid) -> (i64, i64) {
        let mut por_inquilino: HashMap<Option<Uuid>, i64> = HashMap::new();
        for r in self.rooms.iter() {
            let n = r.peers.len() as i64;
            if n > 0 {
                *por_inquilino.entry(r.tenant).or_default() += n;
            }
        }
        let meu = por_inquilino.get(&Some(tenant)).copied().unwrap_or(0);
        let activos = por_inquilino.len() as i64 + i64::from(meu == 0);
        (meu, activos)
    }

    pub fn broadcast_hosts(&self, room_id: Uuid, msg: ServerMsg) {
        if let Some(bus) = &self.bus {
            let bus = bus.clone();
            let msg_clone = msg.clone();
            tokio::spawn(async move {
                bus.publish_signaling(
                    room_id,
                    &crate::pubsub::RedisRoomEvent::BroadcastHosts {
                        node_id: *crate::pubsub::NODE_ID,
                        msg: msg_clone,
                    },
                )
                .await;
            });
        }
        self.broadcast_hosts_local(room_id, msg)
    }

    pub fn broadcast_hosts_local(&self, room_id: Uuid, msg: ServerMsg) {
        if let Some(room) = self.rooms.get(&room_id) {
            for peer in room.peers.values().filter(|p| p.is_host) {
                let _ = peer.tx.send(msg.clone());
            }
        }
    }

    /// Para quem decide sobre a sala de espera (anfitrião e co-anfitriões).
    pub fn broadcast_admitters(&self, room_id: Uuid, msg: ServerMsg) {
        if let Some(bus) = &self.bus {
            let bus = bus.clone();
            let msg_clone = msg.clone();
            tokio::spawn(async move {
                bus.publish_signaling(
                    room_id,
                    &crate::pubsub::RedisRoomEvent::BroadcastAdmitters {
                        node_id: *crate::pubsub::NODE_ID,
                        msg: msg_clone,
                    },
                )
                .await;
            });
        }
        self.broadcast_admitters_local(room_id, msg)
    }

    pub fn broadcast_admitters_local(&self, room_id: Uuid, msg: ServerMsg) {
        if let Some(room) = self.rooms.get(&room_id) {
            for peer in room.peers.values().filter(|p| p.admits()) {
                let _ = peer.tx.send(msg.clone());
            }
        }
    }

    /// Conta do participante (para persistir um papel). `None` se não está na sala.
    pub fn user_id_of(&self, room_id: Uuid, peer_id: Uuid) -> Option<Uuid> {
        self.rooms
            .get(&room_id)
            .and_then(|r| r.peers.get(&peer_id).map(|p| p.user_id))
    }

    /// Para quem NÃO é anfitrião (par do `broadcast_hosts`, sem sobreposição —
    /// é assim que anfitriões e participantes recebem vistas diferentes do
    /// mesmo estado sem a ordem de chegada decidir qual fica).
    pub fn broadcast_non_hosts(&self, room_id: Uuid, msg: ServerMsg) {
        if let Some(bus) = &self.bus {
            let bus = bus.clone();
            let msg_clone = msg.clone();
            tokio::spawn(async move {
                bus.publish_signaling(
                    room_id,
                    &crate::pubsub::RedisRoomEvent::BroadcastNonHosts {
                        node_id: *crate::pubsub::NODE_ID,
                        msg: msg_clone,
                    },
                )
                .await;
            });
        }
        self.broadcast_non_hosts_local(room_id, msg)
    }

    pub fn broadcast_non_hosts_local(&self, room_id: Uuid, msg: ServerMsg) {
        if let Some(room) = self.rooms.get(&room_id) {
            for peer in room.peers.values().filter(|p| !p.is_host) {
                let _ = peer.tx.send(msg.clone());
            }
        }
    }

    /// Lista (peer_id, é_anfitrião) dos presentes na sala.
    /// Roster com usernames — identidade estável entre salas (o peer_id muda
    /// a cada ligação, o username não).
    pub fn roster_named(&self, room_id: Uuid) -> Vec<(Uuid, String, bool)> {
        self.rooms
            .get(&room_id)
            .map(|r| {
                r.peers
                    .iter()
                    .map(|(id, p)| (*id, p.username.clone(), p.is_host))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn roster(&self, room_id: Uuid) -> Vec<(Uuid, bool)> {
        self.rooms
            .get(&room_id)
            .map(|room| room.peers.iter().map(|(id, p)| (*id, p.is_host)).collect())
            .unwrap_or_default()
    }

    pub fn username_of(&self, room_id: Uuid, peer_id: Uuid) -> Option<String> {
        self.rooms
            .get(&room_id)
            .and_then(|room| room.peers.get(&peer_id).map(|p| p.username.clone()))
    }

    /// Sala bloqueada? (usado no join para forçar sala de espera)
    pub fn is_locked(&self, room_id: Uuid) -> bool {
        self.rooms.get(&room_id).map(|r| r.locked).unwrap_or(false)
    }

    pub fn has_peer(&self, room_id: Uuid, peer_id: Uuid) -> bool {
        self.rooms
            .get(&room_id)
            .map(|r| r.peers.contains_key(&peer_id))
            .unwrap_or(false)
    }

    /// IDs de utilizadores actualmente na sala (para o cron de auto-ring).
    pub fn users_in_room(&self, room_id: Uuid) -> std::collections::HashSet<Uuid> {
        self.rooms
            .get(&room_id)
            .map(|room| room.peers.values().map(|p| p.user_id).collect())
            .unwrap_or_default()
    }

    /// Difunde as definições runtime a todos os presentes.
    pub fn broadcast_settings(&self, room_id: Uuid) {
        if let Some(room) = self.rooms.get(&room_id) {
            let msg = room.settings_view().to_msg();
            for peer in room.peers.values() {
                let _ = peer.tx.send(msg.clone());
            }
        }
    }

    fn polls_view(&self, room_id: Uuid) -> Vec<PollView> {
        self.rooms
            .get(&room_id)
            .map(|r| {
                r.polls
                    .iter()
                    .map(|p| {
                        let mut counts = vec![0u32; p.options.len()];
                        for opt in p.votes.values() {
                            if let Some(c) = counts.get_mut(*opt) {
                                *c += 1;
                            }
                        }
                        let (total_right, total_wrong) = match (p.open, p.correct) {
                            (false, Some(c)) => {
                                let right = p.votes.values().filter(|&&v| v == c).count() as u32;
                                (right, p.votes.len() as u32 - right)
                            }
                            _ => (0, 0),
                        };
                        PollView {
                            id: p.id,
                            question: p.question.clone(),
                            options: p.options.clone(),
                            counts,
                            open: p.open,
                            by: p.by.clone(),
                            // A resposta certa só sai do servidor após o fecho.
                            correct: if p.open { None } else { p.correct },
                            ends_at: p.ends_at,
                            total_right,
                            total_wrong,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn qa_view(&self, room_id: Uuid) -> Vec<QaView> {
        self.qa_view_for(room_id, true)
    }

    /// Vista do Q&A para um público: os anfitriões veem as escondidas (com a
    /// marca), os outros não as recebem de todo — esconder na interface não
    /// esconde nada a quem lê o socket.
    pub fn qa_view_for(&self, room_id: Uuid, host: bool) -> Vec<QaView> {
        self.rooms
            .get(&room_id)
            .map(|r| {
                let mut qs: Vec<QaView> = r
                    .questions
                    .iter()
                    .filter(|q| host || !q.hidden)
                    .map(|q| QaView {
                        id: q.id,
                        text: q.text.clone(),
                        by: q.by.clone(),
                        upvotes: q.upvotes.len() as u32,
                        answered: q.answered,
                        hidden: q.hidden,
                        spotlight: q.spotlight,
                    })
                    .collect();
                // Não respondidas primeiro, depois por votos.
                qs.sort_by(|a, b| a.answered.cmp(&b.answered).then(b.upvotes.cmp(&a.upvotes)));
                qs
            })
            .unwrap_or_default()
    }

    /// Fecha uma sondagem (só anfitrião) e devolve o snapshot final — usado
    /// pela camada async para persistir o resultado no meeting da sala.
    pub(crate) fn close_poll(&self, room_id: Uuid, peer_id: Uuid, poll: Uuid) -> Option<PollState> {
        if !self.is_host(room_id, peer_id) {
            return None;
        }
        let snap = self.rooms.get_mut(&room_id).and_then(|mut r| {
            r.polls.iter_mut().find(|p| p.id == poll).map(|p| {
                p.open = false;
                p.clone()
            })
        });
        if snap.is_some() {
            self.broadcast_polls(room_id);
        }
        snap
    }

    pub(crate) fn broadcast_polls(&self, room_id: Uuid) {
        let msg = ServerMsg::Polls {
            polls: self.polls_view(room_id),
        };
        self.broadcast_all(room_id, msg);
    }

    pub(crate) fn broadcast_qa(&self, room_id: Uuid) {
        self.broadcast_hosts(
            room_id,
            ServerMsg::Qa {
                questions: self.qa_view_for(room_id, true),
            },
        );
        self.broadcast_non_hosts(
            room_id,
            ServerMsg::Qa {
                questions: self.qa_view_for(room_id, false),
            },
        );
    }

    /// Estado das ferramentas (para quem entra a meio).
    pub fn tools_snapshot(&self, room_id: Uuid) -> (Vec<PollView>, Vec<QaView>, Option<i64>) {
        let timer = self.rooms.get(&room_id).and_then(|r| r.timer_ends_at);
        (self.polls_view(room_id), self.qa_view(room_id), timer)
    }

    /// Traços atuais do quadro branco (para quem entra a meio).
    pub fn wb_snapshot(&self, room_id: Uuid) -> Vec<WbStrokeData> {
        self.rooms
            .get(&room_id)
            .map(|r| r.wb_strokes.clone())
            .unwrap_or_default()
    }

    /// Definições atuais (para enviar a quem acabou de entrar).
    ///
    /// Devolve a struct e não um tuplo: já eram dois campos, passaram a quatro,
    /// e um tuplo de quatro booleanos é uma troca de posição à espera de
    /// acontecer — `(locked, host_share_only, chat_on, allow_unmute)` lido ao
    /// contrário compila na mesma e fecha o chat quando queria bloquear a sala.
    pub fn settings_of(&self, room_id: Uuid) -> RoomSettingsView {
        self.rooms
            .get(&room_id)
            .map(|r| r.settings_view())
            .unwrap_or_default()
    }

    /// O peer tem autorização do anfitrião para partilhar o ecrã?
    pub(crate) fn share_allowed(&self, room_id: Uuid, peer_id: Uuid) -> bool {
        self.rooms
            .get(&room_id)
            .map(|r| r.share_grants.contains(&peer_id))
            .unwrap_or(false)
    }

    /// Regista quem está a apresentar (para controlo remoto e wb-open).
    pub(crate) fn set_presenter(&self, room_id: Uuid, peer_id: Uuid, on: bool) {
        if let Some(mut room) = self.rooms.get_mut(&room_id) {
            if on {
                room.presenter = Some(peer_id);
            } else if room.presenter == Some(peer_id) {
                room.presenter = None;
            }
        }
    }

    pub(crate) fn is_host(&self, room_id: Uuid, peer_id: Uuid) -> bool {
        self.rooms
            .get(&room_id)
            .and_then(|room| room.peers.get(&peer_id).map(|p| p.is_host))
            .unwrap_or(false)
    }

    /// Este lugar é de um convidado sem conta (`guests.rs`)?
    pub fn is_guest(&self, room_id: Uuid, peer_id: Uuid) -> bool {
        self.rooms
            .get(&room_id)
            .and_then(|room| room.peers.get(&peer_id).map(|p| p.is_guest))
            .unwrap_or(false)
    }

    /// Só o anfitrião muda papéis, e nunca o seu nem o de outro anfitrião.
    fn set_role(&self, room_id: Uuid, by: Uuid, to: Uuid, role: Role) {
        if role == Role::Host || to == by || !self.is_host(room_id, by) {
            return;
        }
        let resultado = self.rooms.get_mut(&room_id).and_then(|mut r| {
            let alvo = r.peers.get_mut(&to)?;
            if alvo.is_host {
                return None;
            }
            // Um convidado sem conta pode ir a palco (`speaker`, `broadcast`),
            // mas não ganha o poder de admitir.
            if alvo.is_guest && role == Role::Cohost {
                return None;
            }
            let passou_a_admitir = !alvo.admits() && role == Role::Cohost;
            alvo.role = role;
            let can_admit = alvo.admits();
            // Quem passa a admitir recebe a fila que já lá está: sem isto só
            // via quem chegasse DEPOIS da promoção.
            let fila: Vec<ServerMsg> = if passou_a_admitir {
                r.waiting
                    .iter()
                    .map(|(id, w)| ServerMsg::WaitingJoin {
                        peer: r.waiting_info(*id, w),
                    })
                    .collect()
            } else {
                vec![]
            };
            Some((can_admit, fila))
        });
        if let Some((can_admit, fila)) = resultado {
            // Num webinar, o papel decide quem publica (A-09): promover a
            // orador põe em palco, despromover tira — no SFU, não só no ecrã.
            if self.is_broadcast(room_id) {
                if let Some(palco) = self.stage.get() {
                    palco.set_on_stage(room_id, to, em_palco(role));
                }
            }
            self.broadcast_all(
                room_id,
                ServerMsg::PeerRole {
                    peer_id: to,
                    role,
                    can_admit,
                },
            );
            for m in fila {
                self.send_to(room_id, to, m);
            }
        }
    }

    /// Estado AO VIVO da sala — o ponto de entrada do módulo de emissão.
    ///
    /// Contrato:
    /// - chama-se ao ARRANCAR (`on: true`), a cada mudança de estado de um
    ///   destino, e ao PARAR (`on: false`);
    /// - `destinations` leva só rótulo e estado — NUNCA URL nem chave;
    /// - `since` pode vir `None`: ao ligar, o servidor mantém o `since` que já
    ///   tinha (actualização de estado) ou carimba agora (arranque);
    /// - difunde `ServerMsg::Live` a toda a sala e guarda o estado para quem
    ///   entra depois; numa sala que não existe neste nó não faz nada.
    ///
    /// Devolve o estado efectivamente guardado (`None` se a sala não existe).
    pub fn set_live(&self, room_id: Uuid, info: LiveInfo) -> Option<LiveInfo> {
        let guardado = {
            let mut room = self.rooms.get_mut(&room_id)?;
            let mut info = info;
            info.destinations.truncate(LIVE_DESTINATIONS_CAP);
            for d in &mut info.destinations {
                d.label = d.label.chars().take(60).collect();
                d.state = d.state.chars().take(24).collect();
            }
            if info.on {
                let anterior = room.live.as_ref().filter(|l| l.on).and_then(|l| l.since);
                info.since = info.since.or(anterior).or_else(|| Some(now_ms()));
            } else {
                info.since = None;
            }
            room.live = Some(info.clone());
            info
        };
        self.broadcast_all(
            room_id,
            ServerMsg::Live {
                on: guardado.on,
                destinations: guardado.destinations.clone(),
                since: guardado.since,
            },
        );
        Some(guardado)
    }

    /// O que quem entra a meio tem de receber sobre destaque e emissão.
    pub fn join_snapshot(&self, room_id: Uuid) -> Vec<ServerMsg> {
        let Some(r) = self.rooms.get(&room_id) else {
            return vec![];
        };
        let mut v = Vec::new();
        if r.spotlight.is_some() {
            v.push(ServerMsg::Spotlight { peer: r.spotlight });
        }
        if let Some(l) = r.live.as_ref().filter(|l| l.on) {
            v.push(ServerMsg::Live {
                on: true,
                destinations: l.destinations.clone(),
                since: l.since,
            });
        }
        if r.wb_extra_pages > 0 || r.wb_page > 0 {
            v.push(ServerMsg::WbPages {
                count: r.wb_pages(),
                current: r.wb_page,
            });
        }
        if r.wb_restricted {
            v.push(ServerMsg::WbWriters {
                restricted: true,
                writers: r.wb_writers.iter().copied().collect(),
            });
        }
        let de_fora = r.peers.values().any(|p| p.seat.outside_app());
        drop(r);
        // Canais (ADR-0010): com alguém de fora da app, quem entra recebe logo
        // o «N na sala · M fora da app» em vez de o calcular dos crachás.
        if de_fora {
            v.push(self.channel_summary(room_id));
        }
        v
    }

    /// Define a sala de espera a partir do token do dono — só se ninguém a
    /// tiver definido antes (o valor de runtime do anfitrião ganha).
    pub fn init_waiting_room(&self, room_id: Uuid, on: bool) {
        if let Some(mut r) = self.rooms.get_mut(&room_id) {
            if r.waiting_room.is_none() {
                r.waiting_room = Some(on);
            }
        }
    }

    /// Valor de runtime da sala de espera, se definido.
    pub fn waiting_room_of(&self, room_id: Uuid) -> Option<bool> {
        self.rooms.get(&room_id).and_then(|r| r.waiting_room)
    }

    /// A pessoa com esta CONTA está na sala e pode admitir?
    pub fn user_admits(&self, room_id: Uuid, user_id: Uuid) -> bool {
        self.rooms.get(&room_id).is_some_and(|r| {
            r.peers
                .values()
                .any(|p| p.user_id == user_id && p.disconnected_at.is_none() && p.admits())
        })
    }

    pub fn room_size(&self, room_id: Uuid) -> usize {
        self.rooms.get(&room_id).map(|r| r.peers.len()).unwrap_or(0)
    }

    /// Routes one client message. Returns `false` when the peer asked to leave.
    pub fn handle(
        &self,
        room_id: Uuid,
        peer_id: Uuid,
        msg: ClientMsg,
        bus: Option<&std::sync::Arc<crate::pubsub::PubSubBus>>,
    ) -> bool {
        // Mensagens de quem já não está na sala (ex.: expulso) são ignoradas.
        let in_room = self.username_of(room_id, peer_id).is_some();
        match msg {
            ClientMsg::Leave => return false,
            _ if !in_room => return true,
            ClientMsg::Offer { to, sdp } => {
                self.send_to(room_id, to, ServerMsg::Offer { from: peer_id, sdp });
            }
            ClientMsg::Answer { to, sdp } => {
                self.send_to(room_id, to, ServerMsg::Answer { from: peer_id, sdp });
            }
            ClientMsg::Ice { to, candidate } => {
                self.send_to(
                    room_id,
                    to,
                    ServerMsg::Ice {
                        from: peer_id,
                        candidate,
                    },
                );
            }
            ClientMsg::RemoteControl {
                to,
                action,
                payload,
            } => {
                // Controlo remoto só existe sobre a tela partilhada: pedidos a
                // quem não está a apresentar são descartados (respostas passam).
                if action == "request" {
                    let target_presenting = self
                        .rooms
                        .get(&room_id)
                        .map(|r| r.presenter == Some(to))
                        .unwrap_or(false);
                    if !target_presenting {
                        return true;
                    }
                }
                self.send_to(
                    room_id,
                    to,
                    ServerMsg::RemoteControl {
                        from: peer_id,
                        action,
                        payload,
                    },
                );
            }
            ClientMsg::ShareGrant { to, allowed } => {
                if self.is_host(room_id, peer_id) {
                    if let Some(mut room) = self.rooms.get_mut(&room_id) {
                        if allowed {
                            room.share_grants.insert(to);
                        } else {
                            room.share_grants.remove(&to);
                        }
                    }
                    self.send_to(room_id, to, ServerMsg::ShareGranted { allowed });
                }
            }
            ClientMsg::ShareRequest => {
                // Com "só o anfitrião partilha", os pedidos são recusados logo.
                let blocked = self
                    .rooms
                    .get(&room_id)
                    .map(|r| r.host_share_only)
                    .unwrap_or(false);
                if blocked {
                    self.send_to(room_id, peer_id, ServerMsg::ShareGranted { allowed: false });
                } else {
                    let username = self
                        .username_of(room_id, peer_id)
                        .unwrap_or_else(|| "?".into());
                    self.broadcast_hosts(
                        room_id,
                        ServerMsg::ShareRequest {
                            from: peer_id,
                            username,
                        },
                    );
                }
            }
            ClientMsg::WbOpen => {
                // Só o apresentador atual (ou o anfitrião) abre o quadro a todos.
                let is_presenter = self
                    .rooms
                    .get(&room_id)
                    .map(|r| r.presenter == Some(peer_id))
                    .unwrap_or(false);
                if is_presenter || self.is_host(room_id, peer_id) {
                    let by = self
                        .username_of(room_id, peer_id)
                        .unwrap_or_else(|| "?".into());
                    self.broadcast(room_id, peer_id, ServerMsg::WbOpen { by });
                }
            }
            ClientMsg::Chat {
                text,
                reply_to,
                client_id,
                to,
            } => {
                if text.is_empty() || text.len() > 4000 {
                    return true;
                }
                if client_id.as_ref().is_some_and(|c| c.len() > 64) {
                    return true;
                }
                // O chat fechado é imposto AQUI, não no cliente (R92). Esconder
                // a caixa de texto não impede ninguém de enviar a mensagem pelo
                // socket — é a mesma razão pela qual os controlos de anfitrião
                // se validam no servidor desde sempre (invariante 8 do
                // AGENTS.md). O anfitrião continua a poder falar: fechar o chat
                // é para os outros, e um moderador sem voz não modera nada. A
                // conversa directa obedece à MESMA regra.
                if self
                    .rooms
                    .get(&room_id)
                    .map(|r| r.chat_blocked)
                    .unwrap_or(false)
                    && !self.is_host(room_id, peer_id)
                {
                    return true;
                }
                let text = crate::dlp::censor(&text);
                let id = Uuid::new_v4();
                let at = now_ms();
                let erro = |hub: &Self, message: &str| {
                    hub.send_to_local(
                        room_id,
                        peer_id,
                        ServerMsg::Error {
                            message: message.into(),
                        },
                    );
                };
                // Regista a mensagem como recente (fios e reacções só se
                // aceitam sobre estas), valida o fio e resolve o destinatário
                // de uma conversa directa, tudo sob o mesmo lock.
                enum Destino {
                    Publica,
                    Privada {
                        peer: Uuid,
                        user: Uuid,
                        nome: String,
                    },
                }
                let resolvido: Result<(Uuid, String, Destino), &'static str> = {
                    let Some(mut room) = self.rooms.get_mut(&room_id) else {
                        return true;
                    };
                    let Some((user_id, username)) = room
                        .peers
                        .get(&peer_id)
                        .map(|p| (p.user_id, p.username.clone()))
                    else {
                        return true;
                    };
                    let par_da_mae = reply_to.and_then(|r| room.chat_private.get(&r).copied());
                    if reply_to.is_some_and(|r| !room.chat_recent.contains(&r)) {
                        Err("chat: a mensagem a que respondes já não está disponível")
                    } else if par_da_mae.is_some_and(|(de, para)| user_id != de && user_id != para)
                    {
                        // Uma privada alheia não se revela a quem responde: a
                        // mesma resposta que a de um id que não existe.
                        Err("chat: a mensagem a que respondes já não está disponível")
                    } else {
                        // Responder a uma privada continua privado para o mesmo par.
                        let alvo_conta = match (to, par_da_mae) {
                            (Some(peer), _) => room
                                .peers
                                .get(&peer)
                                .map(|p| (peer, p.user_id, p.username.clone()))
                                .ok_or("chat: essa pessoa já não está na sala"),
                            (None, Some((de, para))) => {
                                let outra = if user_id == de { para } else { de };
                                room.peers
                                    .iter()
                                    .find(|(_, p)| p.user_id == outra)
                                    .map(|(id, p)| (*id, p.user_id, p.username.clone()))
                                    .ok_or("chat: essa pessoa já não está na sala")
                            }
                            (None, None) => Ok((Uuid::nil(), Uuid::nil(), String::new())),
                        };
                        match alvo_conta {
                            Err(e) => Err(e),
                            Ok((peer, _, _)) if peer == peer_id => {
                                Err("chat: não podes mandar uma mensagem privada a ti")
                            }
                            // Um fio privado não muda de par a meio.
                            Ok((_, user, _))
                                if par_da_mae.is_some_and(|(de, para)| {
                                    !([de, para].contains(&user_id) && [de, para].contains(&user))
                                }) =>
                            {
                                Err("chat: essa resposta é privada entre outras duas pessoas")
                            }
                            Ok((peer, user, nome)) => {
                                room.chat_recent.push_back(id);
                                while room.chat_recent.len() > CHAT_RECENT_CAP {
                                    if let Some(velha) = room.chat_recent.pop_front() {
                                        room.chat_reactions.remove(&velha);
                                        room.chat_private.remove(&velha);
                                    }
                                }
                                if peer.is_nil() {
                                    Ok((user_id, username, Destino::Publica))
                                } else {
                                    room.chat_private.insert(id, (user_id, user));
                                    Ok((user_id, username, Destino::Privada { peer, user, nome }))
                                }
                            }
                        }
                    }
                };
                let (user_id, username, destino) = match resolvido {
                    Ok(r) => r,
                    Err(e) => {
                        erro(self, e);
                        return true;
                    }
                };
                let (to_user_id, to_username) = match &destino {
                    Destino::Privada { user, nome, .. } => (Some(*user), Some(nome.clone())),
                    Destino::Publica => (None, None),
                };
                if let Some(store) = &self.chat_store {
                    store.write(crate::room_chat::ChatWrite::Message {
                        id,
                        room_id,
                        user_id,
                        username: username.clone(),
                        text: text.clone(),
                        parent_id: reply_to,
                        at,
                        to_user_id,
                        to_username: to_username.clone(),
                    });
                }
                if let Some(client_id) = client_id {
                    self.send_to_local(room_id, peer_id, ServerMsg::ChatSent { client_id, id, at });
                }
                match destino {
                    Destino::Publica => self.broadcast(
                        room_id,
                        peer_id,
                        ServerMsg::Chat {
                            from: peer_id,
                            username,
                            text,
                            id,
                            at,
                            reply_to,
                            to: None,
                            to_username: None,
                        },
                    ),
                    // NUNCA `broadcast`: vai só a quem a recebe.
                    Destino::Privada { peer, nome, .. } => {
                        self.send_to(
                            room_id,
                            peer,
                            ServerMsg::Chat {
                                from: peer_id,
                                username,
                                text,
                                id,
                                at,
                                reply_to,
                                to: Some(peer),
                                to_username: Some(nome),
                            },
                        );
                    }
                }
            }
            ClientMsg::ChatReact { id, emoji } => {
                if emoji.is_empty() || emoji.chars().count() > 4 {
                    return true;
                }
                // Reagir é falar: com o chat fechado, só o anfitrião reage.
                let resultado = {
                    let Some(mut room) = self.rooms.get_mut(&room_id) else {
                        return true;
                    };
                    let Some((user_id, host)) =
                        room.peers.get(&peer_id).map(|p| (p.user_id, p.is_host))
                    else {
                        return true;
                    };
                    if room.chat_blocked && !host {
                        return true;
                    }
                    if !room.chat_recent.contains(&id) {
                        return true;
                    }
                    let par = room.chat_private.get(&id).copied();
                    if par.is_some_and(|(de, para)| user_id != de && user_id != para) {
                        return true;
                    }
                    let mapa = room.chat_reactions.entry(id).or_default();
                    if !mapa.contains_key(&emoji) && mapa.len() >= CHAT_REACTION_KINDS_CAP {
                        return true;
                    }
                    let contas = mapa.entry(emoji.clone()).or_default();
                    let on = contas.insert(user_id);
                    if !on {
                        contas.remove(&user_id);
                    }
                    mapa.retain(|_, c| !c.is_empty());
                    let counts: std::collections::BTreeMap<String, u32> = mapa
                        .iter()
                        .map(|(e, c)| (e.clone(), c.len() as u32))
                        .collect();
                    // As reacções de uma privada só vão ao par (os peers dessas contas).
                    let destinos: Option<Vec<Uuid>> = par.map(|(de, para)| {
                        room.peers
                            .iter()
                            .filter(|(_, p)| p.user_id == de || p.user_id == para)
                            .map(|(id, _)| *id)
                            .collect()
                    });
                    (user_id, on, counts, destinos)
                };
                let (user_id, on, counts, destinos) = resultado;
                if let Some(store) = &self.chat_store {
                    store.write(crate::room_chat::ChatWrite::Reaction {
                        message_id: id,
                        user_id,
                        emoji,
                        on,
                    });
                }
                match destinos {
                    Some(peers) => {
                        for p in peers {
                            self.send_to(
                                room_id,
                                p,
                                ServerMsg::ChatReactions {
                                    id,
                                    counts: counts.clone(),
                                },
                            );
                        }
                    }
                    None => self.broadcast_all(room_id, ServerMsg::ChatReactions { id, counts }),
                }
            }
            ClientMsg::Reaction { emoji } => {
                // Só emojis curtos — nada de spam de texto por aqui.
                if emoji.is_empty() || emoji.chars().count() > 4 {
                    return true;
                }
                let username = self
                    .username_of(room_id, peer_id)
                    .unwrap_or_else(|| "?".into());
                self.broadcast(
                    room_id,
                    peer_id,
                    ServerMsg::Reaction {
                        from: peer_id,
                        username,
                        emoji,
                    },
                );
            }
            ClientMsg::Hand { raised } => {
                if let Some(mut room) = self.rooms.get_mut(&room_id) {
                    if let Some(p) = room.peers.get_mut(&peer_id) {
                        p.hand = raised;
                    }
                }
                self.broadcast(
                    room_id,
                    peer_id,
                    ServerMsg::Hand {
                        from: peer_id,
                        raised,
                    },
                );
            }
            ClientMsg::Media { cam, mic } => {
                if let Some(mut room) = self.rooms.get_mut(&room_id) {
                    if let Some(p) = room.peers.get_mut(&peer_id) {
                        p.cam_on = cam;
                        p.mic_on = mic;
                    }
                }
                self.broadcast(
                    room_id,
                    peer_id,
                    ServerMsg::Media {
                        from: peer_id,
                        cam,
                        mic,
                    },
                );
            }
            ClientMsg::Recording { active } => {
                let username = self
                    .username_of(room_id, peer_id)
                    .unwrap_or_else(|| "?".into());
                self.broadcast(
                    room_id,
                    peer_id,
                    ServerMsg::Recording {
                        from: peer_id,
                        username,
                        active,
                    },
                );
            }
            ClientMsg::Transcript { text, engine, lang } => {
                // Frase final da fala do próprio microfone — difunde aos outros
                // para montarem a transcrição partilhada, legendada por orador.
                if text.is_empty() || text.len() > 4000 {
                    return true;
                }
                if self.recusa_motor(room_id, peer_id, engine.as_deref()) {
                    return true;
                }
                // Limpeza: PII (DLP) + máscara de palavrões antes de difundir.
                let text = crate::dlp::clean_caption(&text);
                // A DOBRAGEM diz esta frase nas línguas activas da sala
                // (ADR-0030) — e di-la **já limpa**: o que o DLP mascarou na
                // legenda fica mascarado na voz. É por isto que a dobragem
                // entra aqui e não num ASR próprio.
                // Uma etiqueta de língua são poucos caracteres; o que não o for
                // trata-se como não declarado, e nunca se difunde.
                let lang = lang.filter(|l| (2..=16).contains(&l.len()) && l.is_ascii());
                if let Some(d) = self.dub.get() {
                    d.say(room_id, &text, lang.as_deref());
                }
                let username = self
                    .username_of(room_id, peer_id)
                    .unwrap_or_else(|| "?".into());
                self.broadcast(
                    room_id,
                    peer_id,
                    ServerMsg::Transcript {
                        from: peer_id,
                        username,
                        text,
                        lang,
                    },
                );
            }
            ClientMsg::TranscriptInterim { text, engine } => {
                // Legenda ao vivo (parcial): difunde já para a legenda dos outros
                // acompanhar em tempo real, sem esperar pelo fim da frase. Não
                // persiste na ata (efémera; é substituída pela final).
                if text.is_empty() || text.len() > 4000 {
                    return true;
                }
                // Fan-out O(n²): cada cliente transcreve o PRÓPRIO microfone e
                // difunde, logo n emissores × n destinatários. A 4 msg/s por
                // cliente, uma sala de 30 gerava ~3500 msg/s a sair de um só
                // nó — cada uma a provocar um `setState` em todos os browsers.
                // Duas travagens: numa sala grande as parciais deixam de valer
                // o custo (a legenda FINAL chega na mesma), e um limite por
                // emissor impede um cliente rápido de dominar o canal.
                if self.peer_count(room_id) > INTERIM_MAX_ROOM {
                    return true;
                }
                if !self.allow_interim(room_id, peer_id) {
                    return true;
                }
                if self.recusa_motor(room_id, peer_id, engine.as_deref()) {
                    return true;
                }
                let text = crate::dlp::clean_caption(&text);
                let username = self
                    .username_of(room_id, peer_id)
                    .unwrap_or_else(|| "?".into());
                self.broadcast(
                    room_id,
                    peer_id,
                    ServerMsg::TranscriptInterim {
                        from: peer_id,
                        username,
                        text,
                    },
                );
            }
            ClientMsg::TranscriptionToggle { on } => {
                // Só o anfitrião controla a transcrição partilhada; difunde a
                // todos (incl. quem envia) para começarem/pararem de captar.
                if self.is_host(room_id, peer_id) {
                    let by = self
                        .username_of(room_id, peer_id)
                        .unwrap_or_else(|| "?".into());
                    self.broadcast_all(room_id, ServerMsg::Transcription { on, by });
                }
            }
            ClientMsg::RoomLock { locked } => {
                if self.is_host(room_id, peer_id) {
                    if let Some(mut room) = self.rooms.get_mut(&room_id) {
                        room.locked = locked;
                    }
                    self.broadcast_settings(room_id);
                }
            }
            ClientMsg::HostShareOnly { on } => {
                if self.is_host(room_id, peer_id) {
                    if let Some(mut room) = self.rooms.get_mut(&room_id) {
                        room.host_share_only = on;
                    }
                    self.broadcast_settings(room_id);
                }
            }
            // Ferramentas de colaboração (sondagens, Q&A, temporizador, quadro
            // branco) — contexto próprio, extraído para room_tools.rs (Arq #3).
            m @ (ClientMsg::PollCreate { .. }
            | ClientMsg::PollVote { .. }
            | ClientMsg::PollClose { .. }
            | ClientMsg::QaAsk { .. }
            | ClientMsg::QaUpvote { .. }
            | ClientMsg::QaAnswered { .. }
            | ClientMsg::TimerSet { .. }
            | ClientMsg::WbStroke { .. }
            | ClientMsg::WbClear
            | ClientMsg::WbClose
            | ClientMsg::TimerClear
            | ClientMsg::QaHide { .. }
            | ClientMsg::QaSpotlight { .. }
            | ClientMsg::WbErase { .. }
            | ClientMsg::WbTransform { .. }
            | ClientMsg::WbUpdate { .. }
            | ClientMsg::WbCursor { .. }
            | ClientMsg::WbAddPage
            | ClientMsg::WbPage { .. }
            | ClientMsg::WbLock { .. }
            | ClientMsg::WbGrant { .. }) => self.handle_tool_msg(room_id, peer_id, m, bus),
            ClientMsg::Admit { to } => self.decide_waiting(room_id, peer_id, to, true),
            ClientMsg::AdmitAll => {
                self.admit_all(room_id, peer_id);
            }
            ClientMsg::SetRole { to, role } => self.set_role(room_id, peer_id, to, role),
            ClientMsg::Spotlight { peer } => {
                if !self.is_host(room_id, peer_id) {
                    return true;
                }
                let mut anterior = None;
                let mudou = self
                    .rooms
                    .get_mut(&room_id)
                    .map(|mut r| {
                        if peer.is_some_and(|p| !r.peers.contains_key(&p)) {
                            return false;
                        }
                        anterior = r.spotlight;
                        r.spotlight = peer;
                        true
                    })
                    .unwrap_or(false);
                if mudou {
                    self.broadcast_all(room_id, ServerMsg::Spotlight { peer });
                    // E vale de facto: o SFU deixa de poder suprimir quem está
                    // destacado, e o anterior volta ao top-N (R225). Sem isto,
                    // numa sala de cinco ou mais o anfitrião destacava alguém e
                    // o servidor continuava a calá-lo.
                    if let Some(st) = self.stage.get() {
                        if let Some(antigo) = anterior {
                            if Some(antigo) != peer {
                                st.set_pinned(room_id, antigo, false);
                            }
                        }
                        if let Some(novo) = peer {
                            st.set_pinned(room_id, novo, true);
                        }
                    }
                    // Quem vem de fora da app leva o crachá de palco: a sala vê
                    // porque é que aquela pessoa nunca é suprimida.
                    if let Some(novo) = peer {
                        if self.seat_of(room_id, novo).is_some_and(|s| s.outside_app()) {
                            self.update_external(room_id, novo, |seat, _, _| seat.on_stage = true);
                        }
                    }
                    if let Some(antigo) = anterior {
                        if Some(antigo) != peer
                            && self
                                .seat_of(room_id, antigo)
                                .is_some_and(|s| s.outside_app())
                        {
                            self.update_external(room_id, antigo, |seat, _, _| {
                                seat.on_stage = false
                            });
                        }
                    }
                }
            }
            ClientMsg::WaitingRoom { on } => {
                if self.is_host(room_id, peer_id) {
                    if let Some(mut room) = self.rooms.get_mut(&room_id) {
                        room.waiting_room = Some(on);
                    }
                    self.broadcast_settings(room_id);
                }
            }
            ClientMsg::Deny { to } => self.decide_waiting(room_id, peer_id, to, false),
            ClientMsg::ForceMute { to } => {
                if self.is_host(room_id, peer_id) {
                    self.send_to(room_id, to, ServerMsg::ForceMuted);
                    // Quem vem de fora da app não tem cliente para honrar a
                    // mensagem acima: impõe-se na perna (R224). O crachá do
                    // microfone acompanha, senão a sala vê-o a falar calado.
                    if self.seat_of(room_id, to).is_some_and(|s| s.outside_app()) {
                        if let Some(p) = self.phone.get() {
                            p.set_muted(to, true);
                        }
                        self.update_external(room_id, to, |_, _, mic| *mic = false);
                    }
                }
            }
            ClientMsg::ForceCam { to } => {
                if self.is_host(room_id, peer_id) {
                    self.send_to(room_id, to, ServerMsg::ForceCamOff);
                }
            }
            ClientMsg::Tally { to, live } => {
                if self.is_host(room_id, peer_id) {
                    self.send_to(room_id, to, ServerMsg::Tally { live });
                }
            }
            ClientMsg::MuteAll { allow_unmute } => {
                if self.is_host(room_id, peer_id) {
                    // O estado fica na SALA e não só na mensagem: quem entrar
                    // depois de um «silenciar todos sem voltar a ligar» tem de
                    // apanhar a regra, senão entra com microfone aberto numa
                    // sala que o anfitrião julgava fechada.
                    if let Some(mut room) = self.rooms.get_mut(&room_id) {
                        room.unmute_blocked = !allow_unmute;
                    }
                    self.broadcast_all(
                        room_id,
                        ServerMsg::MutedAll {
                            by: peer_id,
                            allow_unmute,
                        },
                    );
                    self.broadcast_settings(room_id);
                }
            }
            ClientMsg::ChatToggle { on } => {
                if self.is_host(room_id, peer_id) {
                    if let Some(mut room) = self.rooms.get_mut(&room_id) {
                        room.chat_blocked = !on;
                    }
                    self.broadcast_settings(room_id);
                }
            }
            ClientMsg::TransferHost { to } => {
                // Só quem É anfitrião pode passar o papel, e não a si próprio.
                // A troca é ATÓMICA sob o mesmo lock: sem isso havia um
                // instante com dois anfitriões, ou com nenhum — e «nenhum» numa
                // sala com sala de espera activa tranca lá toda a gente.
                if !self.is_host(room_id, peer_id) || to == peer_id {
                    return true;
                }
                let trocou = self
                    .rooms
                    .get_mut(&room_id)
                    .map(|mut r| {
                        // Um convidado sem conta NUNCA recebe o papel: não há
                        // conta por trás que responda pelo que ele fizer com
                        // ele (fechar a sala, gravar, expulsar os outros).
                        match r.peers.get(&to) {
                            Some(alvo) if !alvo.is_guest => {}
                            _ => return false,
                        }
                        if let Some(novo) = r.peers.get_mut(&to) {
                            novo.is_host = true;
                            novo.can_admit = true;
                        }
                        if let Some(velho) = r.peers.get_mut(&peer_id) {
                            velho.is_host = false;
                            // `can_admit` NÃO se retira: quem foi anfitrião
                            // continua a poder admitir, que é o que se espera
                            // de quem passou o bastão e ficou na sala.
                        }
                        true
                    })
                    .unwrap_or(false);
                if trocou {
                    self.broadcast_all(room_id, ServerMsg::HostChanged { from: peer_id, to });
                    // A vista do Q&A depende de ser anfitrião (perguntas
                    // escondidas): os dois lados têm de receber a nova.
                    self.broadcast_qa(room_id);
                }
            }
            ClientMsg::PromoteAdmit { to, allowed } => {
                // Só o anfitrião promove; não a si próprio, e um anfitrião já
                // admite (revogá-lo não lhe tira o papel de anfitrião).
                if !self.is_host(room_id, peer_id) || to == peer_id {
                    return true;
                }
                let (mudou, pendentes) = match self.rooms.get_mut(&room_id) {
                    Some(mut r) => {
                        let pendentes: Vec<ServerMsg> = r
                            .waiting
                            .iter()
                            .map(|(id, w)| ServerMsg::WaitingJoin {
                                peer: r.waiting_info(*id, w),
                            })
                            .collect();
                        let mudou = match r.peers.get_mut(&to) {
                            // Um convidado sem conta não admite ninguém — e
                            // não há `users.id` para o `room_admitters`.
                            Some(alvo) if !alvo.is_host && !alvo.is_guest => {
                                alvo.can_admit = allowed;
                                true
                            }
                            _ => false,
                        };
                        (mudou, pendentes)
                    }
                    None => (false, Vec::new()),
                }; // ← lock libertado antes de enviar
                if mudou {
                    self.send_to(room_id, to, ServerMsg::AdmitRole { allowed });
                    if allowed {
                        // Quem acabou de ganhar o poder vê quem já estava à espera.
                        for m in pendentes {
                            self.send_to(room_id, to, m);
                        }
                    }
                    // O crachá difundido é o EFECTIVO: um co-anfitrião por papel
                    // continua a admitir mesmo sem a permissão persistida.
                    let estado = self
                        .rooms
                        .get(&room_id)
                        .and_then(|r| r.peers.get(&to).map(|p| (p.effective_role(), p.admits())));
                    if let Some((role, can_admit)) = estado {
                        self.broadcast_all(
                            room_id,
                            ServerMsg::PeerRole {
                                peer_id: to,
                                role,
                                can_admit,
                            },
                        );
                    }
                }
            }
            ClientMsg::Kick { to } => {
                if self.is_host(room_id, peer_id) && to != peer_id {
                    self.send_to(room_id, to, ServerMsg::Kicked);
                    self.leave(room_id, to);
                }
            }
            // SFU e breakouts são tratados na camada de transporte (async/DB).
            ClientMsg::SfuOffer { .. }
            | ClientMsg::SfuAnswer { .. }
            | ClientMsg::SfuIce { .. }
            | ClientMsg::BreakoutsCreate { .. }
            | ClientMsg::BreakoutRename { .. }
            | ClientMsg::BreakoutAdd
            | ClientMsg::BreakoutMoveUser { .. }
            | ClientMsg::ServerRecord { .. }
            | ClientMsg::ScreenShare { .. }
            | ClientMsg::VideoInterest { .. }
            // A dobragem também: mexe no SFU e na rede (tradução e síntese),
            // logo trata-se na camada assíncrona, não aqui.
            | ClientMsg::DubListen { .. }
            | ClientMsg::DubLanguage { .. }
            | ClientMsg::BreakoutsBroadcast { .. }
            | ClientMsg::StudioTally { .. }
            | ClientMsg::StudioCommand { .. }
            | ClientMsg::StudioSourceStatus { .. }
            | ClientMsg::StudioCommandResult { .. }
            | ClientMsg::DeviceChoice { .. }
            | ClientMsg::BreakoutsClose => {}
        }
        true
    }
}

// ---------- WebSocket transport ----------

#[derive(Deserialize)]
pub struct WsQuery {
    token: String,
    /// Segredo para reclamar um lugar reservado (R91). Opcional: sem ele,
    /// entra-se de novo, como sempre se entrou.
    ///
    /// Viaja na query e NÃO num cabeçalho pela mesma razão do `token`: num
    /// WebSocket do browser não há como pôr cabeçalhos. É por isso que ele
    /// nunca é registado — a query desta rota não entra em log nenhum, tal
    /// como a chave RTMP do `/broadcast`.
    reconnect: Option<String>,
}

/// O lugar com que um token de sala se senta. Separado do handler para a
/// regra ser testada sem socket.
#[derive(Debug, Clone)]
pub struct SeatPolicy {
    pub is_host: bool,
    pub can_admit: bool,
    pub is_bot: bool,
    /// Papel, origem, cargo — e se é um convidado sem conta.
    pub extras: JoinExtras,
    pub wait: WaitPolicy,
}

/// Decide o lugar a partir dos claims. Um CONVIDADO SEM CONTA espera sempre e
/// não manda em nada, **seja o que for que o token diga** nos outros campos: o
/// claim `guest` é a regra, os booleanos são detalhe. Assim um erro futuro na
/// emissão (um `wait: false` ou um `owner` por engano) não abre a porta — nem
/// o anfitrião a abre ao desligar a sala de espera a meio da reunião.
pub fn seat_policy(claims: &crate::auth::Claims) -> SeatPolicy {
    let origin = claims.origin.as_deref().and_then(parse_origin);
    if claims.is_guest() {
        return SeatPolicy {
            is_host: false,
            can_admit: false,
            is_bot: false,
            extras: JoinExtras {
                role: Role::Attendee,
                origin: origin.or(Some(Origin::Guest)),
                title: None,
                is_guest: true,
            },
            wait: WaitPolicy {
                token_wait: true,
                lobby: Some(true),
                waiting_room: claims.wr,
            },
        };
    }
    let is_host = claims.owner;
    SeatPolicy {
        is_host,
        // Admite quem é dono ou co-anfitrião persistido (`room_admitters`, que
        // vai no token como `adm`) — e esse entra com o papel `cohost`.
        can_admit: is_host || claims.adm,
        is_bot: claims.is_bot,
        extras: JoinExtras {
            role: if claims.adm && !is_host {
                Role::Cohost
            } else {
                Role::Attendee
            },
            origin,
            title: claims.title.clone().filter(|t| !t.trim().is_empty()),
            is_guest: false,
        },
        wait: WaitPolicy {
            token_wait: claims.wait,
            lobby: claims.lobby,
            waiting_room: claims.wr,
        },
    }
}

/// O que a admissão apurou sobre quem está a entrar. Sai de [`admitir`], que é
/// o ÚNICO sítio onde a decisão se toma — o socket e a sondagem de admissão
/// chamam a mesma função, senão a sondagem explicava uma recusa diferente da
/// que o socket aplica.
struct Admitido {
    claims: crate::auth::Claims,
    source: Option<crate::studio_realtime::SourceSession>,
    room_id: Uuid,
    /// O inquilino da sala, já resolvido: o `handle_socket` recebe-o e não o
    /// volta a derivar.
    tenant: Option<Uuid>,
}

/// Verifica o token, resolve a sala e aplica a admissão (drain, tecto por
/// conta, quota da organização, capacidade do nó). `Ok` = esta pessoa entra.
///
/// Não reserva lugar nenhum: o lugar toma-se ao abrir o socket. Por isso a
/// sondagem que usa isto EXPLICA uma recusa, não promete uma entrada.
/// A sondagem corre a MESMA decisão, mas não é uma entrada: não pode contar
/// como recusa. Um contador que soma duas vezes por pessoa (uma no socket,
/// outra na explicação) desmente a anotação do alerta — «uma recusa é um
/// cliente que não entrou» — e qualquer cliente podia inflacioná-lo em ciclo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Efeito {
    /// Uma entrada a sério: conta nas métricas.
    Socket,
    /// Só a explicar uma recusa que já aconteceu: não conta.
    Sonda,
}

async fn admitir(
    state: &Arc<AppState>,
    query: &WsQuery,
    efeito: Efeito,
) -> Result<Admitido, ApiError> {
    // Only short-lived, room-scoped tokens open a signaling socket — a room
    // token (a person) or a SOURCE token (a studio camera, ADR-0014 §2.1).
    let (claims, source) = match verify_jwt(&state.config.jwt_secret, &query.token, "room") {
        Ok(c) => (c, None),
        Err(_) => {
            let c = verify_jwt(&state.config.jwt_secret, &query.token, "source")?;
            let s = crate::studio::source_session_for_token(state, &c).await?;
            (c, Some(s))
        }
    };
    let room_id = claims.room.ok_or(ApiError::Unauthorized)?;
    // O room token herda a sessão de quem entrou: terminada a sessão, nem o
    // token de sala ainda válido volta a abrir o /ws. Vive AQUI, e não só no
    // `ws_handler`, para que a sondagem recuse exactamente o que o socket
    // recusa — senão a sondagem confirmava um token cuja sessão já morreu, e a
    // declaração em `rotas-publicas.txt` («nem a mais nem a menos do que no
    // socket») passava a ser falsa.
    if let Some(sid) = claims.sid {
        crate::sessions::ensure_active(state, claims.sub, sid).await?;
    }

    // Nó a drenar: recusa ENTRADAS NOVAS, mas só as de salas que ainda não
    // existem aqui. Quem já está numa sala deste pod tem de conseguir voltar a
    // ligar-se (uma quebra de rede a meio do drain), senão o drain acabava por
    // expulsar exactamente quem estava a tentar aguentar-se.
    //
    // O 503 é deliberado: o cliente sabe distinguir «este nó não serve agora»
    // de «não tens autorização», e volta a pedir — o balanceador já o manda
    // para outro pod.
    if state.draining.load(std::sync::atomic::Ordering::Relaxed) && !state.hub.tem_sala(room_id) {
        return Err(admissao_recusada(Admissao::ANoDrenar));
    }
    // Admissão por capacidade (`NODE_PEER_CAPACITY`, ADR-0017): só decide SALAS
    // NOVAS. Uma sala que já cá está tem de poder continuar a crescer e a
    // reconectar-se — não pode mudar de nó (ADR-0001), e expulsá-la daria o
    // mesmo colapso que isto evita.
    //
    // A decisão é por INQUILINO: na zona de margem só é recusado quem já usa a
    // sua parte justa do nó; senão uma conta com muitas ligações fechava o nó às
    // salas novas de todas as outras organizações. O inquilino deriva-se aqui,
    // no servidor, de `rooms.owner_id` — nunca do pedido.
    //
    // A mensagem NÃO promete «tentar noutro nó»: com a afinidade por hash da sala
    // um novo pedido cai neste mesmo nó. Realojar uma sala recusada noutro pod
    // não está feito, e a mensagem também não diz quanto ocupam os outros.
    // Tecto de ligações por conta: barato (memória do nó) e feito primeiro.
    // Quem volta a um lugar em graça não conta como ligação nova.
    let grace = std::time::Duration::from_secs(state.config.reconnect_grace_secs);
    let regressa = query
        .reconnect
        .as_deref()
        .is_some_and(|s| state.hub.seat_reclaimable(room_id, s, grace));
    if let (Some(max), None, false, false) = (
        state.config.max_ws_per_user,
        source.as_ref(),
        claims.is_bot,
        regressa,
    ) {
        if state.hub.user_sockets(claims.sub) >= max as usize {
            if efeito == Efeito::Socket {
                state
                    .metrics
                    .ws_refused_user_cap_total
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            return Err(ApiError::TooManyRequests);
        }
    }
    // O inquilino sai da marca da sala (já resolvido na primeira entrada neste
    // nó) ou deriva-se de `rooms.owner_id`. Fica `None` se a base falhar: as
    // regras por inquilino falham ABERTAS, e o tecto do nó continua a valer.
    let tenant: Option<Uuid> = match state.hub.room_tenant(room_id) {
        Some(t) => Some(t),
        None => resolve_tenant(state, room_id).await,
    };
    // Quota de participantes da organização, neste nó. Não conta entradas de
    // quem reclama o seu lugar nem identidades de serviço.
    if let (Some(t), None, false, false) = (tenant, source.as_ref(), claims.is_bot, regressa) {
        if let Some(limit) = org_participant_limit(state, t).await {
            if state.hub.tenant_load(t).0 >= limit {
                if efeito == Efeito::Socket {
                    state
                        .metrics
                        .ws_refused_org_quota_total
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                return Err(admissao_recusada(Admissao::OrgNoTecto));
            }
        }
    }
    if let Some(capacity) = state.config.node_peer_capacity.map(i64::from) {
        if !state.hub.tem_sala(room_id) {
            use delonix_meet_domain::operations::media_node::{
                admit_new_room, NewRoomAdmission, NodeOccupancy,
            };
            let (tenant_peers, active_tenants) = match tenant {
                Some(t) => state.hub.tenant_load(t),
                None => (0, 1),
            };
            let verdict = admit_new_room(
                NodeOccupancy {
                    node_peers: state.hub.peers_ligados() as i64,
                    tenant_peers,
                    active_tenants,
                },
                Some(capacity),
            );
            let motivo = match verdict {
                NewRoomAdmission::Admit => None,
                NewRoomAdmission::NodeFull => Some(Admissao::NoNoTecto),
                NewRoomAdmission::OverFairShare => {
                    if efeito == Efeito::Socket {
                        state
                            .metrics
                            .node_new_rooms_refused_fair_share_total
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    Some(Admissao::AcimaDaParteJusta)
                }
            };
            if let Some(m) = motivo {
                if efeito == Efeito::Socket {
                    state
                        .metrics
                        .node_new_rooms_refused_total
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                return Err(admissao_recusada(m));
            }
        }
    }
    Ok(Admitido {
        claims,
        source,
        room_id,
        tenant,
    })
}

/// `GET /ws/admission` — porque é que o socket seria recusado, em palavras que
/// o cliente pode ler.
///
/// Existe porque um WebSocket recusado no HANDSHAKE não entrega ao browser nem
/// o estado HTTP nem o corpo: chega um `onclose` opaco com `code: 1006`, igual
/// ao de uma falha de rede. A pessoa recusada por capacidade via «Ligação
/// instável. Verifica a rede» — a app mandava-a depurar a ligação dela quando
/// o servidor a tinha recusado de propósito.
///
/// Vive no prefixo `/ws` de PROPÓSITO: o ingress encaminha `/ws` com
/// `upstream-hash-by: $arg_room` (ADR-0001), logo esta sondagem cai no MESMO
/// pod que recusou o socket. Em `/api` não cairia — esse caminho não tem
/// afinidade nenhuma, e a resposta viria de um pod ao acaso, com a contagem de
/// outro nó. Por isso o `room=` tem de ir no query, como vai no socket.
///
/// Não reserva lugar e não promete entrada: explica a recusa que JÁ aconteceu.
/// O cliente só lhe chama depois de o socket falhar sem abrir.
#[utoipa::path(
    get,
    path = "/ws/admission",
    tag = "rooms",
    params(
        ("token" = String, Query, description = "O mesmo room token do /ws"),
        ("room" = Option<String>, Query, description = "Código da sala — fixa o pod pela afinidade do ingress"),
    ),
    responses(
        (status = 204, description = "Seria admitido agora"),
        (status = 401, description = "Token inválido ou sessão terminada"),
        (status = 429, description = "`admission.org_at_capacity`: a organização está no tecto neste nó"),
        (status = 503, description = "`admission.node_at_capacity` ou `admission.over_fair_share`"),
    ),
)]
pub async fn ws_admission_handler(
    State(state): State<Arc<AppState>>,
    Query(query): Query<WsQuery>,
) -> Result<axum::http::StatusCode, ApiError> {
    admitir(&state, &query, Efeito::Sonda).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// O spec deste módulo. O `#[utoipa::path]` do `ws_admission_handler` existia
/// desde que a rota nasceu, mas sem um `ApiDoc` registado no
/// `openapi::parts()` o gerador nunca o lia: a rota contava como MONTADA e NÃO
/// documentada, e a catraca do contrato subia de 0 para 1.
///
/// Só o `/ws/admission` entra. O `/ws` e o `/rtc` ficam de fora de propósito —
/// são upgrades de WebSocket, sem contrato REST, e o `check-openapi.sh`
/// exclui-os pelo caminho. Este é um GET de HTTP normal, com 204/401/429/503.
#[derive(utoipa::OpenApi)]
#[openapi(paths(ws_admission_handler))]
pub struct ApiDoc;

pub async fn ws_handler(
    State(state): State<Arc<AppState>>,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let Admitido {
        claims,
        source,
        room_id,
        tenant,
    } = admitir(&state, &query, Efeito::Socket).await?;
    // O lugar (papel, origem, espera) decide-se num sítio só, testável sem
    // socket: ver `seat_policy`.
    let SeatPolicy {
        is_host,
        can_admit,
        is_bot,
        extras,
        wait,
    } = seat_policy(&claims);
    let session_id = claims.sid;
    let username = claims.name.clone().unwrap_or_else(|| "anonymous".into());
    let sfu_mode = claims.topo.as_deref() == Some("sfu");
    // Uma fonte nunca é anfitriã nem admite, diga o token o que disser.
    let is_host = is_host && source.is_none();
    let can_admit = can_admit && source.is_none();
    let user_id = claims.sub;
    // Uma fonte não reclama lugares: um lugar reclamado traz papel e bandeiras
    // de anfitrião, e a fonte tem de entrar sempre com as suas.
    let reconnect = if source.is_some() {
        None
    } else {
        query.reconnect.clone()
    };
    Ok(ws.on_upgrade(move |socket| {
        handle_socket(
            state,
            socket,
            SocketSession {
                room_id,
                user_id,
                username,
                sfu_mode,
                is_host,
                can_admit,
                is_bot,
                reconnect,
                extras,
                wait,
                source,
                session_id,
                tenant,
            },
        )
    }))
}

/// Porque é que a admissão recusou (ADR-0017). Cada uma tem `code` próprio: um
/// `rate_limited` genérico não deixava o cliente distinguir «a tua organização
/// está no tecto» de «estás a pedir depressa de mais», e era com esse que a
/// pessoa recusada ficava.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admissao {
    /// A organização já tem os participantes que o seu tecto permite NESTE nó.
    OrgNoTecto,
    /// O nó está na capacidade: não aceita salas novas de ninguém.
    NoNoTecto,
    /// O nó está na zona de margem e este inquilino já usa a sua parte justa.
    AcimaDaParteJusta,
    /// O nó está a encerrar. NÃO é um tecto: volta-se a tentar e o balanceador
    /// manda para outro pod. Tem código próprio para o cliente saber que deve
    /// repetir — sem ele, uma recusa de drain ficava sem explicação nem recuo.
    ANoDrenar,
}

impl Admissao {
    pub fn code(self) -> &'static str {
        match self {
            Admissao::OrgNoTecto => "admission.org_at_capacity",
            Admissao::NoNoTecto => "admission.node_at_capacity",
            Admissao::AcimaDaParteJusta => "admission.over_fair_share",
            Admissao::ANoDrenar => "admission.node_draining",
        }
    }
}

/// A recusa como erro de domínio: estado HTTP IGUAL ao de antes (429 para a
/// quota da organização — «tu já tens o teu» —, 503 para o nó), mas com um
/// `code` estável que a interface mapeia para uma frase própria.
///
/// A mensagem continua a não dizer quanto ocupam os outros inquilinos
/// (ADR-0017): a recusa explica-se a quem a sofre sem expor o vizinho.
pub fn admissao_recusada(motivo: Admissao) -> ApiError {
    use delonix_meet_core::error::{DomainError, ErrorKind};
    let (kind, msg) = match motivo {
        Admissao::OrgNoTecto => (
            ErrorKind::ResourceExhausted,
            "A tua organização já tem todos os participantes que este servidor lhe permite ao mesmo tempo. Quando alguém sair, podes entrar.",
        ),
        Admissao::NoNoTecto => (
            ErrorKind::Unavailable,
            "Este servidor está no limite da capacidade e não aceita salas novas agora.",
        ),
        Admissao::AcimaDaParteJusta => (
            ErrorKind::Unavailable,
            "Este servidor está ocupado e a tua organização já usa a parte dele que lhe cabe. Tenta daqui a pouco.",
        ),
        Admissao::ANoDrenar => (
            ErrorKind::Unavailable,
            "Este servidor está a encerrar. A tentar noutro…",
        ),
    };
    ApiError::Domain(DomainError::new(kind, motivo.code(), msg))
}

/// O tecto de participantes concorrentes da organização `org_id` neste nó: o
/// que o operador lhe fixou, ou o valor por omissão do nó. `None` = sem tecto.
/// Falha ABERTA se a base não responder, como o resto das regras por inquilino.
async fn org_participant_limit(state: &AppState, org_id: Uuid) -> Option<i64> {
    let fixado: Option<i32> =
        sqlx::query_scalar("SELECT max_concurrent_participants FROM organizations WHERE id = $1")
            .bind(org_id)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten()
            .flatten();
    fixado
        .map(i64::from)
        .or(state.config.org_max_participants.map(i64::from))
}

/// O inquilino de uma sala: a organização do DONO (a primeira, de forma estável,
/// se pertencer a várias) ou o próprio dono se não tiver nenhuma (um utilizador
/// individual). Deriva-se no servidor a partir de `rooms.owner_id`.
///
/// Falha ABERTA: se a base não responder devolve `None` e a sala entra como
/// inquilino desconhecido — a admissão por capacidade total (`NodeFull`) continua
/// a valer, só se perde a justiça por inquilino durante a falha.
pub(crate) async fn resolve_tenant(state: &AppState, room_id: Uuid) -> Option<Uuid> {
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM rooms WHERE id = $1")
        .bind(room_id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()?;
    let mut orgs = crate::org::orgs_of_user(state, owner).await;
    orgs.sort();
    Some(orgs.first().copied().unwrap_or(owner))
}

/// A leitura da política foi CONCLUSIVA? Um `false` aqui significa «o servidor
/// não sabe», e distingue-se de «a organização permite»: a resposta segura vai
/// a quem está a entrar, mas não se escreve na marca da SALA.
type Fiavel = bool;

/// A organização desta sala PROÍBE o motor de voz do browser, e com que
/// confiança?
///
/// RECEBE O INQUILINO JÁ RESOLVIDO, e não o `room_id`, de propósito: quem
/// chama (a entrada no `/ws`) já o tem em mão. A primeira versão disto chamava
/// o `resolve_tenant` outra vez e acrescentava DUAS consultas a cada entrada
/// na sala — exactamente a direcção contrária à da lacuna `B-06` («a entrada
/// na sala é O(n) em série, e passa de 0,3 s a 1,7 s»). Assim é UMA consulta.
///
/// FALHA FECHADA, e é uma decisão: um erro da base devolve `true` (proibido).
/// A alternativa — falhar aberta — era abrir o caminho do áudio para a Google
/// precisamente no momento em que o servidor não sabe o que a organização
/// decidiu, e isto é uma política de soberania do dado. O custo de errar para
/// este lado é legendas menos precisas (o recuo é o Whisper WASM local, que é
/// soberano); o custo de errar para o outro é áudio a sair da instalação.
/// Numa falha da base, de resto, quase nada do produto está a funcionar: a
/// própria entrada na sala passa por ela.
///
/// HERANÇA QUE ESTA POLÍTICA AGRAVA, e fica escrita: o `resolve_tenant` não
/// sabe a organização da SALA — devolve a primeira organização do dono por
/// ordem de UUID (`orgs.sort(); orgs.first()`). Para um dono que pertence a
/// duas organizações, a política que governa a sala é a daquela cujo UUID for
/// menor, que pode não ser a que paga pela soberania. Era uma aproximação
/// aceitável quando só servia a justiça de capacidade por inquilino (ADR-0017);
/// com uma decisão de soberania por cima dela, passa a merecer a organização
/// verdadeira na linha da `rooms` — trabalho de outra sessão, anotado no
/// contrato.
///
/// SEM ORGANIZAÇÃO NENHUMA não é falha: uma sala de um utilizador individual
/// (o `resolve_tenant` devolve o próprio dono) não tem organização que decida,
/// e o `fetch_optional` devolve `Ok(None)` — permitido. Distinguir isto do
/// erro é o ponto desta função, e é por isso que não é um `unwrap_or(true)`
/// sobre o `Result` inteiro.
pub(crate) async fn web_speech_forbidden(state: &AppState, tenant: Option<Uuid>) -> (bool, Fiavel) {
    // `None` = o `resolve_tenant` não chegou a dono nenhum (a base não
    // respondeu). Mesmo lado seguro: proibir — mas não é uma leitura fiável.
    let Some(tenant) = tenant else {
        return (true, false);
    };
    match sqlx::query_scalar::<_, bool>("SELECT allow_web_speech FROM organizations WHERE id = $1")
        .bind(tenant)
        .fetch_optional(&state.db)
        .await
    {
        // A organização decidiu.
        Ok(Some(permitido)) => (!permitido, true),
        // Não é uma organização (utilizador individual): ninguém proibiu. É
        // uma resposta, não uma falha — ver o cabeçalho.
        Ok(None) => (false, true),
        Err(e) => {
            tracing::warn!(%tenant, erro = %e, "allow_web_speech ilegível — a proibir o motor do browser a quem está a entrar");
            (true, false)
        }
    }
}

fn parse_origin(s: &str) -> Option<Origin> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
}

/// Como decidir se quem entra espera, a partir do token.
///
/// Os tokens antigos só tinham `wait` (= sala de espera da BD OU entrada sem
/// convite). Os novos separam as duas coisas, e é essa separação que permite ao
/// anfitrião DESLIGAR a sala de espera em runtime sem abrir a porta a quem não
/// tem entrada directa.
#[derive(Debug, Clone, Copy)]
pub struct WaitPolicy {
    pub token_wait: bool,
    /// `Some(true)`: não tem entrada directa — espera SEMPRE.
    pub lobby: Option<bool>,
    /// A sala de espera configurada na BD.
    pub waiting_room: Option<bool>,
}

impl WaitPolicy {
    /// `runtime`: o valor que o anfitrião definiu durante a reunião, se houver.
    pub fn must_wait(&self, runtime: Option<bool>) -> bool {
        match self.lobby {
            Some(true) => true,
            Some(false) => runtime.or(self.waiting_room).unwrap_or(self.token_wait),
            None => self.token_wait,
        }
    }
}

struct SocketSession {
    room_id: Uuid,
    user_id: Uuid,
    username: String,
    sfu_mode: bool,
    is_host: bool,
    can_admit: bool,
    is_bot: bool,
    reconnect: Option<String>,
    extras: JoinExtras,
    wait: WaitPolicy,
    /// Uma câmara do estúdio (token de fonte). Entra sem sala de espera e só
    /// manda o que `studio_realtime::source_may_send` permite.
    source: Option<crate::studio_realtime::SourceSession>,
    /// A sessão da conta de onde se entrou: terminá-la fecha este /ws.
    session_id: Option<Uuid>,
    /// O inquilino da sala, resolvido à entrada de uma sala NOVA (só com
    /// capacidade declarada): marca-se na sala depois do `join`.
    tenant: Option<Uuid>,
}

/// Cria uma sala-filha de grupo (herda topologia/E2EE da principal).
async fn breakout_new_child(
    state: &Arc<AppState>,
    owner: Uuid,
    parent_name: &str,
    topology: &str,
    e2ee: bool,
    label: &str,
) -> Option<BreakoutChild> {
    match crate::rooms::insert_room(
        &state.db,
        owner,
        &format!("{label} — {parent_name}"),
        topology,
        false,
        e2ee,
        "normal",
    )
    .await
    {
        Ok(r) => Some(BreakoutChild {
            id: r.id,
            code: r.code,
            label: label.to_string(),
        }),
        Err(e) => {
            tracing::warn!(error = %e, "breakout insert_room failed");
            None
        }
    }
}

/// Estado atual dos grupos (com quem está em cada um) para os anfitriões
/// na sala principal — chamado após qualquer mudança.
fn broadcast_breakout_state(state: &Arc<AppState>, parent_id: Uuid) {
    let Some(set) = state.breakouts.get(&parent_id) else {
        state.hub.broadcast_all(
            parent_id,
            ServerMsg::BreakoutsCreated {
                rooms: vec![],
                ends_at: None,
            },
        );
        return;
    };
    let infos: Vec<BreakoutInfo> = set
        .children
        .iter()
        .map(|c| BreakoutInfo {
            code: c.code.clone(),
            label: c.label.clone(),
            people: state
                .hub
                .roster_named(c.id)
                .into_iter()
                .map(|(_, n, _)| n)
                .collect(),
        })
        .collect();
    let ends_at = set.ends_at;
    for (id, host) in state.hub.roster(parent_id) {
        if host {
            state.hub.send_to(
                parent_id,
                id,
                ServerMsg::BreakoutsCreated {
                    rooms: infos.clone(),
                    ends_at,
                },
            );
        }
    }
}

/// Se `room_id` for filha de um conjunto de grupos, devolve o id da sala-mãe.
fn breakout_parent_of(state: &Arc<AppState>, room_id: Uuid) -> Option<Uuid> {
    state
        .breakouts
        .iter()
        .find(|e| e.value().children.iter().any(|c| c.id == room_id))
        .map(|e| *e.key())
}

/// Anfitrião pediu salas de grupo: cria N salas, distribui os participantes
/// round-robin, avisa os anfitriões e (opcional) agenda o retorno automático.
/// Como se distribuem as pessoas pelas salas de grupo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakoutAssign {
    Auto,
    Manual,
}

impl BreakoutAssign {
    /// `None` no campo = `Auto` (cliente antigo); um valor desconhecido é
    /// recusado, não tratado como automático.
    pub fn parse(v: Option<&str>) -> Option<Self> {
        match v {
            None | Some("auto") => Some(Self::Auto),
            Some("manual") => Some(Self::Manual),
            Some(_) => None,
        }
    }
}

/// Mensagem do anfitrião para a sala principal e todas as salas de grupo.
fn breakouts_broadcast(state: &Arc<AppState>, room_id: Uuid, peer_id: Uuid, text: &str) {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 500 {
        return;
    }
    let text = crate::dlp::censor(text);
    let from = state
        .hub
        .username_of(room_id, peer_id)
        .unwrap_or_else(|| "?".into());
    let msg = ServerMsg::Announcement {
        from,
        text,
        at: now_ms(),
    };
    let filhas: Vec<Uuid> = state
        .breakouts
        .get(&room_id)
        .map(|s| s.children.iter().map(|c| c.id).collect())
        .unwrap_or_default();
    state.hub.broadcast_all(room_id, msg.clone());
    for f in filhas {
        state.hub.broadcast_all(f, msg.clone());
    }
}

async fn breakouts_create(
    state: &Arc<AppState>,
    room_id: Uuid,
    owner: Uuid,
    count: u32,
    minutes: Option<u32>,
    assign: BreakoutAssign,
) {
    let count = count.clamp(2, 8) as usize;
    let parent: Option<(String, String, bool, String, String)> =
        sqlx::query_as("SELECT code, topology, e2ee, name, format FROM rooms WHERE id = $1")
            .bind(room_id)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten();
    let Some((parent_code, topology, e2ee, name, format)) = parent else {
        return;
    };
    // Salas de grupo só em reuniões de formato 'training' (defesa no servidor —
    // a UI já esconde, mas um cliente manipulado não deve conseguir criá-las).
    if format != "training" {
        tracing::warn!(%room_id, "breakouts pedidos numa sala não-treino — ignorado");
        return;
    }

    let mut children: Vec<BreakoutChild> = Vec::new();
    for i in 1..=count {
        match breakout_new_child(state, owner, &name, &topology, e2ee, &format!("Grupo {i}")).await
        {
            Some(c) => children.push(c),
            None => return,
        }
    }

    let ends_at = minutes
        .filter(|m| *m > 0)
        .map(|m| chrono::Utc::now().timestamp() + (m.min(180) as i64) * 60);
    let nonce = Uuid::new_v4();

    // Distribuir os não-anfitriões pelas salas, à vez — só no modo automático.
    // No manual as salas nascem vazias e o anfitrião move quem quiser.
    let guests: Vec<Uuid> = if assign == BreakoutAssign::Manual {
        vec![]
    } else {
        state
            .hub
            .roster(room_id)
            .into_iter()
            .filter(|(_, host)| !host)
            .map(|(id, _)| id)
            .collect()
    };
    for (idx, peer) in guests.iter().enumerate() {
        let c = &children[idx % children.len()];
        state.hub.send_to(
            room_id,
            *peer,
            ServerMsg::BreakoutMove {
                code: c.code.clone(),
                label: c.label.clone(),
                back: false,
                ends_at,
            },
        );
    }

    state.breakouts.insert(
        room_id,
        BreakoutSet {
            parent_code,
            children,
            ends_at,
            nonce,
        },
    );
    broadcast_breakout_state(state, room_id);

    // Temporizador: no fim, devolve todos à principal (se esta geração ainda existir).
    if let Some(deadline) = ends_at {
        let state = state.clone();
        tokio::spawn(async move {
            let wait = (deadline - chrono::Utc::now().timestamp()).max(0) as u64;
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            let still_current = state
                .breakouts
                .get(&room_id)
                .map(|s| s.nonce == nonce)
                .unwrap_or(false);
            if still_current {
                tracing::info!(%room_id, "breakout timer expired — returning everyone");
                breakouts_close(&state, room_id);
            }
        });
    }
    tracing::info!(%room_id, count, ?minutes, ?assign, "breakout rooms created");
}

/// Renomeia um grupo existente.
fn breakout_rename(state: &Arc<AppState>, room_id: Uuid, code: &str, label: &str) {
    let label = label.trim();
    if label.is_empty() || label.len() > 60 {
        return;
    }
    if let Some(mut set) = state.breakouts.get_mut(&room_id) {
        if let Some(c) = set.children.iter_mut().find(|c| c.code == code) {
            c.label = label.to_string();
        }
    }
    broadcast_breakout_state(state, room_id);
}

/// Acrescenta mais um grupo ao conjunto ativo.
async fn breakout_add(state: &Arc<AppState>, room_id: Uuid, owner: Uuid) {
    let parent: Option<(String, String, bool, String)> =
        sqlx::query_as("SELECT code, topology, e2ee, name FROM rooms WHERE id = $1")
            .bind(room_id)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten();
    let Some((_, topology, e2ee, name)) = parent else {
        return;
    };
    let n = state
        .breakouts
        .get(&room_id)
        .map(|s| s.children.len())
        .unwrap_or(0);
    if n == 0 || n >= 12 {
        return;
    }
    if let Some(child) = breakout_new_child(
        state,
        owner,
        &name,
        &topology,
        e2ee,
        &format!("Grupo {}", n + 1),
    )
    .await
    {
        if let Some(mut set) = state.breakouts.get_mut(&room_id) {
            set.children.push(child);
        }
        broadcast_breakout_state(state, room_id);
    }
}

/// Move um participante (por username) para outro grupo ou de volta à
/// principal. Procura-o na principal e em todas as filhas.
fn breakout_move_user(state: &Arc<AppState>, room_id: Uuid, name: &str, target_code: &str) {
    let Some(set) = state.breakouts.get(&room_id) else {
        return;
    };
    let back = target_code == set.parent_code;
    let label = if back {
        "Sala principal".to_string()
    } else {
        match set.children.iter().find(|c| c.code == target_code) {
            Some(c) => c.label.clone(),
            None => return,
        }
    };
    let ends_at = set.ends_at;
    // Salas onde ele pode estar: principal + todas as filhas.
    let mut locations: Vec<Uuid> = vec![room_id];
    locations.extend(set.children.iter().map(|c| c.id));
    drop(set);
    for loc in locations {
        if let Some((peer, _, _)) = state
            .hub
            .roster_named(loc)
            .into_iter()
            .find(|(_, n, host)| n == name && !host)
        {
            state.hub.send_to(
                loc,
                peer,
                ServerMsg::BreakoutMove {
                    code: target_code.to_string(),
                    label,
                    back,
                    ends_at,
                },
            );
            return;
        }
    }
}

/// Fecha os grupos: devolve toda a gente à sala principal.
fn breakouts_close(state: &Arc<AppState>, room_id: Uuid) {
    if let Some((_, set)) = state.breakouts.remove(&room_id) {
        for c in &set.children {
            state.hub.broadcast_all(
                c.id,
                ServerMsg::BreakoutMove {
                    code: set.parent_code.clone(),
                    label: "Sala principal".into(),
                    back: true,
                    ends_at: None,
                },
            );
        }
        // Anfitriões na sala principal limpam a lista.
        state.hub.broadcast_all(
            room_id,
            ServerMsg::BreakoutsCreated {
                rooms: vec![],
                ends_at: None,
            },
        );
        tracing::info!(%room_id, "breakout rooms closed");
    }
}

/// Silêncio ABSOLUTO do cliente (nem Pong, nem mensagem) a partir do qual se
/// dá a sessão por terminada, em milissegundos.
///
/// São dois Pings de 25 s falhados mais folga. Não é um valor de rede: um
/// cliente saudável responde ao Ping sozinho — o browser fá-lo sem a página
/// saber —, por isso 70 s calado é um cliente que já lá não está. O que isto
/// substitui é esperar pelo TCP, que em sockets meio-abertos demora MINUTOS.
const SILENCIO_MAXIMO_MS: u64 = 70_000;

/// Consome o socket até fechar (ou o cliente desistir) enquanto espera admissão.
async fn drain_while_waiting(stream: &mut SplitStream<WebSocket>) {
    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Close(_) => break,
            Message::Text(text) => {
                if matches!(
                    serde_json::from_str::<ClientMsg>(&text),
                    Ok(ClientMsg::Leave)
                ) {
                    break;
                }
            }
            _ => {}
        }
    }
}

/// O lugar não está neste pod: procura a cópia no Redis (`redis_state::seat_*`).
///
/// Recusa quando um peer com o mesmo id ainda está AQUI, vivo ou com o lugar
/// reservado: é o segredo copiado a tentar entrar por cima do dono, a mesma
/// recusa que `Hub::reclaim` faz com a memória local. Só depois de passar essa
/// guarda o registo é consumido (`GETDEL`), por isso uma tentativa recusada não
/// gasta o lugar do dono.
///
/// Como a reclamação local, não confere a identidade de quem volta: o segredo
/// de 256 bits é a credencial, e fica no Redis só como SHA-256.
async fn reclaim_from_redis(
    state: &AppState,
    room_id: Uuid,
    segredo: &str,
) -> Option<ReclaimedSeat> {
    if segredo.is_empty() {
        return None;
    }
    let bus = state.redis_bus.as_ref()?;
    let peek = crate::redis_state::seat_peek(bus.conn.clone(), room_id, segredo).await?;
    if state.hub.peer_present(room_id, peek.peer_id) {
        return None;
    }
    let rec = crate::redis_state::seat_take(bus.conn.clone(), room_id, segredo).await?;
    state
        .metrics
        .seats_reclaimed_redis_total
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(ReclaimedSeat {
        peer_id: rec.peer_id,
        username: rec.username,
        user_id: rec.user_id,
        is_host: rec.is_host,
        can_admit: rec.can_admit,
        role: rec.role,
        is_guest: rec.is_guest,
    })
}

async fn handle_socket(state: Arc<AppState>, socket: WebSocket, session: SocketSession) {
    let SocketSession {
        room_id,
        user_id,
        username,
        sfu_mode,
        is_host,
        can_admit,
        is_bot,
        reconnect,
        mut extras,
        wait,
        source,
        session_id,
        tenant,
    } = session;
    // Só um participante que não é anfitrião pode ter de esperar; a sala de
    // espera de runtime (se o anfitrião a mudou) ganha à configurada. Uma fonte
    // do estúdio não espera: o código de emparelhamento foi o operador que o deu.
    let must_wait =
        !is_host && source.is_none() && wait.must_wait(state.hub.waiting_room_of(room_id));
    // Gauge de ligações /ws ativas (dec automático no fim do handler).
    let _ws_guard = crate::metrics::WsGuard::signaling(state.metrics.clone());

    // RECLAMAÇÃO DE LUGAR (R91). Se vier um segredo e ele bater com um lugar
    // reservado dentro da janela, herda-se o `peer_id` e o PAPEL — e o
    // convidado não volta a cair na sala de espera.
    //
    // O que NÃO se herda: nada de media. O socket é novo, a `RTCPeerConnection`
    // é nova, e a negociação faz-se do zero. Tentar reaproveitar o estado de
    // media seria reabrir o glare que o R13 fechou.
    //
    // Primeiro o lugar DESTE pod; só se ele não o tiver se vai ao Redis (o pod
    // que o guardava morreu, ou a sala passou para outro pod). A ordem importa:
    // o lugar local conhece o estado vivo (um dono vivo recusa o segredo).
    let reclamado = match reconnect.as_deref() {
        None => None,
        Some(seg) => match state
            .hub
            .reclaim(room_id, seg, state.config.reconnect_grace())
        {
            Some(lugar) => {
                // Este pod tinha o lugar: a cópia do Redis ficou velha e,
                // se ficasse, um segredo já gasto voltava a servir noutro pod.
                if let Some(bus) = &state.redis_bus {
                    crate::redis_state::seat_drop(bus.conn.clone(), room_id, seg).await;
                }
                Some(lugar)
            }
            None => reclaim_from_redis(&state, room_id, seg).await,
        },
    };
    let (peer_id, is_host, can_admit, must_wait, username) = match reclamado {
        Some(lugar) => {
            tracing::info!(%room_id, peer_id = %lugar.peer_id, "seat reclaimed");
            state
                .metrics
                .seats_reclaimed_total
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // `must_wait` cai para `false`: já tinha sido admitido antes de
            // cair. Voltar a pô-lo na fila é o defeito que isto corrige.
            // O papel volta com o lugar (um co-anfitrião promovido não volta
            // participante por causa de um F5).
            extras.role = lugar.role;
            // E a marca de convidado é do LUGAR, não do token com que se
            // volta: um convidado que reclama o lugar continua convidado.
            extras.is_guest = lugar.is_guest;
            (
                lugar.peer_id,
                lugar.is_host,
                lugar.can_admit,
                false,
                lugar.username,
            )
        }
        None => (Uuid::new_v4(), is_host, can_admit, must_wait, username),
    };
    let (mut sink, mut stream) = socket.split();
    // Fila de saída LIMITADA (ver `PeerTx`): um consumidor lento passa a
    // custar o próprio socket em vez da memória do nó inteiro.
    let (tx, mut rx, shutdown) = PeerTx::new(state.config.ws_queue_cap, state.metrics.clone());
    // Terminar a sessão (`sessions::revoke`) acorda este `shutdown`: o laço de
    // entrada sai pelo caminho ordenado de sempre.
    let _session_guard = session_id.map(|sid| state.session_kills.register(sid, shutdown.clone()));

    // ÚLTIMO SINAL DE VIDA do cliente, partilhado entre o leitor e o escritor.
    // Guarda-se em milissegundos desde `base` porque um `Instant` não é
    // atómico, e isto é lido e escrito nos dois lados sem lock.
    let base = std::time::Instant::now();
    let visto_em = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let visto_escritor = visto_em.clone();
    let shutdown_escritor = shutdown.clone();

    // Outbound: hub -> websocket. Um Ping periódico mantém a ligação viva
    // (proxies fecham WebSockets ociosos): sem tráfego, o socket cairia e —
    // como não há renegociação sem sinalização — a partilha de ecrã, o quadro
    // branco e o estado de media deixariam de chegar aos participantes.
    //
    // E o Ping passou a ter CONSEQUÊNCIA. Mandava-se um de 25 em 25 s e nunca
    // se olhava para o Pong: a única forma de descobrir um cliente ido era o
    // `send` falhar — e num socket meio-aberto (portátil a adormecer,
    // telemóvel a bloquear, rede a engolir pacotes sem avisar) o TCP ainda
    // retransmite MINUTOS antes de desistir. Só aí começavam os 45 s de
    // `RECONNECT_GRACE_SECS`. Quem ficava na sala via o mosaico do ausente
    // durante todo esse tempo (reportado de uma chamada a 2026-10-13).
    //
    // O limite é generoso de propósito: 70 s são dois Pings falhados mais
    // folga. Um cliente saudável responde sozinho ao Ping — o browser fá-lo
    // sem a página saber — por isso 70 s de silêncio ABSOLUTO (nem Pong, nem
    // mensagem) é um cliente que já não está lá.
    let writer = tokio::spawn(async move {
        let mut keepalive = tokio::time::interval(std::time::Duration::from_secs(25));
        keepalive.tick().await; // consome o tick imediato
        loop {
            tokio::select! {
                msg = rx.recv() => {
                    let Some(msg) = msg else { break };
                    let text = match serde_json::to_string(&msg) {
                        Ok(t) => t,
                        Err(_) => continue,
                    };
                    if sink.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                _ = keepalive.tick() => {
                    let calado_ms = base.elapsed().as_millis() as u64
                        - visto_escritor.load(std::sync::atomic::Ordering::Relaxed);
                    if calado_ms > SILENCIO_MAXIMO_MS {
                        tracing::info!(
                            calado_ms,
                            "cliente sem dar sinal de vida — a terminar a sessão em vez de esperar pelo TCP"
                        );
                        shutdown_escritor.notify_waiters();
                        break;
                    }
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    // Sala de espera: convidados aguardam a decisão do anfitrião.
    // Uma sala bloqueada em runtime força espera mesmo sem waiting_room.
    let must_wait = must_wait || (!is_host && source.is_none() && state.hub.is_locked(room_id));
    if must_wait {
        let (admit_tx, admit_rx) = oneshot::channel::<bool>();
        let queued = state.hub.add_waiting_for(
            room_id,
            peer_id,
            Some(user_id),
            username.clone(),
            extras.clone(),
            admit_tx,
        );
        if !queued {
            // Sala de espera cheia: não se regista mais ninguém. A mensagem é
            // para a pessoa; o aviso é para quem opera.
            tracing::warn!(%room_id, %peer_id, max = WAITING_ROOM_MAX, "waiting room full: connection refused");
            let _ = tx.send(ServerMsg::Error {
                message: "waiting room is full".into(),
            });
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            writer.abort();
            return;
        }
        let _ = tx.send(ServerMsg::Waiting);
        tracing::info!(%room_id, %peer_id, %username, "guest waiting for admission");

        let admitted = tokio::select! {
            decision = admit_rx => decision.unwrap_or(false),
            _ = drain_while_waiting(&mut stream) => {
                // Desistiu/desligou enquanto esperava.
                state.hub.remove_waiting(room_id, peer_id);
                writer.abort();
                return;
            }
        };
        if !admitted {
            let _ = tx.send(ServerMsg::Denied);
            tracing::info!(%room_id, %peer_id, "guest denied");
            // Dá tempo ao writer de entregar a mensagem antes de fechar.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            writer.abort();
            return;
        }
    }

    if let Some(bus) = &state.redis_bus {
        let (polls, qa, wb, timer, (locked, host_share)) = tokio::join!(
            crate::redis_state::poll_get_all(bus.conn.clone(), room_id),
            crate::redis_state::qa_get_all(bus.conn.clone(), room_id),
            crate::redis_state::wb_get_all(bus.conn.clone(), room_id),
            crate::redis_state::timer_get(bus.conn.clone(), room_id),
            crate::redis_state::settings_get(bus.conn.clone(), room_id)
        );
        state
            .hub
            .apply_redis_state(room_id, polls, qa, wb, timer, locked, host_share);
    }

    // `extras` é consumido por `join_with`; o que o lugar herda sai daqui antes.
    let (seat_role, seat_guest) = (extras.role, extras.is_guest);
    let entrada = state.hub.join_with(
        room_id,
        peer_id,
        user_id,
        username.clone(),
        is_host,
        can_admit,
        is_bot,
        tx.clone(),
        extras,
    );
    if let Some(t) = tenant {
        state.hub.set_room_tenant(room_id, t);
    }
    // A POLÍTICA DO MOTOR DE LEGENDAS, antes de o cliente arrancar o
    // microfone. Lê-se a cada entrada (uma organização que mude alcança a
    // entrada seguinte) e só se ENVIA quando a resposta é «proibido» — como as
    // `RoomSettings`, o silêncio é o caso normal.
    let (web_speech_proibido, politica_fiavel) = web_speech_forbidden(&state, tenant).await;
    // SÓ UMA LEITURA FIÁVEL ESCREVE NA SALA. A marca é da sala inteira, e uma
    // leitura falhada aplicada a ela calava o motor do browser de TODOS os
    // participantes — por causa do azar de UM que entrou durante um soluço da
    // base, numa organização que nunca proibiu nada, e sem se desfazer quando
    // a base voltasse. Quem falhou leva a resposta segura (abaixo); a sala
    // mantém o que sabia.
    if politica_fiavel {
        state
            .hub
            .set_web_speech_forbidden(room_id, web_speech_proibido);
    }
    // O token do DONO traz a sala de espera da BD: é o valor inicial do
    // runtime, até o anfitrião o mudar.
    if is_host {
        if let Some(wr) = wait.waiting_room {
            state.hub.init_waiting_room(room_id, wr);
        }
    }
    if web_speech_proibido {
        let _ = tx.send(ServerMsg::CaptionPolicy { web_speech: false });
    }
    let seat_secret = entrada.reconnect_secret.clone();
    state.hub.send_joined(room_id, peer_id, &tx, entrada);
    // Entrou pelo browser e já tem um telefone nesta sala (a mesma pessoa): pergunta-lhe.
    state.hub.notify_duplicates(room_id, user_id, Some(peer_id));
    // Copia o lugar para fora do pod: se este morrer, outro pode reconhecê-lo.
    // Depois do `Joined`, para não atrasar quem entra; uma falha do Redis só
    // deixa o lugar com a protecção que já tinha (a memória deste pod).
    //
    // Só o papel que o lugar tinha à ENTRADA: uma promoção feita durante a
    // reunião (co-anfitrião) não é copiada, e depois de uma morte do pod
    // volta o papel do token.
    if let Some(bus) = &state.redis_bus {
        crate::redis_state::seat_put(
            bus.conn.clone(),
            room_id,
            &seat_secret,
            &crate::redis_state::SeatRecord {
                peer_id,
                username: username.clone(),
                user_id,
                is_host,
                can_admit,
                role: seat_role,
                is_guest: seat_guest,
            },
        )
        .await;
    }
    // Quem entra a meio recebe o estado ATUAL da sala. A condição é «alguma
    // coisa está diferente do normal», e por isso inclui os campos novos: sem
    // eles, quem entrasse depois de o chat ser fechado via-o aberto.
    let cfg = state.hub.settings_of(room_id);
    if !cfg.is_default() {
        let _ = tx.send(cfg.to_msg());
    }
    for m in state.hub.join_snapshot(room_id) {
        let _ = tx.send(m);
    }
    // Ferramentas: quem entra a meio recebe sondagens/Q&A/temporizador atuais.
    let (polls, _, timer) = state.hub.tools_snapshot(room_id);
    let questions = state.hub.qa_view_for(room_id, is_host);
    if !polls.is_empty() {
        let _ = tx.send(ServerMsg::Polls { polls });
    }
    if !questions.is_empty() {
        let _ = tx.send(ServerMsg::Qa { questions });
    }
    if timer.is_some() {
        let _ = tx.send(ServerMsg::Timer { ends_at: timer });
    }
    if let Some(by) = state.sfu.recording_by(room_id).await {
        let _ = tx.send(ServerMsg::ServerRecording { active: true, by });
    }
    let wb = state.hub.wb_snapshot(room_id);
    if !wb.is_empty() {
        let _ = tx.send(ServerMsg::WbState { strokes: wb });
    }
    if sfu_mode {
        if let Err(e) = state.sfu.add_peer(room_id, peer_id, tx.clone()).await {
            tracing::error!(%room_id, %peer_id, error = %e, "sfu add_peer failed");
            let _ = tx.send(ServerMsg::Error {
                message: "sfu unavailable".into(),
            });
        }
        // DEPOIS do `add_peer`: a resposta do cliente é escolher a língua que
        // quer ouvir, e essa escolha guarda-se no peer do SFU.
        if crate::dubbing::offered(&state) {
            let _ = tx.send(crate::dubbing::snapshot(&state, room_id, None));
        }
        // Webinar (A-09): quem entra sem papel de orador fica fora de palco
        // ANTES de poder publicar — a oferta dele só é lida depois disto.
        // Uma falha a ler o formato deixa a sala como reunião normal: é o
        // comportamento de sempre, e não tira a palavra a ninguém por engano.
        let broadcast =
            sqlx::query_scalar::<_, bool>("SELECT format = 'broadcast' FROM rooms WHERE id = $1")
                .bind(room_id)
                .fetch_optional(&state.db)
                .await
                .ok()
                .flatten()
                .unwrap_or(false);
        state.hub.set_broadcast(room_id, broadcast);
        if broadcast {
            let papel = state.hub.effective_role_of(room_id, peer_id);
            state
                .sfu
                .set_on_stage(room_id, peer_id, papel.is_some_and(em_palco))
                .await;
            // O cliente só sabia o próprio papel quando ele MUDAVA. Num webinar
            // é o papel que decide se a pessoa vê o microfone e a câmara: um
            // orador por convite que começasse como «assistente» era silenciado
            // pelo próprio ecrã até alguém lhe mexer no papel.
            if let Some(role) = papel {
                let _ = tx.send(ServerMsg::PeerRole {
                    peer_id,
                    role,
                    can_admit,
                });
            }
        }
        // Reunião agendada com «gravar automaticamente»: o gravador do servidor
        // arranca quando o anfitrião entra — as tracks anexam-se à medida que
        // são publicadas. A decisão (e a recusa em salas E2EE) é do recorder.
        if is_host && crate::recorder::auto_record_wanted(&state, room_id).await {
            let dir = state.config.recordings_dir.clone();
            if state
                .sfu
                .start_recording(room_id, user_id, &username, None, &dir)
                .await
            {
                tracing::info!(%room_id, "gravação automática iniciada");
                state.hub.broadcast_all(
                    room_id,
                    ServerMsg::ServerRecording {
                        active: true,
                        by: username.clone(),
                    },
                );
            }
        }
    }
    match &source {
        Some(s) => {
            crate::studio_realtime::on_source_joined(&state, room_id, s, peer_id, tx.clone())
        }
        None if is_host => crate::studio_realtime::on_host_joined(&state, room_id, peer_id).await,
        None => {}
    }
    tracing::info!(%room_id, %peer_id, %username, sfu = sfu_mode, host = is_host, source = source.is_some(), "peer joined");
    // Entrou numa sala de grupo? Atualiza o mapa de grupos dos anfitriões.
    if let Some(parent) = breakout_parent_of(&state, room_id) {
        broadcast_breakout_state(&state, parent);
    }

    // Inbound: websocket -> hub. Rate-limit por socket = TOKEN BUCKET
    // (600 burst / 300 sustained) — ver regressão R6 e os testes em rate_limit.rs.
    // Uma janela fixa apertada cortava o anfitrião na rajada de ICE. NÃO voltar
    // a janela fixa: o bucket absorve a rajada legítima.
    let mut rl = crate::rate_limit::TokenBucket::new(600.0, 300.0);
    loop {
        // O laço também acorda por `shutdown`: é assim que um transbordo da
        // fila de saída (consumidor lento) termina a sessão de forma ordenada
        // — com a saída do laço a correr a limpeza normal do peer, em vez de
        // deixar um peer na sala com o caminho de saída morto.
        let msg = tokio::select! {
            incoming = stream.next() => match incoming {
                Some(Ok(m)) => {
                    // QUALQUER quadro conta como sinal de vida — incluindo o
                    // Pong, que o browser envia sozinho em resposta ao Ping.
                    // É isto que o escritor lê para decidir se vale a pena
                    // continuar a falar para o vazio.
                    visto_em.store(base.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
                    m
                }
                _ => break,
            },
            _ = shutdown.notified() => {
                tracing::warn!(%room_id, %peer_id, "sessão terminada: sessão da conta terminada ou fila de saída em transbordo");
                break;
            }
        };
        if !rl.allow() {
            tracing::warn!(%peer_id, "flood de mensagens WS (token bucket esgotado) — a desligar");
            break;
        }
        match msg {
            Message::Text(text) => match serde_json::from_str::<ClientMsg>(&text) {
                // Uma fonte do estúdio: lista de PERMITIDAS (ADR-0014 §2.1).
                Ok(m) if source.is_some() && !crate::studio_realtime::source_may_send(&m) => {
                    let _ = tx.send(ServerMsg::Error {
                        message: "source.forbidden_message".into(),
                    });
                }
                Ok(ClientMsg::StudioTally { program, preview }) => {
                    crate::studio_realtime::on_tally(&state, room_id, peer_id, program, preview)
                        .await;
                }
                Ok(ClientMsg::StudioCommand {
                    source_id,
                    command_id,
                    command,
                }) => {
                    crate::studio_realtime::on_command(
                        &state, room_id, peer_id, source_id, command_id, command,
                    )
                    .await;
                }
                Ok(ClientMsg::StudioSourceStatus { status }) => match &source {
                    Some(s) => {
                        crate::studio_realtime::on_status(&state, room_id, s, peer_id, status)
                    }
                    None => {
                        let _ = tx.send(ServerMsg::Error {
                            message: "studio.not_a_source".into(),
                        });
                    }
                },
                Ok(ClientMsg::StudioCommandResult {
                    command_id,
                    ok,
                    error,
                }) => match &source {
                    Some(s) => crate::studio_realtime::on_command_result(
                        &state, room_id, s, peer_id, command_id, ok, error,
                    ),
                    None => {
                        let _ = tx.send(ServerMsg::Error {
                            message: "studio.not_a_source".into(),
                        });
                    }
                },
                Ok(
                    msg @ (ClientMsg::SfuOffer { .. }
                    | ClientMsg::SfuAnswer { .. }
                    | ClientMsg::SfuIce { .. }),
                ) if sfu_mode => {
                    if let Err(e) = state.sfu.on_client_msg(room_id, peer_id, msg).await {
                        tracing::warn!(%room_id, %peer_id, error = %e, "sfu message failed");
                    }
                }
                Ok(ClientMsg::BreakoutsCreate {
                    count,
                    minutes,
                    assign,
                }) if is_host => match BreakoutAssign::parse(assign.as_deref()) {
                    Some(assign) => {
                        breakouts_create(&state, room_id, user_id, count, minutes, assign).await;
                    }
                    None => {
                        let _ = tx.send(ServerMsg::Error {
                            message: "breakouts: assign tem de ser 'auto' ou 'manual'".into(),
                        });
                    }
                },
                Ok(ClientMsg::BreakoutsBroadcast { text }) => {
                    // Autorização lida do HUB e não do `is_host` do arranque
                    // do socket: esse fica velho depois de um `TransferHost`.
                    if state.hub.is_host(room_id, peer_id) {
                        breakouts_broadcast(&state, room_id, peer_id, &text);
                    }
                }
                Ok(ClientMsg::BreakoutRename { code, label }) if is_host => {
                    breakout_rename(&state, room_id, &code, &label);
                }
                Ok(ClientMsg::BreakoutAdd) if is_host => {
                    breakout_add(&state, room_id, user_id).await;
                }
                Ok(ClientMsg::BreakoutMoveUser { name, code }) if is_host => {
                    breakout_move_user(&state, room_id, &name, &code);
                }
                Ok(ClientMsg::BreakoutsClose) if is_host => {
                    breakouts_close(&state, room_id);
                }
                Ok(ClientMsg::DubListen { lang }) if sfu_mode => {
                    // Quem OUVE escolhe sozinho — não precisa de ser anfitrião.
                    // Pedir uma língua que a sala não tem ligada não é erro:
                    // simplesmente não há pista, e o cliente fica no original.
                    state.sfu.set_dub_language(room_id, peer_id, lang).await;
                }
                Ok(ClientMsg::DubLanguage { lang, on }) if sfu_mode => {
                    // Reverificado no hub, e não com o `is_host` do socket: esse
                    // fica velho depois de um `TransferHost`.
                    if state.hub.is_host(room_id, peer_id) {
                        crate::dubbing::set_language(&state, room_id, peer_id, user_id, &lang, on)
                            .await;
                    }
                }
                Ok(ClientMsg::VideoInterest { peers, quality }) if sfu_mode => {
                    // Limite defensivo: o cliente não define quantas
                    // subscrições o servidor mantém abertas.
                    let mut peers = peers;
                    peers.truncate(64);
                    state
                        .sfu
                        .set_video_interest(room_id, peer_id, peers, quality)
                        .await;
                }
                Ok(ClientMsg::ScreenShare { on }) if sfu_mode => {
                    // Não-anfitrião só partilha com autorização do anfitrião
                    // (share-grant) — validado AQUI, não confiado no cliente.
                    if on && !is_host && !state.hub.share_allowed(room_id, peer_id) {
                        state.hub.send_to(
                            room_id,
                            peer_id,
                            ServerMsg::Error {
                                message: "A partilha de ecrã requer autorização do anfitrião"
                                    .into(),
                            },
                        );
                        continue;
                    }
                    state.sfu.set_screen(room_id, peer_id, on).await;
                    state.hub.set_presenter(room_id, peer_id, on);
                    // Aviso fiável a todos: quem parou de apresentar limpa já a
                    // apresentação nos recetores (sem esperar por eventos de
                    // track). Ao ligar, ajuda a preparar o palco (#1/#2).
                    state.hub.broadcast(
                        room_id,
                        peer_id,
                        ServerMsg::Presenting { from: peer_id, on },
                    );
                }
                Ok(ClientMsg::DeviceChoice { phone_id, keep }) => {
                    // Só a perna DESTA pessoa: um id de outra chamada não faz nada.
                    let Some((_, call_id)) = state
                        .hub
                        .phone_legs_of(room_id, user_id)
                        .into_iter()
                        .find(|(leg, _)| *leg == phone_id)
                    else {
                        // Já não está cá (desligou entretanto) ou não é desta pessoa: a
                        // resposta é a mesma, sem dizer qual — e o diálogo não fica preso.
                        let _ = tx.send(ServerMsg::DuplicateResolved {
                            phone_id,
                            outcome: "gone".into(),
                        });
                        continue;
                    };
                    let outcome = match keep {
                        DeviceKeep::Both => "both",
                        DeviceKeep::Meet => {
                            // Cala-se SEMPRE primeiro: o `hupall` responde `+OK` mesmo quando não
                            // apanha nenhum canal, e a perna não pode ficar na sala de microfone aberto.
                            if let Some(p) = state.hub.phone.get() {
                                p.set_muted(phone_id, true);
                            }
                            state
                                .hub
                                .update_external(room_id, phone_id, |_, _, mic| *mic = false);
                            let desligou = match (call_id, state.telephony.originator.clone()) {
                                (Some(c), Some(o)) => o.hangup(c).await.is_ok(),
                                _ => false,
                            };
                            if desligou {
                                "hung_up"
                            } else {
                                // Sem como desligar (uma chamada que entrou por ramal+PIN): fica
                                // sem som e a pessoa desliga-a no aparelho.
                                "muted"
                            }
                        }
                    };
                    let _ = tx.send(ServerMsg::DuplicateResolved {
                        phone_id,
                        outcome: outcome.into(),
                    });
                }
                Ok(ClientMsg::ServerRecord {
                    active,
                    e2ee_key,
                    confirmed,
                }) if is_host && sfu_mode => {
                    // «Avisar antes de gravar» é imposto AQUI, não no cliente:
                    // sem a confirmação explícita a gravação não começa.
                    let needs_confirmation = active
                        && {
                            let warn = crate::account::load_join_preferences(&state.db, user_id)
                                .await
                                .map(|p| p.warn_before_recording)
                                .unwrap_or(false);
                            delonix_meet_domain::identity::join_preferences::recording_start_decision(
                            warn, confirmed,
                        ) == delonix_meet_domain::identity::join_preferences::RecordingStart::ConfirmationRequired
                        };
                    if needs_confirmation {
                        let _ = tx.send(ServerMsg::RecordingConfirmationRequired);
                    } else if active {
                        // Chave E2EE (se cedida): 32 bytes AES-256 em base64.
                        use base64::Engine as _;
                        let key = e2ee_key
                            .as_ref()
                            .map(|s| s.expose())
                            .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                            .filter(|k| k.len() == 32);
                        if state
                            .sfu
                            .start_recording(
                                room_id,
                                user_id,
                                &username,
                                key,
                                &state.config.recordings_dir,
                            )
                            .await
                        {
                            state.hub.broadcast_all(
                                room_id,
                                ServerMsg::ServerRecording {
                                    active: true,
                                    by: username.clone(),
                                },
                            );
                        }
                    } else if let Some(session) = state.sfu.stop_recording(room_id).await {
                        crate::recorder::finalize(state.clone(), room_id, session);
                        state.hub.broadcast_all(
                            room_id,
                            ServerMsg::ServerRecording {
                                active: false,
                                by: username.clone(),
                            },
                        );
                    }
                }
                Ok(ClientMsg::PollClose { poll }) => {
                    // Fecho + revelação via hub (valida anfitrião); o resultado
                    // final persiste no meeting da sala (jsonb `polls`) — as
                    // sondagens/quizzes ficam guardadas com a reunião.
                    if let Some(p) = state.hub.close_poll(room_id, peer_id, poll) {
                        let db = state.db.clone();
                        tokio::spawn(async move {
                            let code: Option<(String,)> =
                                sqlx::query_as("SELECT code FROM rooms WHERE id = $1")
                                    .bind(room_id)
                                    .fetch_optional(&db)
                                    .await
                                    .ok()
                                    .flatten();
                            let Some((code,)) = code else { return };
                            let mut counts = vec![0u32; p.options.len()];
                            for v in p.votes.values() {
                                if let Some(c) = counts.get_mut(*v) {
                                    *c += 1;
                                }
                            }
                            let right = p
                                .correct
                                .map(|c| p.votes.values().filter(|&&v| v == c).count())
                                .unwrap_or(0);
                            let entry = serde_json::json!([{
                                "question": p.question,
                                "options": p.options,
                                "counts": counts,
                                "correct": p.correct,
                                "total_votes": p.votes.len(),
                                "total_right": right,
                                "total_wrong": p.votes.len().saturating_sub(right),
                                "by": p.by,
                            }]);
                            let _ = sqlx::query(
                                "UPDATE meetings SET polls = polls || $1::jsonb
                                 WHERE room_code = $2",
                            )
                            .bind(entry)
                            .bind(&code)
                            .execute(&db)
                            .await;
                        });
                    }
                    if let Some(b) = state.redis_bus.as_ref() {
                        let b = b.clone();
                        tokio::spawn(async move {
                            crate::redis_state::poll_close(b.conn.clone(), room_id, poll).await;
                        });
                    }
                }
                Ok(ClientMsg::PromoteAdmit { to, allowed }) => {
                    // O papel muda em memória no hub; a PERSISTÊNCIA (para quem
                    // cair e voltar) é IO e fica aqui, fora do lock do hub.
                    // Um convidado sem conta não tem `users.id` para persistir
                    // (e o hub recusa-lhe o papel).
                    let alvo = if state.hub.is_host(room_id, peer_id)
                        && to != peer_id
                        && !state.hub.is_guest(room_id, to)
                    {
                        state.hub.user_id_of(room_id, to)
                    } else {
                        None
                    };
                    if !state.hub.handle(
                        room_id,
                        peer_id,
                        ClientMsg::PromoteAdmit { to, allowed },
                        state.redis_bus.as_ref(),
                    ) {
                        break;
                    }
                    if let Some(alvo) = alvo {
                        let st = state.clone();
                        tokio::spawn(async move {
                            if let Err(e) = crate::rooms::set_room_admitter(
                                &st, room_id, alvo, user_id, allowed,
                            )
                            .await
                            {
                                tracing::warn!(%room_id, error = %e, "não persisti o co-anfitrião de admissões");
                            }
                        });
                    }
                }
                Ok(client_msg) => {
                    if !state
                        .hub
                        .handle(room_id, peer_id, client_msg, state.redis_bus.as_ref())
                    {
                        break;
                    }
                }
                Err(_) => {
                    let _ = tx.send(ServerMsg::Error {
                        message: "invalid message".into(),
                    });
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
    }

    if let Some(s) = &source {
        crate::studio_realtime::on_source_left(&state, room_id, s, peer_id);
    }
    if sfu_mode {
        // Última pessoa a sair leva a gravação órfã para finalização. Isto é
        // SÓ sobre a sessão de media (SFU) — não é o sinal de "a reunião
        // acabou" em geral (uma sala `mesh`, ou uma sessão SFU que nunca
        // chegou a negociar media, nunca passaria por aqui). Esse sinal é o
        // `leave()`/`expire_disconnected()` do `hub`, mais abaixo e no cron de
        // `lib.rs` — ver `meetings::on_room_emptied`.
        if let Some(session) = state.sfu.remove_peer(room_id, peer_id).await {
            tracing::info!(%room_id, "room empty — finalizing server recording");
            crate::recorder::finalize(state.clone(), room_id, session);
        }
    }
    // O lugar fica RESERVADO durante a janela de graça (R91) em vez de se
    // perder já. Quem sair de propósito não passa por aqui com reserva: o
    // cliente apaga o segredo antes de fechar, por isso a reserva expira sem
    // ninguém a reclamar e transforma-se numa saída normal.
    //
    // A varredura que a transforma em saída corre em `main.rs`; aqui só se
    // marca. Fazer o `leave` com um `sleep` neste ponto prenderia a tarefa do
    // socket durante a janela inteira, e uma sala com muita rotação acumularia
    // tarefas adormecidas sem tecto.
    //
    // Mas se ESTE `leave` imediato (só acontece quando `disconnect` encontra
    // o peer já ausente — raro, ex. kick concorrente) deixar a sala vazia,
    // avisa logo: não há razão para esperar pela varredura se já se sabe.
    let esvaziou = if state.hub.disconnect(room_id, peer_id) {
        false
    } else {
        state.hub.leave(room_id, peer_id)
    };
    if esvaziou {
        let st = state.clone();
        tokio::spawn(async move {
            crate::meetings::on_room_emptied(st, room_id).await;
        });
    }
    if let Some(parent) = breakout_parent_of(&state, room_id) {
        broadcast_breakout_state(&state, parent);
    }
    writer.abort();
    tracing::info!(%room_id, %peer_id, "peer socket closed — seat reserved");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Capacidade generosa nos testes: nenhum teste deste módulo exercita o
    /// transbordo (esse tem os seus próprios, em `bounded_queue`).
    const TEST_CAP: usize = 512;

    fn peer() -> (Uuid, PeerTx, mpsc::Receiver<ServerMsg>) {
        let (tx, rx, _shutdown) =
            PeerTx::new(TEST_CAP, Arc::new(crate::metrics::Metrics::default()));
        (Uuid::new_v4(), tx, rx)
    }

    /// Como o `drain`, mas DEVOLVE o que tirou: um teste que precisa de provar
    /// que uma mensagem chegou não pode usar o que a deita fora.
    fn recolher(rx: &mut mpsc::Receiver<ServerMsg>) -> Vec<ServerMsg> {
        let mut v = Vec::new();
        while let Ok(m) = rx.try_recv() {
            v.push(m);
        }
        v
    }

    fn drain(rx: &mut mpsc::Receiver<ServerMsg>) {
        while rx.try_recv().is_ok() {}
    }

    // ---------------------------------------------------------------
    //  Formato do fio (o que o cliente manda tem de ser aceite)
    // ---------------------------------------------------------------
    //
    // Um `ClientMsg` que não desserializa é DESCARTADO EM SILÊNCIO pelo
    // handler — não há erro, não há log, a funcionalidade simplesmente não
    // acontece. É a classe de falha mais cara que há neste ficheiro, e a
    // única defesa é testar o formato exacto que o cliente escreve.

    #[test]
    fn o_segredo_nunca_aparece_num_debug() {
        // A armadilha concreta: o `ClientMsg` deriva `Debug` e a chave E2EE
        // cedida pelo anfitrião viaja lá dentro. Um `tracing::debug!(?msg)`
        // acrescentado por boas razões punha a chave AES-256 da sala no
        // ficheiro de log, em base64, pronta a ler.
        let chave = "c2VjcmV0by1xdWUtbmFvLXBvZGUtYXBhcmVjZXI=";
        let msg = ClientMsg::ServerRecord {
            active: true,
            e2ee_key: Some(Secret(chave.to_string())),
            confirmed: false,
        };
        let s = format!("{msg:?}");
        assert!(!s.contains(chave), "a chave apareceu no Debug: {s}");
        assert!(
            s.contains("redigido"),
            "e tem de ficar claro que foi redigido"
        );
    }

    #[test]
    fn o_segredo_continua_a_desserializar_do_json_do_cliente() {
        // A redacção não pode partir o fio: o cliente manda a chave como uma
        // string simples e tem de continuar a ser aceite.
        let raw = r#"{"type":"server-record","active":true,"e2ee_key":"QUJD"}"#;
        let msg: ClientMsg = serde_json::from_str(raw).expect("o cliente escreve isto");
        match msg {
            ClientMsg::ServerRecord {
                active, e2ee_key, ..
            } => {
                assert!(active);
                assert_eq!(e2ee_key.as_ref().map(|s| s.expose()), Some("QUJD"));
            }
            _ => panic!("variante errada"),
        }
    }

    #[test]
    fn gravar_sem_ceder_chave_continua_a_funcionar() {
        // Sala sem E2EE: o campo não vem, e isso não é um erro.
        let raw = r#"{"type":"server-record","active":true}"#;
        let msg: ClientMsg = serde_json::from_str(raw).unwrap();
        match msg {
            ClientMsg::ServerRecord { e2ee_key, .. } => assert!(e2ee_key.is_none()),
            _ => panic!("variante errada"),
        }
    }

    #[test]
    fn video_interest_aceita_a_sugestao_de_qualidade() {
        let id = Uuid::new_v4();
        let raw =
            format!(r#"{{"type":"video-interest","peers":["{id}"],"quality":{{"{id}":"q"}}}}"#);
        let msg: ClientMsg = serde_json::from_str(&raw).expect("o cliente escreve isto");
        match msg {
            ClientMsg::VideoInterest { peers, quality } => {
                assert_eq!(peers, vec![id]);
                let q = quality.expect("a sugestão tem de chegar");
                assert_eq!(q.get(&id).map(|s| s.as_str()), Some("q"));
            }
            _ => panic!("desserializou para a variante errada"),
        }
    }

    #[test]
    fn video_interest_sem_qualidade_continua_a_ser_aceite() {
        // Cliente com a app em cache antiga: tem de continuar a funcionar.
        let id = Uuid::new_v4();
        let raw = format!(r#"{{"type":"video-interest","peers":["{id}"]}}"#);
        let msg: ClientMsg = serde_json::from_str(&raw).expect("cliente antigo");
        match msg {
            ClientMsg::VideoInterest { quality, .. } => assert!(quality.is_none()),
            _ => panic!("variante errada"),
        }
    }

    // ---------------------------------------------------------------
    //  Filas de saída limitadas (Programa I §3.2 — backpressure)
    // ---------------------------------------------------------------

    fn tiny_queue(
        cap: usize,
    ) -> (
        PeerTx,
        mpsc::Receiver<ServerMsg>,
        Arc<tokio::sync::Notify>,
        Arc<crate::metrics::Metrics>,
    ) {
        let m = Arc::new(crate::metrics::Metrics::default());
        let (tx, rx, sd) = PeerTx::new(cap, m.clone());
        (tx, rx, sd, m)
    }

    fn ephemeral() -> ServerMsg {
        ServerMsg::Reaction {
            from: Uuid::new_v4(),
            username: "a".into(),
            emoji: "👍".into(),
        }
    }

    fn protocol() -> ServerMsg {
        ServerMsg::SfuOffer { sdp: "v=0".into() }
    }

    #[tokio::test]
    async fn full_queue_drops_ephemeral_and_keeps_the_socket() {
        let (tx, _rx, shutdown, m) = tiny_queue(4);
        for _ in 0..4 {
            assert!(tx.send(ephemeral()), "a fila ainda tinha espaço");
        }
        // Cheia: a reacção seguinte perde-se, mas o socket sobrevive — perder
        // um emoji não justifica derrubar a sessão de ninguém.
        assert!(!tx.send(ephemeral()));
        assert_eq!(m.ws_queue_dropped_total.load(Relaxed), 1);
        assert_eq!(m.ws_slow_consumer_kills_total.load(Relaxed), 0);

        // E ninguém pediu para fechar o socket.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), shutdown.notified())
                .await
                .is_err(),
            "descartar uma mensagem efémera não pode fechar o socket"
        );
    }

    #[tokio::test]
    async fn full_queue_closes_the_socket_on_a_protocol_message() {
        let (tx, _rx, shutdown, m) = tiny_queue(2);
        assert!(tx.send(protocol()));
        assert!(tx.send(protocol()));

        // Cheia com sinalização por entregar: entregar meio protocolo deixaria
        // o cliente a acreditar num estado que o servidor já não tem. Fecha-se.
        assert!(!tx.send(protocol()));
        assert_eq!(m.ws_slow_consumer_kills_total.load(Relaxed), 1);
        assert_eq!(m.ws_queue_dropped_total.load(Relaxed), 0);

        tokio::time::timeout(std::time::Duration::from_millis(200), shutdown.notified())
            .await
            .expect("o laço do socket tinha de ser acordado para terminar");
    }

    #[tokio::test]
    async fn a_stalled_socket_is_only_killed_once() {
        let (tx, _rx, _shutdown, m) = tiny_queue(1);
        assert!(tx.send(protocol()));
        // A sala continua a difundir para um peer que já está a ser fechado.
        for _ in 0..20 {
            assert!(!tx.send(protocol()));
        }
        assert_eq!(
            m.ws_slow_consumer_kills_total.load(Relaxed),
            1,
            "um socket em transbordo é UMA morte, não uma por difusão"
        );
    }

    #[tokio::test]
    async fn draining_the_queue_lets_delivery_resume() {
        let (tx, mut rx, _shutdown, _m) = tiny_queue(2);
        assert!(tx.send(protocol()));
        assert!(tx.send(protocol()));
        assert!(!tx.send(protocol()));
        // O cliente recupera (a rede voltou) e o writer drena.
        drain(&mut rx);
        assert!(tx.send(protocol()), "fila drenada volta a aceitar");
    }

    #[tokio::test]
    async fn high_water_mark_tracks_the_worst_backlog() {
        let (tx, mut rx, _shutdown, m) = tiny_queue(8);
        for _ in 0..5 {
            tx.send(protocol());
        }
        assert_eq!(m.ws_queue_high_water.load(Relaxed), 5);
        // A marca de água é máxima histórica: drenar não a baixa.
        drain(&mut rx);
        tx.send(protocol());
        assert_eq!(m.ws_queue_high_water.load(Relaxed), 5);
    }

    #[test]
    fn only_ephemeral_messages_are_droppable() {
        // O que se pode perder: substituído pela versão final, ou efémero.
        assert!(ephemeral().is_droppable());
        assert!(ServerMsg::TranscriptInterim {
            from: Uuid::new_v4(),
            username: "a".into(),
            text: "par".into()
        }
        .is_droppable());

        // O que NUNCA se pode perder: protocolo e estado autoritativo.
        assert!(!protocol().is_droppable());
        assert!(!ServerMsg::Kicked.is_droppable());
        assert!(!ServerMsg::Denied.is_droppable());
        assert!(!ServerMsg::RoomSettings {
            locked: true,
            host_share_only: false,
            chat_on: true,
            allow_unmute: true,
            waiting_room: false,
        }
        .is_droppable());
        // Os controlos de anfitrião são ESTADO AUTORITATIVO (R92): se uma fila
        // cheia pudesse descartar um «silenciar todos», alguém ficava com o
        // microfone aberto numa sala que o anfitrião julgava fechada — e a
        // troca de anfitrião perdida deixava a sala com dois, ou com nenhum.
        assert!(!ServerMsg::MutedAll {
            by: Uuid::new_v4(),
            allow_unmute: false
        }
        .is_droppable());
        assert!(!ServerMsg::HostChanged {
            from: Uuid::new_v4(),
            to: Uuid::new_v4()
        }
        .is_droppable());
        assert!(!ServerMsg::ForceCamOff.is_droppable());
        assert!(!ServerMsg::PeerLeft {
            peer_id: Uuid::new_v4()
        }
        .is_droppable());
        // A legenda FINAL alimenta a ata — não é descartável, ao contrário da parcial.
        assert!(!ServerMsg::Transcript {
            from: Uuid::new_v4(),
            username: "a".into(),
            text: "final".into(),
            lang: None,
        }
        .is_droppable());
    }

    #[tokio::test]
    async fn join_announces_and_returns_roster() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();

        let roster_a = hub.join(room, a, a, "alice".into(), true, true, false, tx_a);
        assert!(roster_a.roster.is_empty());

        // O anúncio de entrada vai para TODA a sala, incluindo quem entra — ver
        // `joiner_also_receives_its_own_announcement`. A primeira mensagem da
        // Alice é a dela própria, e é preciso descartá-la antes de esperar pela
        // do Bob. Foi esta mudança de semântica que deixou este teste (e mais
        // três) marcados como `#[ignore]`, a não proteger nada.
        drain(&mut rx_a);

        let roster_b = hub.join(room, b, b, "bob".into(), false, false, false, tx_b);
        assert_eq!(roster_b.roster.len(), 1);
        assert_eq!(roster_b.roster[0].peer_id, a);
        assert_eq!(roster_b.roster[0].username, "alice");
        assert!(roster_b.roster[0].host, "alice é anfitriã");

        match rx_a.recv().await.unwrap() {
            ServerMsg::PeerJoined { peer } => {
                assert_eq!(peer.peer_id, b);
                assert!(!peer.host);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// Os dois que entram ao mesmo tempo vêem-se: a lista do `joined` é a do
    /// momento em que sai, porque o cliente troca a dele por ela.
    #[tokio::test]
    async fn quem_entra_antes_do_joined_do_outro_vem_na_lista() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        let entrada = hub.join(room, a, a, "ana".into(), true, true, false, tx_a.clone());
        // O Bruno entra enquanto o servidor ainda prepara a resposta da Ana.
        hub.join(room, b, b, "bruno".into(), false, false, false, tx_b);
        drain(&mut rx_a);
        hub.send_joined(room, a, &tx_a, entrada);
        match rx_a.recv().await.unwrap() {
            ServerMsg::Joined { peer_id, peers, .. } => {
                assert_eq!(peer_id, a);
                assert_eq!(peers.iter().map(|p| p.peer_id).collect::<Vec<_>>(), [b]);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// O anúncio de entrada vai para TODA a sala — incluindo quem entra.
    ///
    /// Não é uma opinião sobre o desenho: é o que `broadcast_all_local` faz, e
    /// os quatro testes que estiveram anos marcados como `#[ignore]` assumiam o
    /// contrário. Ficar escrito impede que a próxima pessoa a lê-los conclua
    /// que o hub está partido — e obriga quem mudar isto a mudar aqui também.
    #[tokio::test]
    async fn joiner_also_receives_its_own_announcement() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        hub.join(room, a, a, "alice".into(), false, false, false, tx_a);

        match rx_a.recv().await.unwrap() {
            ServerMsg::PeerJoined { peer } => assert_eq!(
                peer.peer_id, a,
                "a primeira mensagem de quem entra é o anúncio DELE PRÓPRIO"
            ),
            other => panic!("esperava o próprio anúncio, veio: {other:?}"),
        }
    }

    #[tokio::test]
    async fn offer_is_routed_to_target_only() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        let (b, tx_b, mut rx_b) = peer();
        let (c, tx_c, mut rx_c) = peer();
        hub.join(room, a, a, "a".into(), false, false, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        hub.join(room, c, c, "c".into(), false, false, false, tx_c);
        drain(&mut rx_b);
        drain(&mut rx_c);

        hub.handle(
            room,
            a,
            ClientMsg::Offer {
                to: b,
                sdp: "sdp-offer".into(),
            },
            None,
        );

        match rx_b.recv().await.unwrap() {
            ServerMsg::Offer { from, sdp } => {
                assert_eq!(from, a);
                assert_eq!(sdp, "sdp-offer");
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(
            rx_c.try_recv().is_err(),
            "c must not receive a targeted offer"
        );
    }

    #[tokio::test]
    async fn chat_broadcasts_to_everyone_else() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, mut rx_b) = peer();
        hub.join(room, a, a, "alice".into(), false, false, false, tx_a);
        hub.join(room, b, b, "bob".into(), false, false, false, tx_b);
        drain(&mut rx_a);

        hub.handle(
            room,
            b,
            ClientMsg::Chat {
                text: "olá!".into(),
                reply_to: None,
                client_id: None,
                to: None,
            },
            None,
        );

        match rx_a.recv().await.unwrap() {
            ServerMsg::Chat {
                from,
                username,
                text,
                ..
            } => {
                assert_eq!(from, b);
                assert_eq!(username, "bob");
                assert_eq!(text, "olá!");
            }
            other => panic!("unexpected: {other:?}"),
        }
        // `rx_b` ainda tem o anúncio de entrada do próprio b — descarta-se antes
        // de afirmar que o chat não volta ao remetente, senão o que se apanha é
        // o `PeerJoined` e não um eco.
        drain(&mut rx_b);
        assert!(
            rx_b.try_recv().is_err(),
            "sender must not echo its own chat"
        );
    }

    #[tokio::test]
    async fn leave_notifies_and_cleans_empty_rooms() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        hub.join(room, a, a, "a".into(), false, false, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        drain(&mut rx_a);

        hub.leave(room, b);
        match rx_a.recv().await.unwrap() {
            ServerMsg::PeerLeft { peer_id } => assert_eq!(peer_id, b),
            other => panic!("unexpected: {other:?}"),
        }
        assert_eq!(hub.room_size(room), 1);

        hub.leave(room, a);
        assert_eq!(hub.room_size(room), 0);
        assert!(
            hub.rooms.is_empty(),
            "empty rooms must be garbage-collected"
        );
    }

    #[tokio::test]
    async fn rooms_are_isolated() {
        let hub = SignalingHub::default();
        let room1 = Uuid::new_v4();
        let room2 = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        let (b, tx_b, mut rx_b) = peer();
        hub.join(room1, a, a, "a".into(), false, false, false, tx_a);
        hub.join(room2, b, b, "b".into(), false, false, false, tx_b);

        hub.handle(
            room1,
            a,
            ClientMsg::Chat {
                text: "room1 only".into(),
                reply_to: None,
                client_id: None,
                to: None,
            },
            None,
        );
        // Sem descartar o anúncio de entrada do próprio b, o que este teste
        // apanhava era essa mensagem — e acusava uma fuga entre salas que não
        // existe. O invariante a provar é que o chat da sala 1 não chega à 2.
        drain(&mut rx_b);
        hub.handle(
            room1,
            a,
            ClientMsg::Chat {
                text: "outra vez só na sala 1".into(),
                reply_to: None,
                client_id: None,
                to: None,
            },
            None,
        );
        assert!(rx_b.try_recv().is_err(), "messages must never cross rooms");
        assert!(!hub.send_to(room1, b, ServerMsg::PeerLeft { peer_id: a }));
    }

    #[tokio::test]
    async fn waiting_guest_is_admitted_by_host_only() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, mut rx_h) = peer();
        let (other, tx_o, _rx_o) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        hub.join(
            room,
            other,
            other,
            "other".into(),
            false,
            false,
            false,
            tx_o,
        );
        drain(&mut rx_h);

        let guest = Uuid::new_v4();
        let (admit_tx, mut admit_rx) = oneshot::channel();
        hub.add_waiting(room, guest, "guest".into(), admit_tx);

        // Anfitrião é notificado.
        match rx_h.recv().await.unwrap() {
            ServerMsg::WaitingJoin { peer } => assert_eq!(peer.peer_id, guest),
            other => panic!("unexpected: {other:?}"),
        }

        // Um não-anfitrião a tentar admitir é ignorado.
        hub.handle(room, other, ClientMsg::Admit { to: guest }, None);
        assert!(admit_rx.try_recv().is_err(), "non-host must not admit");

        // O anfitrião admite.
        hub.handle(room, host, ClientMsg::Admit { to: guest }, None);
        assert_eq!(admit_rx.await, Ok(true));
    }

    /// Mil ligações com o mesmo token não enchem a sala de espera: cada uma
    /// substitui a anterior, o anfitrião vê UMA entrada, e as ligações que
    /// ficaram para trás terminam sem decisão (plano de lacunas, S4).
    #[tokio::test]
    async fn one_identity_waits_once_however_many_sockets_it_opens() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, mut rx_h) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        drain(&mut rx_h);

        let subject = Uuid::new_v4();
        let mut receivers = Vec::new();
        let mut last = Uuid::nil();
        for _ in 0..1000 {
            let (admit_tx, admit_rx) = oneshot::channel();
            last = Uuid::new_v4();
            assert!(hub.add_waiting_for(
                room,
                last,
                Some(subject),
                "convidado".into(),
                JoinExtras::default(),
                admit_tx,
            ));
            receivers.push(admit_rx);
        }
        let waiting = hub.waiting_list(room);
        assert_eq!(waiting.len(), 1, "uma espera por identidade");
        assert_eq!(waiting[0].peer_id, last, "fica a ligação mais recente");

        // As 999 que ficaram para trás perderam o emissor: terminam sem decisão.
        let current = receivers.pop().unwrap();
        for mut rx in receivers {
            assert!(matches!(
                rx.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ));
        }
        // E a que ficou é admitida normalmente.
        hub.handle(room, host, ClientMsg::Admit { to: last }, None);
        assert_eq!(current.await, Ok(true));
    }

    /// Identidades DIFERENTES somam-se, até ao tecto; a seguinte é recusada e
    /// não entra na lista. Uma espera que sai liberta o lugar.
    #[tokio::test]
    async fn the_waiting_room_has_a_ceiling() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let mut kept = Vec::new();
        let mut first = Uuid::nil();
        for i in 0..WAITING_ROOM_MAX {
            let (admit_tx, admit_rx) = oneshot::channel();
            let id = Uuid::new_v4();
            if i == 0 {
                first = id;
            }
            assert!(hub.add_waiting_for(
                room,
                id,
                Some(Uuid::new_v4()),
                format!("g{i}"),
                JoinExtras::default(),
                admit_tx,
            ));
            kept.push(admit_rx);
        }
        let (admit_tx, _admit_rx) = oneshot::channel();
        let extra = Uuid::new_v4();
        assert!(
            !hub.add_waiting_for(
                room,
                extra,
                Some(Uuid::new_v4()),
                "a mais".into(),
                JoinExtras::default(),
                admit_tx,
            ),
            "acima do tecto recusa"
        );
        assert_eq!(hub.waiting_list(room).len(), WAITING_ROOM_MAX);

        hub.remove_waiting(room, first);
        let (admit_tx, _admit_rx2) = oneshot::channel();
        assert!(hub.add_waiting_for(
            room,
            extra,
            Some(Uuid::new_v4()),
            "agora cabe".into(),
            JoinExtras::default(),
            admit_tx,
        ));
        assert_eq!(hub.waiting_list(room).len(), WAITING_ROOM_MAX);
    }

    /// `promote-admit` (o web enviava-o e o servidor recusava-o): o anfitrião
    /// promove um participante, que passa a ver a sala de espera e a admitir;
    /// revogado, deixa de admitir. Um não-anfitrião não promove ninguém.
    #[tokio::test]
    async fn host_promotes_co_admitter_who_can_then_admit() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, mut rx_h) = peer();
        let (co, tx_c, mut rx_c) = peer();
        let (other, tx_o, mut rx_o) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        hub.join(room, co, co, "co".into(), false, false, false, tx_c);
        hub.join(
            room,
            other,
            other,
            "other".into(),
            false,
            false,
            false,
            tx_o,
        );

        let guest = Uuid::new_v4();
        let (admit_tx, mut admit_rx) = oneshot::channel();
        hub.add_waiting(room, guest, "guest".into(), admit_tx);
        drain(&mut rx_h);
        drain(&mut rx_c);
        drain(&mut rx_o);

        // Um não-anfitrião não promove.
        hub.handle(
            room,
            other,
            ClientMsg::PromoteAdmit {
                to: co,
                allowed: true,
            },
            None,
        );
        assert!(recolher(&mut rx_c).is_empty());
        hub.handle(room, co, ClientMsg::Admit { to: guest }, None);
        assert!(admit_rx.try_recv().is_err(), "sem promoção não admite");

        // O anfitrião promove: o promovido sabe, vê a fila, e a sala vê o crachá.
        hub.handle(
            room,
            host,
            ClientMsg::PromoteAdmit {
                to: co,
                allowed: true,
            },
            None,
        );
        let got = recolher(&mut rx_c);
        assert!(
            got.iter()
                .any(|m| matches!(m, ServerMsg::AdmitRole { allowed: true })),
            "{got:?}"
        );
        assert!(
            got.iter()
                .any(|m| matches!(m, ServerMsg::WaitingJoin { peer } if peer.peer_id == guest)),
            "o promovido vê quem já esperava: {got:?}"
        );
        assert!(recolher(&mut rx_o).iter().any(
            |m| matches!(m, ServerMsg::PeerRole { peer_id, can_admit: true, .. } if *peer_id == co)
        ));

        // E admite.
        hub.handle(room, co, ClientMsg::Admit { to: guest }, None);
        assert_eq!(admit_rx.await, Ok(true));

        // Novas entradas na fila chegam ao co-anfitrião, não aos outros.
        drain(&mut rx_o);
        drain(&mut rx_c);
        let guest2 = Uuid::new_v4();
        let (admit_tx2, mut admit_rx2) = oneshot::channel();
        hub.add_waiting(room, guest2, "guest2".into(), admit_tx2);
        assert!(recolher(&mut rx_c)
            .iter()
            .any(|m| matches!(m, ServerMsg::WaitingJoin { .. })));
        assert!(!recolher(&mut rx_o)
            .iter()
            .any(|m| matches!(m, ServerMsg::WaitingJoin { .. })));

        // Revogado: deixa de admitir.
        hub.handle(
            room,
            host,
            ClientMsg::PromoteAdmit {
                to: co,
                allowed: false,
            },
            None,
        );
        assert!(recolher(&mut rx_c)
            .iter()
            .any(|m| matches!(m, ServerMsg::AdmitRole { allowed: false })));
        hub.handle(room, co, ClientMsg::Admit { to: guest2 }, None);
        assert!(admit_rx2.try_recv().is_err(), "revogado não admite");
    }

    /// Um co-anfitrião persistido (papel lido do token) que volta à sala é
    /// avisado de que pode admitir — o cliente só o assume para o anfitrião.
    #[tokio::test]
    async fn persisted_co_admitter_is_told_its_role_on_join() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (co, tx_c, mut rx_c) = peer();
        hub.join(room, co, co, "co".into(), false, true, false, tx_c);
        assert!(recolher(&mut rx_c)
            .iter()
            .any(|m| matches!(m, ServerMsg::AdmitRole { allowed: true })));
    }

    /// A mensagem que o web envia desserializa (antes: «invalid message»).
    #[test]
    fn promote_admit_wire_format() {
        let to = Uuid::new_v4();
        let m: ClientMsg = serde_json::from_str(&format!(
            r#"{{"type":"promote-admit","to":"{to}","allowed":true}}"#
        ))
        .unwrap();
        assert!(matches!(m, ClientMsg::PromoteAdmit { allowed: true, .. }));
        let out = serde_json::to_value(ServerMsg::PeerRole {
            peer_id: to,
            role: Role::Attendee,
            can_admit: true,
        })
        .unwrap();
        assert_eq!(out["type"], "peer-role");
        let out = serde_json::to_value(ServerMsg::AdmitRole { allowed: false }).unwrap();
        assert_eq!(out["type"], "admit-role");
    }

    #[tokio::test]
    async fn waiting_guest_can_be_denied() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, mut rx_h) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        drain(&mut rx_h);

        let guest = Uuid::new_v4();
        let (admit_tx, admit_rx) = oneshot::channel();
        hub.add_waiting(room, guest, "guest".into(), admit_tx);

        hub.handle(room, host, ClientMsg::Deny { to: guest }, None);
        assert_eq!(admit_rx.await, Ok(false));
    }

    #[tokio::test]
    async fn host_joining_later_sees_waiting_queue() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let guest = Uuid::new_v4();
        let (admit_tx, _admit_rx) = oneshot::channel();
        hub.add_waiting(room, guest, "guest".into(), admit_tx);

        let (host, tx_h, mut rx_h) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        // O `join` entrega DUAS mensagens ao anfitrião: o anúncio de entrada
        // (que chega também a quem entra) e, a seguir, a fila de espera já
        // acumulada. Um `recv()` único apanha o anúncio e conclui, erradamente,
        // que o anfitrião não vê quem estava à espera; um `drain` seguido de
        // `recv()` consome as duas e fica pendurado. Recolhe-se o que há e
        // afirma-se sobre o conjunto.
        let mut vistas = Vec::new();
        while let Ok(m) = rx_h.try_recv() {
            vistas.push(m);
        }
        assert!(
            vistas.iter().any(|m| matches!(
                m,
                ServerMsg::WaitingJoin { peer } if peer.peer_id == guest
            )),
            "o anfitrião que entra DEPOIS tem de ver quem já esperava; recebeu: {vistas:?}"
        );
    }

    #[tokio::test]
    async fn reaction_and_hand_are_broadcast() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        hub.join(room, a, a, "alice".into(), false, false, false, tx_a);
        hub.join(room, b, b, "bob".into(), false, false, false, tx_b);
        drain(&mut rx_a);

        hub.handle(
            room,
            b,
            ClientMsg::Reaction {
                emoji: "🎉".into()
            },
            None,
        );
        match rx_a.recv().await.unwrap() {
            ServerMsg::Reaction {
                username, emoji, ..
            } => {
                assert_eq!(username, "bob");
                assert_eq!(emoji, "🎉");
            }
            other => panic!("unexpected: {other:?}"),
        }

        hub.handle(room, b, ClientMsg::Hand { raised: true }, None);
        match rx_a.recv().await.unwrap() {
            ServerMsg::Hand { from, raised } => {
                assert_eq!(from, b);
                assert!(raised);
            }
            other => panic!("unexpected: {other:?}"),
        }
        // Estado da mão fica no roster para quem entrar depois.
        let (c, tx_c, _rx_c) = peer();
        let roster = hub
            .join(room, c, c, "carol".into(), false, false, false, tx_c)
            .roster;
        let bob = roster.iter().find(|p| p.peer_id == b).unwrap();
        assert!(bob.hand);
    }

    #[tokio::test]
    async fn host_can_mute_and_kick_but_others_cannot() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, _rx_h) = peer();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, mut rx_b) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        hub.join(room, a, a, "a".into(), false, false, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        drain(&mut rx_a);
        drain(&mut rx_b);

        // Não-anfitrião não silencia ninguém.
        hub.handle(room, a, ClientMsg::ForceMute { to: b }, None);
        assert!(rx_b.try_recv().is_err());

        hub.handle(room, host, ClientMsg::ForceMute { to: b }, None);
        assert!(matches!(rx_b.recv().await.unwrap(), ServerMsg::ForceMuted));

        hub.handle(room, host, ClientMsg::Kick { to: b }, None);
        assert!(matches!(rx_b.recv().await.unwrap(), ServerMsg::Kicked));
        assert_eq!(hub.room_size(room), 2, "expulso sai da sala");
        // O kick difunde peer-left aos restantes.
        assert!(matches!(
            rx_a.recv().await.unwrap(),
            ServerMsg::PeerLeft { .. }
        ));
        // Mensagens do expulso passam a ser ignoradas.
        hub.handle(
            room,
            b,
            ClientMsg::Chat {
                text: "ainda cá estou?".into(),
                reply_to: None,
                client_id: None,
                to: None,
            },
            None,
        );
        assert!(rx_a.try_recv().is_err());
    }

    /// A luz de tally da câmara-telemóvel: só o anfitrião a liga, e só chega
    /// ao próprio par — não é difundida à sala.
    #[tokio::test]
    async fn tally_e_dirigida_ao_par_e_so_o_anfitriao_a_manda() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, _rx_h) = peer();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, mut rx_b) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        hub.join(room, a, a, "a".into(), false, false, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        drain(&mut rx_a);
        drain(&mut rx_b);

        // Não-anfitrião não acende a luz de ninguém.
        hub.handle(room, a, ClientMsg::Tally { to: b, live: true }, None);
        assert!(rx_b.try_recv().is_err());

        hub.handle(room, host, ClientMsg::Tally { to: b, live: true }, None);
        assert!(matches!(
            rx_b.recv().await.unwrap(),
            ServerMsg::Tally { live: true }
        ));
        // Não é difundida — quem não é o alvo não recebe nada.
        assert!(rx_a.try_recv().is_err());

        hub.handle(room, host, ClientMsg::Tally { to: b, live: false }, None);
        assert!(matches!(
            rx_b.recv().await.unwrap(),
            ServerMsg::Tally { live: false }
        ));
    }

    // ---------- Reclamação de lugar (R91) ----------

    /// O caso que motivou tudo: um `F5` a meio da reunião.
    ///
    /// Antes, o socket caía, o `peer_id` morria com ele, e o anfitrião voltava a
    /// entrar como participante comum — ou, se fosse convidado, ia outra vez para a
    /// sala de espera. Estas quatro asserções são o produto, não a biblioteca.
    #[tokio::test]
    async fn um_lugar_reservado_devolve_o_papel_a_quem_volta() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        let (b, tx_b, mut rx_b) = peer();
        let segredo = hub
            .join(room, a, a, "anfitriã".into(), true, true, false, tx_a)
            .reconnect_secret;
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        drain(&mut rx_b);

        assert!(hub.disconnect(room, a), "o lugar tem de ficar reservado");
        match rx_b.recv().await.unwrap() {
            ServerMsg::PeerReconnecting { peer_id } => assert_eq!(peer_id, a),
            other => panic!("os outros têm de ver «a voltar», não uma saída: {other:?}"),
        }

        let lugar = hub
            .reclaim(room, &segredo, std::time::Duration::from_secs(45))
            .expect("o segredo certo dentro da janela tem de reclamar");
        assert_eq!(lugar.peer_id, a, "o mesmo lugar, não um novo");
        assert!(
            lugar.is_host,
            "o papel de anfitriã não se perde numa quebra"
        );
        assert!(lugar.can_admit, "nem a autorização de admitir");
        assert_eq!(lugar.username, "anfitriã");
    }

    /// Um segredo errado não entra no lugar de ninguém. Sem esta recusa, quem
    /// conhecesse o link da sala herdava o papel de anfitrião do primeiro que
    /// caísse — que é exactamente a promoção por conhecer um link que o segredo
    /// existe para impedir.
    #[tokio::test]
    async fn segredo_errado_ou_vazio_nao_reclama_nada() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx) = peer();
        let segredo = hub
            .join(room, a, a, "a".into(), true, true, false, tx_a)
            .reconnect_secret;
        hub.disconnect(room, a);

        assert!(
            hub.reclaim(room, "", std::time::Duration::from_secs(45))
                .is_none(),
            "vazio"
        );
        assert!(
            hub.reclaim(room, "nao-e-o-segredo", std::time::Duration::from_secs(45))
                .is_none(),
            "errado"
        );
        // E o certo continua a servir depois das tentativas falhadas: uma recusa
        // não pode consumir o lugar.
        assert!(hub
            .reclaim(room, &segredo, std::time::Duration::from_secs(45))
            .is_some());
    }

    /// A MESMA conta a entrar duas vezes é o «companion mode»: portátil e
    /// telemóvel na mesma reunião. Útil — e um ciclo de eco garantido se os dois
    /// microfones estiverem ligados no mesmo espaço físico.
    ///
    /// A decisão tem de ser do SERVIDOR: o cliente não tem como saber que a
    /// outra sessão é dele.
    #[tokio::test]
    async fn segunda_sessao_da_mesma_conta_entra_como_companion() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let conta = Uuid::new_v4();
        let (p1, tx1, _r1) = peer();
        let (p2, tx2, _r2) = peer();
        let (p3, tx3, _r3) = peer();

        let primeira = hub.join(room, p1, conta, "eu".into(), true, true, false, tx1);
        assert!(!primeira.companion, "a primeira sessão nunca é companion");

        let outra_conta = hub.join(
            room,
            p2,
            Uuid::new_v4(),
            "outro".into(),
            false,
            false,
            false,
            tx2,
        );
        assert!(
            !outra_conta.companion,
            "outra PESSOA na sala não faz de ninguém companion"
        );

        let segunda = hub.join(room, p3, conta, "eu".into(), false, false, false, tx3);
        assert!(
            segunda.companion,
            "a segunda sessão da MESMA conta entra sem áudio"
        );
    }

    /// Uma funcionalidade que se liga sozinha tem de se desligar sozinha. Quem
    /// fecha o portátil não pode ficar com o telemóvel mudo e um aviso a falar
    /// de um dispositivo que já não está lá.
    #[tokio::test]
    async fn quando_a_outra_sessao_sai_o_companion_termina() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let conta = Uuid::new_v4();
        let (p1, tx1, _r1) = peer();
        let (p2, tx2, mut rx2) = peer();
        let (p3, tx3, _r3) = peer();

        hub.join(room, p1, conta, "eu".into(), true, true, false, tx1);
        // Alguém de outra conta na sala: sair NÃO pode disparar o aviso.
        hub.join(
            room,
            p3,
            Uuid::new_v4(),
            "outro".into(),
            false,
            false,
            false,
            tx3,
        );
        let segunda = hub.join(room, p2, conta, "eu".into(), false, false, false, tx2);
        assert!(segunda.companion);
        drain(&mut rx2);

        hub.leave(room, p3);
        let apos_outro = recolher(&mut rx2);
        assert!(
            !apos_outro
                .iter()
                .any(|m| matches!(m, ServerMsg::CompanionEnded)),
            "sair uma pessoa DE OUTRA conta não termina o modo companion"
        );

        hub.leave(room, p1);
        let apos_minha = recolher(&mut rx2);
        assert!(
            apos_minha
                .iter()
                .any(|m| matches!(m, ServerMsg::CompanionEnded)),
            "com a outra sessão fora, o telemóvel deixa de ter com quem fazer eco"
        );
    }

    /// Com TRÊS sessões da mesma conta, sair uma deixa duas — e duas ainda
    /// fazem eco. Este caso é o que distingue «resta UMA» de «resta ALGUMA», e
    /// sem ele a condição podia ser `>= 1` sem nenhum teste dar por isso.
    #[tokio::test]
    async fn com_tres_sessoes_sair_uma_nao_desliga_o_companion() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let conta = Uuid::new_v4();
        let (p1, tx1, _r1) = peer();
        let (p2, tx2, mut rx2) = peer();
        let (p3, tx3, mut rx3) = peer();

        hub.join(room, p1, conta, "eu".into(), true, true, false, tx1);
        hub.join(room, p2, conta, "eu".into(), false, false, false, tx2);
        hub.join(room, p3, conta, "eu".into(), false, false, false, tx3);
        drain(&mut rx2);
        drain(&mut rx3);

        hub.leave(room, p1);
        for (nome, rx) in [("p2", &mut rx2), ("p3", &mut rx3)] {
            assert!(
                !recolher(rx)
                    .iter()
                    .any(|m| matches!(m, ServerMsg::CompanionEnded)),
                "{nome}: ainda restam DUAS sessões — o eco continua possível"
            );
        }
    }

    /// Um `F5` a meio da reunião não é um segundo dispositivo. O lugar fica
    /// reservado (R91) e, ao voltar, trancar-lhe o áudio seria castigar uma
    /// quebra de rede — que é exactamente o oposto do que o R91 foi resolver.
    #[tokio::test]
    async fn reentrar_depois_de_uma_queda_nao_e_companion() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let conta = Uuid::new_v4();
        let (p1, tx1, _r1) = peer();
        let (p2, tx2, _r2) = peer();

        hub.join(room, p1, conta, "eu".into(), true, true, false, tx1);
        assert!(hub.disconnect(room, p1), "o lugar tem de ficar reservado");

        let volta = hub.join(room, p2, conta, "eu".into(), true, true, false, tx2);
        assert!(
            !volta.companion,
            "voltar de um F5 não é um segundo dispositivo"
        );
    }

    /// O segredo é de UMA sala. Sem isto, o mesmo segredo abriria um lugar noutra
    /// reunião — que é atravessar a fronteira de sala, a invariante nº 1.
    #[tokio::test]
    async fn um_segredo_nao_serve_noutra_sala() {
        let hub = SignalingHub::default();
        let (r1, r2) = (Uuid::new_v4(), Uuid::new_v4());
        let (a, tx_a, _rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        let seg1 = hub
            .join(r1, a, a, "a".into(), true, true, false, tx_a)
            .reconnect_secret;
        hub.join(r2, b, b, "b".into(), false, false, false, tx_b);
        hub.disconnect(r1, a);
        hub.disconnect(r2, b);

        assert!(
            hub.reclaim(r2, &seg1, std::time::Duration::from_secs(45))
                .is_none(),
            "o segredo da sala 1 não pode reclamar um lugar na sala 2"
        );
        assert!(hub
            .reclaim(r1, &seg1, std::time::Duration::from_secs(45))
            .is_some());
    }

    /// Quem está VIVO não é substituível. Um segredo copiado não pode expulsar o
    /// dono do lugar enquanto ele está ligado — só reclama quem caiu.
    #[tokio::test]
    async fn nao_se_reclama_o_lugar_de_quem_esta_ligado() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx) = peer();
        let segredo = hub
            .join(room, a, a, "a".into(), true, true, false, tx_a)
            .reconnect_secret;
        assert!(
            hub.reclaim(room, &segredo, std::time::Duration::from_secs(45))
                .is_none(),
            "sem `disconnect` não há lugar reservado para reclamar"
        );
    }

    /// Passada a janela, o lugar deixa de ser reclamável E sai da sala. As duas
    /// metades importam: se só deixasse de ser reclamável, o participante ficava no
    /// roster para sempre e a sala nunca esvaziava.
    #[tokio::test]
    async fn fora_da_janela_o_lugar_expira_e_sai() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        let (b, tx_b, mut rx_b) = peer();
        let segredo = hub
            .join(room, a, a, "a".into(), true, true, false, tx_a)
            .reconnect_secret;
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        hub.disconnect(room, a);
        drain(&mut rx_b);

        // Janela de zero: tudo o que caiu já passou dela.
        let nula = std::time::Duration::from_secs(0);
        assert!(
            hub.reclaim(room, &segredo, nula).is_none(),
            "fora da janela não se reclama"
        );
        let (n, esvaziadas) = hub.expire_disconnected(nula);
        assert_eq!(n, 1, "um lugar tem de expirar");
        assert!(
            esvaziadas.is_empty(),
            "b continua na sala — não devia ficar vazia"
        );
        match rx_b.recv().await.unwrap() {
            ServerMsg::PeerLeft { peer_id } => assert_eq!(peer_id, a),
            other => panic!("ao expirar, os outros veem uma SAÍDA: {other:?}"),
        }
        let (n2, _) = hub.expire_disconnected(nula);
        assert_eq!(
            n2, 0,
            "expirar duas vezes o mesmo lugar seria uma saída a dobrar"
        );
    }

    /// Quando o ÚLTIMO lugar reservado expira, a sala fica vazia — é o sinal
    /// que `meetings::on_room_emptied` usa (via o cron de `lib.rs`), e tem de
    /// disparar mesmo sem nenhuma sessão SFU/WebRTC envolvida (ex. `mesh`).
    #[tokio::test]
    async fn expirar_o_ultimo_lugar_esvazia_a_sala() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        hub.join(room, a, a, "a".into(), true, true, false, tx_a);
        hub.disconnect(room, a);

        let nula = std::time::Duration::from_secs(0);
        let (n, esvaziadas) = hub.expire_disconnected(nula);
        assert_eq!(n, 1);
        assert_eq!(
            esvaziadas,
            vec![room],
            "a sala ficou sem ninguém — tinha de aparecer"
        );
    }

    /// O segredo nunca aparece num `Debug`, que é onde os segredos costumam
    /// escapar (R43). Vale a pena a asserção: o campo é novo e o tipo é fácil de
    /// trocar por `String` num refactor distraído.
    #[test]
    fn o_segredo_de_reclamacao_nao_aparece_em_debug() {
        let s = Secret::new("segredo-muito-secreto".into());
        let texto = format!("{s:?}");
        assert!(!texto.contains("segredo-muito-secreto"), "veio: {texto}");
    }

    // ---------- Controlos do anfitrião que faltavam (R92) ----------

    /// Silenciar todos. O que interessa não é a mensagem chegar — é chegar a TODA
    /// a gente, incluindo a quem manda, porque a interface de quem silencia tem de
    /// mostrar o estado novo.
    #[tokio::test]
    async fn silenciar_todos_chega_a_toda_a_sala() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, mut rx_b) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        drain(&mut rx_a);
        drain(&mut rx_b);

        hub.handle(
            room,
            a,
            ClientMsg::MuteAll {
                allow_unmute: false,
            },
            None,
        );
        for (quem, rx) in [("anfitriã", &mut rx_a), ("participante", &mut rx_b)] {
            let mut viu = false;
            while let Ok(m) = rx.try_recv() {
                if let ServerMsg::MutedAll { by, allow_unmute } = m {
                    assert_eq!(by, a);
                    assert!(!allow_unmute, "o «sem voltar a ligar» tem de viajar");
                    viu = true;
                }
            }
            assert!(viu, "{quem} não recebeu o silenciar geral");
        }
    }

    /// E quem NÃO é anfitrião não silencia ninguém. Sem esta recusa, o controlo
    /// seria decorativo: qualquer participante enviava a mensagem pelo socket.
    #[tokio::test]
    async fn participante_nao_silencia_a_sala() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        drain(&mut rx_a);

        hub.handle(room, b, ClientMsg::MuteAll { allow_unmute: true }, None);
        while let Ok(m) = rx_a.try_recv() {
            assert!(
                !matches!(m, ServerMsg::MutedAll { .. }),
                "um participante não pode silenciar a sala"
            );
        }
    }

    /// O chat fechado é imposto no SERVIDOR. Esconder a caixa de texto não impede
    /// ninguém de enviar a mensagem pelo socket — e é essa a única versão do
    /// controlo que vale alguma coisa.
    #[tokio::test]
    async fn chat_fechado_recusa_no_servidor_e_deixa_o_anfitriao_falar() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        let (c, tx_c, mut rx_c) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        hub.join(room, c, c, "c".into(), false, false, false, tx_c);

        hub.handle(room, a, ClientMsg::ChatToggle { on: false }, None);
        drain(&mut rx_c);

        // O participante tenta na mesma, direto ao socket.
        hub.handle(
            room,
            b,
            ClientMsg::Chat {
                text: "passo à frente".into(),
                reply_to: None,
                client_id: None,
                to: None,
            },
            None,
        );
        while let Ok(m) = rx_c.try_recv() {
            if let ServerMsg::Chat { text, .. } = m {
                panic!("com o chat fechado, a mensagem não podia sair: {text}");
            }
        }

        // A anfitriã continua a poder falar — um moderador sem voz não modera.
        hub.handle(
            room,
            a,
            ClientMsg::Chat {
                text: "só eu falo".into(),
                reply_to: None,
                client_id: None,
                to: None,
            },
            None,
        );
        let mut ouviu = false;
        while let Ok(m) = rx_c.try_recv() {
            if let ServerMsg::Chat { text, .. } = m {
                assert_eq!(text, "só eu falo");
                ouviu = true;
            }
        }
        assert!(ouviu, "o anfitrião tem de continuar a poder escrever");

        // E reabrir devolve a palavra a toda a gente.
        hub.handle(room, a, ClientMsg::ChatToggle { on: true }, None);
        drain(&mut rx_c);
        hub.handle(
            room,
            b,
            ClientMsg::Chat {
                text: "voltei".into(),
                reply_to: None,
                client_id: None,
                to: None,
            },
            None,
        );
        let mut voltou = false;
        while let Ok(m) = rx_c.try_recv() {
            if let ServerMsg::Chat { text, .. } = m {
                if text == "voltei" {
                    voltou = true;
                }
            }
        }
        assert!(voltou, "reabrir o chat tem de devolver a palavra");
    }

    /// Passar o bastão. A troca é atómica: em nenhum instante há dois anfitriões
    /// nem zero — e zero, numa sala com sala de espera, tranca lá toda a gente.
    #[tokio::test]
    async fn transferir_anfitriao_troca_os_dois_de_uma_vez() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        drain(&mut rx_a);

        assert!(hub.is_host(room, a) && !hub.is_host(room, b));
        hub.handle(room, a, ClientMsg::TransferHost { to: b }, None);
        assert!(hub.is_host(room, b), "quem recebe passa a anfitrião");
        assert!(!hub.is_host(room, a), "e quem dá deixa de o ser");

        // Quem já não é anfitrião não pode voltar a passar o bastão a si próprio.
        hub.handle(room, a, ClientMsg::TransferHost { to: a }, None);
        assert!(
            hub.is_host(room, b),
            "o papel não volta por pedido de quem o deu"
        );
        assert!(!hub.is_host(room, a));
    }

    /// Um participante não promove ninguém a anfitrião.
    ///
    /// A PRIMEIRA versão deste teste pedia `b → b` e passava mesmo com a
    /// guarda REMOVIDA — verificado com a guarda substituída por `if false`.
    /// A razão é o próprio código: transferir para si próprio põe `is_host` a
    /// `true` e a seguir, na mesma passagem, a `false`. O resultado líquido é
    /// o mesmo com e sem guarda, e a asserção não distinguia nada.
    ///
    /// Com um TERCEIRO participante deixa de haver coincidência: `b` promove
    /// `c`, e sem a guarda `c` fica mesmo anfitrião.
    #[tokio::test]
    async fn participante_nao_promove_ninguem_a_anfitriao() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        let (c, tx_c, _rx_c) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        hub.join(room, c, c, "c".into(), false, false, false, tx_c);

        hub.handle(room, b, ClientMsg::TransferHost { to: c }, None);
        assert!(!hub.is_host(room, c), "um participante não promove ninguém");
        assert!(
            !hub.is_host(room, b),
            "nem se promove a si próprio pelo caminho"
        );
        assert!(hub.is_host(room, a), "e o anfitrião a sério não o perde");
    }

    /// Quem entra a MEIO apanha as regras em vigor. Sem isto, alguém que chegasse
    /// depois de «silenciar todos sem voltar a ligar» entrava com o microfone
    /// aberto numa sala que o anfitrião julgava fechada.
    #[tokio::test]
    async fn quem_entra_a_meio_apanha_as_regras_em_vigor() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        hub.handle(room, a, ClientMsg::ChatToggle { on: false }, None);
        hub.handle(
            room,
            a,
            ClientMsg::MuteAll {
                allow_unmute: false,
            },
            None,
        );

        let cfg = hub.settings_of(room);
        assert!(!cfg.chat_on, "o chat continua fechado para quem chegar");
        assert!(!cfg.allow_unmute, "e o bloqueio de voltar a ligar também");
    }

    // ---------- As oito autorizações que ninguém provava (R94) ----------
    //
    // O `scripts/mutantes-rust.mjs` desligou as treze guardas de anfitrião uma a
    // uma e correu a bateria. OITO podiam ser removidas por inteiro sem um único
    // teste dar por isso — incluindo duas escritas no R92, dois dias antes.
    //
    // O padrão de todas: o teste que existia verificava o ANFITRIÃO a usar o
    // controlo, nunca um participante a tentar. «Funciona para quem pode» e «é
    // recusado a quem não pode» são duas afirmações, e só a segunda é a
    // autorização.

    /// Ajudante: uma sala com anfitriã (a) e participante (b), já com o roster
    /// drenado. Devolve os dois ids e o receptor da anfitriã, que é por onde se
    /// observa o que foi difundido.
    fn sala_com_participante() -> (
        SignalingHub,
        Uuid,
        Uuid,
        Uuid,
        tokio::sync::mpsc::Receiver<ServerMsg>,
    ) {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        drain(&mut rx_a);
        (hub, room, a, b, rx_a)
    }

    #[tokio::test]
    async fn participante_nao_tranca_nem_destranca_a_sala() {
        let (hub, room, _a, b, _rx) = sala_com_participante();
        hub.handle(room, b, ClientMsg::RoomLock { locked: true }, None);
        assert!(
            !hub.settings_of(room).locked,
            "só o anfitrião tranca a sala"
        );
    }

    #[tokio::test]
    async fn participante_nao_restringe_a_partilha_de_ecra() {
        let (hub, room, _a, b, _rx) = sala_com_participante();
        hub.handle(room, b, ClientMsg::HostShareOnly { on: true }, None);
        assert!(
            !hub.settings_of(room).host_share_only,
            "só o anfitrião decide quem partilha ecrã"
        );
    }

    #[tokio::test]
    async fn participante_nao_fecha_o_chat() {
        // O teste do R92 verificava a ANFITRIÃ a fechar o chat e a recusa do envio.
        // Faltava-lhe a outra metade: um participante a fechá-lo. Com a guarda
        // removida, qualquer pessoa silenciava a sala inteira.
        let (hub, room, _a, b, _rx) = sala_com_participante();
        hub.handle(room, b, ClientMsg::ChatToggle { on: false }, None);
        assert!(hub.settings_of(room).chat_on, "só o anfitrião fecha o chat");
    }

    #[tokio::test]
    async fn participante_nao_desliga_a_camara_de_ninguem() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        let (c, tx_c, mut rx_c) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        hub.join(room, c, c, "c".into(), false, false, false, tx_c);
        drain(&mut rx_c);

        hub.handle(room, b, ClientMsg::ForceCam { to: c }, None);
        while let Ok(m) = rx_c.try_recv() {
            assert!(
                !matches!(m, ServerMsg::ForceCamOff),
                "um participante não desliga a câmara de outro"
            );
        }
    }

    #[tokio::test]
    async fn participante_nao_liga_a_transcricao_da_sala() {
        let (hub, room, _a, b, mut rx_a) = sala_com_participante();
        hub.handle(room, b, ClientMsg::TranscriptionToggle { on: true }, None);
        while let Ok(m) = rx_a.try_recv() {
            assert!(
                !matches!(m, ServerMsg::Transcription { .. }),
                "só o anfitrião liga a transcrição partilhada"
            );
        }
    }

    #[tokio::test]
    async fn participante_nao_se_autoriza_a_partilhar_ecra() {
        // A guarda mais perigosa das oito: sem ela, um participante concede a si
        // próprio a permissão de partilha que o anfitrião lhe negou.
        let (hub, room, _a, b, _rx) = sala_com_participante();
        hub.handle(
            room,
            b,
            ClientMsg::ShareGrant {
                to: b,
                allowed: true,
            },
            None,
        );
        assert!(
            !hub.share_allowed(room, b),
            "ninguém se auto-concede partilha de ecrã"
        );
    }

    #[tokio::test]
    async fn participante_que_nao_apresenta_nao_abre_o_quadro_a_todos() {
        let (hub, room, _a, b, mut rx_a) = sala_com_participante();
        hub.handle(room, b, ClientMsg::WbOpen, None);
        while let Ok(m) = rx_a.try_recv() {
            assert!(
                !matches!(m, ServerMsg::WbOpen { .. }),
                "só o apresentador ou o anfitrião abrem o quadro a toda a sala"
            );
        }
    }

    #[tokio::test]
    async fn participante_nao_fecha_a_sondagem_de_outro() {
        let (hub, room, a, b, _rx) = sala_com_participante();
        hub.handle(
            room,
            a,
            ClientMsg::PollCreate {
                question: "café ou chá?".into(),
                options: vec!["café".into(), "chá".into()],
                correct_option: None,
                duration_secs: None,
            },
            None,
        );
        let (polls, _, _) = hub.tools_snapshot(room);
        let poll_id = polls.first().expect("a sondagem tem de existir").id;
        assert!(
            hub.close_poll(room, b, poll_id).is_none(),
            "só o anfitrião fecha uma sondagem"
        );
    }
    // ---------------------------------------------------------------
    //  Canais na sala (ADR-0010, R224)
    // ---------------------------------------------------------------

    fn telefone_seat() -> Seat {
        use delonix_meet_domain::conferencing::channels::{Carrier, Channel};
        Seat {
            channel: Channel::Phone,
            carrier: Some(Carrier::Africell),
            number_masked: Some("+244 951 ***447".into()),
            anonymous: true,
            video_unavailable: true,
            weak_link: false,
            on_stage: false,
            call_id: None,
            member_id: None,
        }
    }

    fn perna_de(member: Uuid, com_chamada: bool) -> Seat {
        Seat {
            member_id: Some(member),
            call_id: com_chamada.then(Uuid::new_v4),
            ..telefone_seat()
        }
    }

    /// A mesma pessoa no browser e ao telefone: o browser é avisado, quem não é a pessoa não.
    #[tokio::test]
    async fn a_mesma_pessoa_ao_telefone_e_no_browser_e_avisada_no_browser() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let ana = Uuid::new_v4();
        let (a_peer, tx_a, mut rx_a) = peer();
        let (o_peer, tx_o, mut rx_o) = peer();
        hub.join(room, a_peer, ana, "ana".into(), false, false, false, tx_a);
        hub.join(
            room,
            o_peer,
            Uuid::new_v4(),
            "outro".into(),
            false,
            false,
            false,
            tx_o,
        );
        while rx_a.try_recv().is_ok() {}
        while rx_o.try_recv().is_ok() {}

        // Chega o telefone da Ana (uma chamada que a sala fez tocar): só o browser da Ana é avisado.
        let (tel, tx_t, _rx_t) = peer();
        hub.join_external(room, tel, "Ana".into(), perna_de(ana, true), tx_t);
        assert_eq!(hub.notify_duplicates(room, ana, None), 1);
        let mut visto = None;
        while let Ok(m) = rx_a.try_recv() {
            if let ServerMsg::DuplicateDevice {
                phone_id,
                can_hangup,
            } = m
            {
                visto = Some((phone_id, can_hangup));
            }
        }
        assert_eq!(visto, Some((tel, true)));
        while let Ok(m) = rx_o.try_recv() {
            assert!(
                !matches!(m, ServerMsg::DuplicateDevice { .. }),
                "o outro não é avisado"
            );
        }
        // As pernas dela, e só as dela.
        assert_eq!(hub.phone_legs_of(room, ana).len(), 1);
        assert!(hub.phone_legs_of(room, Uuid::new_v4()).is_empty());
    }

    /// O telefone já cá estava: quem entra depois pelo browser é avisado, e só esse lugar.
    #[tokio::test]
    async fn quem_entra_no_browser_com_o_telefone_na_sala_e_avisado_so_nesse_lugar() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let bia = Uuid::new_v4();
        let (tel, tx_t, _rx_t) = peer();
        hub.join_external(room, tel, "Bia".into(), perna_de(bia, false), tx_t);
        let (b1, tx_1, mut rx_1) = peer();
        hub.join(room, b1, bia, "bia".into(), false, false, false, tx_1);
        assert_eq!(hub.notify_duplicates(room, bia, Some(b1)), 1);
        let mut visto = None;
        while let Ok(m) = rx_1.try_recv() {
            if let ServerMsg::DuplicateDevice {
                phone_id,
                can_hangup,
            } = m
            {
                visto = Some((phone_id, can_hangup));
            }
        }
        // Sem `call_id` não há como desligar a chamada: só se consegue calá-la.
        assert_eq!(visto, Some((tel, false)));
        // Um segundo browser da Bia (outro separador) não é incomodado por quem entrou agora.
        let (b2, tx_2, mut rx_2) = peer();
        hub.join(room, b2, bia, "bia".into(), false, false, false, tx_2);
        while rx_2.try_recv().is_ok() {}
        assert_eq!(
            hub.notify_duplicates(room, bia, Some(b1)),
            1,
            "só o lugar pedido"
        );
        assert!(rx_2.try_recv().is_err());
        // Um telefone sem pessoa (anónimo) nunca avisa ninguém.
        let (anon, tx_an, _rx_an) = peer();
        hub.join_external(room, anon, "Telefone".into(), telefone_seat(), tx_an);
        assert_eq!(hub.phone_legs_of(room, bia).len(), 1);
    }

    #[test]
    fn peer_info_da_app_fica_como_era_mais_o_canal() {
        let info = PeerInfo {
            peer_id: Uuid::nil(),
            username: "Ana".into(),
            host: true,
            can_admit: true,
            hand: false,
            cam: true,
            mic: true,
            is_bot: false,
            is_pstn: false,
            is_guest: false,
            role: Role::Host,
            origin: None,
            title: None,
            seat: Seat::default(),
        };
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(v["channel"], "app");
        for ausente in [
            "carrier",
            "number_masked",
            "anonymous",
            "video_unavailable",
            "weak_link",
            "on_stage",
            "call_id",
            "seat",
        ] {
            assert!(
                v.get(ausente).is_none(),
                "{ausente} não devia ir no fio: {v}"
            );
        }
        // Um PeerInfo antigo (sem nenhum campo de canal) continua a ler-se.
        let antigo = r#"{"peer_id":"00000000-0000-0000-0000-000000000000","username":"x","host":false,"cam":true,"mic":true}"#;
        let lido: PeerInfo = serde_json::from_str(antigo).unwrap();
        assert_eq!(lido.seat, Seat::default());
    }

    #[test]
    fn peer_info_de_telefone_leva_cracha_e_numero_mascarado() {
        let info = PeerInfo {
            peer_id: Uuid::nil(),
            username: "+244 951 ***447".into(),
            host: false,
            can_admit: false,
            hand: false,
            cam: false,
            mic: true,
            is_bot: false,
            is_pstn: true,
            is_guest: false,
            role: Role::Attendee,
            origin: Some(Origin::Pstn),
            title: None,
            seat: telefone_seat(),
        };
        let msg = ServerMsg::PeerJoined { peer: info };
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(v["type"], "peer-joined");
        assert_eq!(v["peer"]["channel"], "phone");
        assert_eq!(v["peer"]["carrier"], "africell");
        assert_eq!(v["peer"]["number_masked"], "+244 951 ***447");
        assert_eq!(v["peer"]["anonymous"], true);
        assert_eq!(v["peer"]["video_unavailable"], true);
        assert_eq!(v["peer"]["is_pstn"], true);
        let volta: ServerMsg = serde_json::from_value(v).unwrap();
        match volta {
            ServerMsg::PeerJoined { peer } => assert_eq!(peer.seat, telefone_seat()),
            outro => panic!("{outro:?}"),
        }
    }

    #[test]
    fn mensagens_novas_de_canais_no_fio() {
        let resumo = ServerMsg::ChannelSummary {
            in_room: 12,
            outside_app: 4,
            by_origin: vec![OriginCount {
                origin: "app".into(),
                count: 8,
            }],
        };
        let v = serde_json::to_value(&resumo).unwrap();
        assert_eq!(v["type"], "channel-summary");
        assert_eq!(v["in_room"], 12);
        assert_eq!(v["outside_app"], 4);
        assert_eq!(v["by_origin"][0]["origin"], "app");

        let d = DialOutView {
            id: Uuid::nil(),
            kind: "voice".into(),
            channel: "phone".into(),
            carrier: Some("unitel".into()),
            number: "+244923000108".into(),
            number_masked: "+244 923 ***108".into(),
            display_name: None,
            status: "ringing".into(),
            failure_code: None,
            muted: false,
            on_stage: false,
            rate_minor: Some(940),
            currency: Some("AOA".into()),
            duration_secs: 0,
            cost_minor: 0,
            created_at: chrono::Utc::now(),
            answered_at: None,
            ended_at: None,
        };
        let v = serde_json::to_value(ServerMsg::DialOutUpdated {
            dial_out: d.clone(),
        })
        .unwrap();
        assert_eq!(v["type"], "dial-out-updated");
        assert_eq!(v["dial_out"]["status"], "ringing");
        assert!(serde_json::from_value::<ServerMsg>(v).is_ok());

        let c = ServerMsg::SessionCost {
            cost: SessionCostView {
                totals: vec![CurrencyTotalView {
                    currency: "AOA".into(),
                    amount_minor: 61_200,
                }],
                calls: 3,
                whatsapp: 1,
                sms: 0,
            },
        };
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["type"], "session-cost");
        assert_eq!(v["cost"]["totals"][0]["amount_minor"], 61_200);

        let u = serde_json::to_value(ServerMsg::PeerUpdated {
            peer: PeerInfo {
                peer_id: Uuid::nil(),
                username: "Arq. Silva".into(),
                host: false,
                can_admit: false,
                hand: false,
                cam: false,
                mic: true,
                is_guest: false,
                is_bot: false,
                is_pstn: true,
                role: Role::Attendee,
                origin: Some(Origin::Pstn),
                title: None,
                seat: Seat {
                    weak_link: true,
                    ..telefone_seat()
                },
            },
        })
        .unwrap();
        assert_eq!(u["type"], "peer-updated");
        assert_eq!(u["peer"]["weak_link"], true);
    }

    #[test]
    fn quem_liga_de_fora_entra_conta_e_sai_com_resumo() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, mut rx_h) = peer();
        let (membro, tx_m, mut rx_m) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        hub.join(
            room,
            membro,
            membro,
            "membro".into(),
            false,
            false,
            false,
            tx_m,
        );
        drain(&mut rx_h);
        drain(&mut rx_m);

        let call = Uuid::new_v4();
        let (tx_p, _rx_p, _) = PeerTx::new(TEST_CAP, Arc::new(crate::metrics::Metrics::default()));
        hub.join_external(room, call, "+244 951 ***447".into(), telefone_seat(), tx_p);

        let msgs = recolher(&mut rx_m);
        let entrou = msgs.iter().find_map(|m| match m {
            ServerMsg::PeerJoined { peer } => Some(peer.clone()),
            _ => None,
        });
        let entrou = entrou.expect("a sala vê a pessoa de fora a entrar");
        assert_eq!(entrou.seat.channel.as_str(), "phone");
        // Privacidade: o que TODA a sala recebe nunca leva o número inteiro.
        let fio = serde_json::to_string(&msgs).unwrap();
        assert!(
            !fio.contains("951000447"),
            "número inteiro no fio da sala: {fio}"
        );
        match msgs
            .iter()
            .find(|m| matches!(m, ServerMsg::ChannelSummary { .. }))
        {
            Some(ServerMsg::ChannelSummary {
                in_room,
                outside_app,
                by_origin,
            }) => {
                assert_eq!((*in_room, *outside_app), (3, 1));
                assert_eq!(by_origin[0].origin, "app");
                assert_eq!(by_origin[0].count, 2);
                assert!(by_origin
                    .iter()
                    .any(|o| o.origin == "africell" && o.count == 1));
            }
            _ => panic!("sem channel-summary: {msgs:?}"),
        }

        // Quem entra depois recebe o roster com o crachá.
        let (tarde, tx_t, _rx_t) = peer();
        let entrada = hub.join(
            room,
            tarde,
            tarde,
            "tarde".into(),
            false,
            false,
            false,
            tx_t,
        );
        let visto = entrada.roster.iter().find(|p| p.peer_id == call).unwrap();
        assert!(visto.seat.video_unavailable && visto.is_pstn);

        // Ligação fraca medida: a sala vê o crachá mudar sem a pessoa sair.
        drain(&mut rx_m);
        hub.update_external(room, call, |seat, _, _| seat.weak_link = true)
            .unwrap();
        assert!(recolher(&mut rx_m).iter().any(|m| matches!(m,
            ServerMsg::PeerUpdated { peer } if peer.peer_id == call && peer.seat.weak_link)));

        // Silenciar na ponte = mic falso para a sala.
        hub.update_external(room, call, |_, _, mic| *mic = false)
            .unwrap();
        assert!(recolher(&mut rx_m).iter().any(|m| matches!(m,
            ServerMsg::Media { from, mic: false, .. } if *from == call)));

        hub.leave(room, call);
        let msgs = recolher(&mut rx_h);
        assert!(msgs
            .iter()
            .any(|m| matches!(m, ServerMsg::PeerLeft { peer_id } if *peer_id == call)));
        assert!(msgs.iter().any(|m| matches!(
            m,
            ServerMsg::ChannelSummary {
                outside_app: 0,
                in_room: 3,
                ..
            }
        )));
    }

    #[test]
    fn estado_do_dial_out_so_chega_a_quem_pode_admitir() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, mut rx_h) = peer();
        let (membro, tx_m, mut rx_m) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        hub.join(
            room,
            membro,
            membro,
            "membro".into(),
            false,
            false,
            false,
            tx_m,
        );
        drain(&mut rx_h);
        drain(&mut rx_m);
        let d = DialOutView {
            id: Uuid::new_v4(),
            kind: "voice".into(),
            channel: "phone".into(),
            carrier: Some("unitel".into()),
            number: "+244923000108".into(),
            number_masked: "+244 923 ***108".into(),
            display_name: None,
            status: "dialing".into(),
            failure_code: None,
            muted: false,
            on_stage: false,
            rate_minor: Some(940),
            currency: Some("AOA".into()),
            duration_secs: 0,
            cost_minor: 0,
            created_at: chrono::Utc::now(),
            answered_at: None,
            ended_at: None,
        };
        hub.broadcast_admitters(room, ServerMsg::DialOutUpdated { dial_out: d });
        assert!(recolher(&mut rx_h)
            .iter()
            .any(|m| matches!(m, ServerMsg::DialOutUpdated { .. })));
        assert!(
            recolher(&mut rx_m).is_empty(),
            "um membro não vê números nem estados de chamada"
        );
    }
}

// ---------- frontend/b1-sala ----------
//
// Cada controlo novo tem as DUAS metades (R94): quem pode usá-lo, e quem não
// pode a tentar. Os testes negativos usam um TERCEIRO participante quando o
// alvo por si próprio tornaria a asserção indistinguível com e sem guarda (R92).
#[cfg(test)]
mod b1_sala_tests {
    use super::*;

    fn peer() -> (Uuid, PeerTx, mpsc::Receiver<ServerMsg>) {
        let (tx, rx, _shutdown) = PeerTx::new(512, Arc::new(crate::metrics::Metrics::default()));
        (Uuid::new_v4(), tx, rx)
    }

    fn recolher(rx: &mut mpsc::Receiver<ServerMsg>) -> Vec<ServerMsg> {
        let mut v = Vec::new();
        while let Ok(m) = rx.try_recv() {
            v.push(m);
        }
        v
    }

    struct Sala {
        hub: SignalingHub,
        room: Uuid,
        a: Uuid,
        b: Uuid,
        c: Uuid,
        rx_a: mpsc::Receiver<ServerMsg>,
        rx_b: mpsc::Receiver<ServerMsg>,
        rx_c: mpsc::Receiver<ServerMsg>,
    }

    /// Anfitriã `a`, participantes `b` e `c`, receptores já drenados.
    fn sala() -> Sala {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, mut rx_b) = peer();
        let (c, tx_c, mut rx_c) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        hub.join(room, b, b, "bia".into(), false, false, false, tx_b);
        hub.join(room, c, c, "carlos".into(), false, false, false, tx_c);
        recolher(&mut rx_a);
        recolher(&mut rx_b);
        recolher(&mut rx_c);
        Sala {
            hub,
            room,
            a,
            b,
            c,
            rx_a,
            rx_b,
            rx_c,
        }
    }

    /// Grava o que o `Spotlight` pediu ao SFU (R225).
    #[derive(Default)]
    struct PalcoFalso(
        std::sync::Mutex<Vec<(Uuid, bool)>>,
        /// O que o `SetRole` pediu ao palco do webinar (A-09).
        std::sync::Mutex<Vec<(Uuid, bool)>>,
    );

    impl StageControl for PalcoFalso {
        fn set_pinned(&self, _room_id: Uuid, publisher: Uuid, on: bool) {
            self.0.lock().unwrap().push((publisher, on));
        }
        fn set_on_stage(&self, _room_id: Uuid, peer_id: Uuid, on: bool) {
            self.1.lock().unwrap().push((peer_id, on));
        }
    }

    /// Grava as frases que a dobragem recebeu (ADR-0030).
    #[derive(Default)]
    struct DobragemFalsa(std::sync::Mutex<Vec<String>>, std::sync::atomic::AtomicBool);

    impl DubControl for DobragemFalsa {
        fn say(&self, _room_id: Uuid, text: &str, _spoken: Option<&str>) {
            self.0.lock().unwrap().push(text.to_string());
        }
        fn close(&self, _room_id: Uuid) {
            self.1.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// A frase final chega à dobragem **já limpa pelo DLP** — e é essa a razão
    /// de a dobragem entrar aqui e não num ASR próprio: o que a legenda
    /// mascarou fica mascarado na voz.
    #[tokio::test]
    async fn a_dobragem_recebe_a_frase_ja_limpa_pelo_dlp() {
        let s = sala();
        let dob = Arc::new(DobragemFalsa::default());
        let _ = s.hub.dub.set(dob.clone() as Arc<dyn DubControl>);

        // Um número de cartão no meio da frase: o DLP mascara-o na legenda.
        let crua = "paga no cartão 4111 1111 1111 1111 por favor";
        s.hub.handle(
            s.room,
            s.b,
            // `engine: None` = um cliente que não declara o motor (um cliente
            // antigo). Nunca é recusado por política: ver `recusa_motor`.
            ClientMsg::Transcript {
                text: crua.into(),
                engine: None,
                lang: None,
            },
            None,
        );

        let ditas = dob.0.lock().unwrap().clone();
        assert_eq!(ditas.len(), 1, "a frase final tem de chegar à dobragem");
        assert_eq!(
            ditas[0],
            crate::dlp::clean_caption(crua),
            "a dobragem recebe o MESMO texto que a legenda — limpo"
        );
        assert!(
            !ditas[0].contains("4111 1111 1111 1111"),
            "o número não pode sobreviver até à voz: {}",
            ditas[0]
        );
    }

    /// As pistas fecham quando sai o ÚLTIMO, e não antes: sem isto, uma sala
    /// abandonada ficava com a dobragem ligada até o processo morrer.
    #[tokio::test]
    async fn a_dobragem_fecha_quando_a_sala_esvazia() {
        let s = sala();
        let dob = Arc::new(DobragemFalsa::default());
        let _ = s.hub.dub.set(dob.clone() as Arc<dyn DubControl>);
        let fechou = || dob.1.load(std::sync::atomic::Ordering::Relaxed);
        s.hub.leave(s.room, s.a);
        s.hub.leave(s.room, s.b);
        assert!(!fechou(), "ainda há gente na sala");
        s.hub.leave(s.room, s.c);
        assert!(fechou());
    }

    /// A ORGANIZAÇÃO PROÍBE o motor de voz do browser: a frase não chega a
    /// ninguém, conta-se, e quem a enviou recebe a política de volta.
    ///
    /// A observação é o que os OUTROS peers receberam — não o que o `handle`
    /// devolveu (devolve `true`, como para qualquer mensagem tratada) nem o
    /// que o emissor viu. Uma legenda «recusada» que ainda fosse difundida
    /// passava um teste sobre o valor de retorno e falhava o produto.
    #[tokio::test]
    async fn legenda_da_web_speech_recusada_quando_a_organizacao_a_proibe() {
        let mut s = sala();
        let m = Arc::new(crate::metrics::Metrics::default());
        s.hub.metrics = Some(m.clone());
        s.hub.set_web_speech_forbidden(s.room, true);

        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::Transcript {
                text: "isto foi à Google".into(),
                engine: Some("webspeech".into()),
                lang: None,
            },
            None,
        );

        for (quem, rx) in [("anfitriã", &mut s.rx_a), ("carlos", &mut s.rx_c)] {
            let vistas = recolher(rx);
            assert!(
                !vistas
                    .iter()
                    .any(|msg| matches!(msg, ServerMsg::Transcript { .. })),
                "{quem} não podia receber uma legenda do motor proibido: {vistas:?}"
            );
        }
        assert_eq!(
            m.caption_engine_refused_total
                .load(std::sync::atomic::Ordering::Relaxed),
            1,
            "a recusa tem de ser MEDÍVEL de fora do cliente"
        );
        // E o cliente é informado, para mudar de motor sem recarregar a página
        // — é por aqui que a política alcança quem já estava na sala.
        let do_emissor = recolher(&mut s.rx_b);
        assert!(
            do_emissor
                .iter()
                .any(|msg| matches!(msg, ServerMsg::CaptionPolicy { web_speech: false })),
            "quem enviou tem de receber a política: {do_emissor:?}"
        );
    }

    /// CONTROLO POSITIVO da recusa: a MESMA frase, do MESMO motor, numa
    /// organização que o permite — difunde-se como sempre.
    ///
    /// Sem este caso, uma recusa que travasse TODAS as legendas passaria o
    /// teste de cima e ninguém notaria até alguém abrir uma reunião.
    #[tokio::test]
    async fn a_mesma_legenda_passa_quando_a_organizacao_permite() {
        let mut s = sala();
        let m = Arc::new(crate::metrics::Metrics::default());
        s.hub.metrics = Some(m.clone());
        // Por omissão não há proibição nenhuma (ver a migração 0125).
        assert!(!s.hub.web_speech_forbidden(s.room));

        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::Transcript {
                text: "bom dia".into(),
                engine: Some("webspeech".into()),
                lang: None,
            },
            None,
        );

        let vistas = recolher(&mut s.rx_a);
        assert!(
            vistas
                .iter()
                .any(|msg| matches!(msg, ServerMsg::Transcript { text, .. } if text == "bom dia")),
            "a legenda tem de chegar: {vistas:?}"
        );
        assert_eq!(
            m.caption_engine_refused_total
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }

    /// Os motores SOBERANOS não são tocados pela política, e um cliente que
    /// não declare o motor também não: a política é sobre a Web Speech, e uma
    /// recusa por omissão deixaria sem legendas quem não tem culpa nenhuma.
    #[tokio::test]
    async fn a_politica_nao_apanha_os_motores_soberanos_nem_o_cliente_antigo() {
        for motor in [Some("wasm"), Some("servidor"), None] {
            let mut s = sala();
            s.hub.set_web_speech_forbidden(s.room, true);
            s.hub.handle(
                s.room,
                s.b,
                ClientMsg::Transcript {
                    text: "bom dia".into(),
                    engine: motor.map(String::from),
                    lang: None,
                },
                None,
            );
            let vistas = recolher(&mut s.rx_a);
            assert!(
                vistas.iter().any(
                    |msg| matches!(msg, ServerMsg::Transcript { text, .. } if text == "bom dia")
                ),
                "o motor {motor:?} não é o proibido e tem de passar: {vistas:?}"
            );
        }
    }

    /// A parcial segue a mesma regra da final. Tinha de ser dito num teste
    /// próprio: são dois braços diferentes do `handle`, e proteger só o da
    /// frase final deixava a legenda ao vivo — a que aparece no ecrã enquanto
    /// se fala — a sair do motor proibido.
    #[tokio::test]
    async fn a_parcial_da_web_speech_tambem_e_recusada() {
        let mut s = sala();
        s.hub.set_web_speech_forbidden(s.room, true);
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::TranscriptInterim {
                text: "isto foi à Goo".into(),
                engine: Some("webspeech".into()),
            },
            None,
        );
        let vistas = recolher(&mut s.rx_a);
        assert!(
            !vistas
                .iter()
                .any(|msg| matches!(msg, ServerMsg::TranscriptInterim { .. })),
            "a parcial do motor proibido não pode ser difundida: {vistas:?}"
        );
    }

    /// Sem dobragem registada (o caso normal: sem `TTS_URL`), o caminho da
    /// legenda não muda nada — nem sequer tenta.
    #[tokio::test]
    async fn sem_dobragem_registada_a_legenda_segue_igual() {
        let mut s = sala();
        assert!(s.hub.dub.get().is_none());
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::Transcript {
                text: "bom dia".into(),
                engine: None,
                lang: None,
            },
            None,
        );
        // A difusão continua a acontecer — é o que esta sala toda prova.
        let vistas = recolher(&mut s.rx_a);
        assert!(
            vistas
                .iter()
                .any(|m| matches!(m, ServerMsg::Transcript { text, .. } if text == "bom dia")),
            "a legenda tem de continuar a chegar aos outros"
        );
    }

    fn chat(text: &str, reply_to: Option<Uuid>, client_id: Option<&str>) -> ClientMsg {
        ClientMsg::Chat {
            text: text.into(),
            reply_to,
            client_id: client_id.map(String::from),
            to: None,
        }
    }

    fn privada(text: &str, to: Option<Uuid>, reply_to: Option<Uuid>) -> ClientMsg {
        ClientMsg::Chat {
            text: text.into(),
            reply_to,
            client_id: Some("p-1".into()),
            to,
        }
    }

    /// (id, to, to_username, reply_to) de um chat recebido.
    type ChatRecebido = (Uuid, Option<Uuid>, Option<String>, Option<Uuid>);

    /// O chat privado que chegou a este receptor.
    fn privada_recebida(rx: &mut mpsc::Receiver<ServerMsg>) -> Option<ChatRecebido> {
        recolher(rx).into_iter().find_map(|m| match m {
            ServerMsg::Chat {
                id,
                to,
                to_username,
                reply_to,
                ..
            } => Some((id, to, to_username, reply_to)),
            _ => None,
        })
    }

    fn confirmada(rx: &mut mpsc::Receiver<ServerMsg>) -> Option<Uuid> {
        recolher(rx).into_iter().find_map(|m| match m {
            ServerMsg::ChatSent { id, .. } => Some(id),
            _ => None,
        })
    }

    #[tokio::test]
    async fn a_conversa_directa_so_chega_a_quem_a_recebe() {
        let mut s = sala();
        s.hub
            .handle(s.room, s.b, privada("só para ti", Some(s.c), None), None);
        let (id, to, nome, _) = privada_recebida(&mut s.rx_c).expect("o destinatário recebe-a");
        assert_eq!(to, Some(s.c));
        assert_eq!(nome.as_deref(), Some("carlos"));
        assert_eq!(
            confirmada(&mut s.rx_b),
            Some(id),
            "o remetente recebe a confirmação"
        );
        assert!(
            privada_recebida(&mut s.rx_a).is_none(),
            "a anfitriã NÃO lê privadas alheias"
        );
    }

    #[tokio::test]
    async fn responder_a_uma_privada_continua_privado_para_o_mesmo_par() {
        let mut s = sala();
        s.hub
            .handle(s.room, s.b, privada("pergunta", Some(s.c), None), None);
        let (mae, ..) = privada_recebida(&mut s.rx_c).unwrap();
        recolher(&mut s.rx_b);
        // O Carlos responde SEM `to`: o servidor mantém-na privada para a Bia.
        s.hub.handle(
            s.room,
            s.c,
            ClientMsg::Chat {
                text: "resposta".into(),
                reply_to: Some(mae),
                client_id: None,
                to: None,
            },
            None,
        );
        let (_, to, _, reply) = privada_recebida(&mut s.rx_b).expect("a Bia recebe a resposta");
        assert_eq!((to, reply), (Some(s.b), Some(mae)));
        assert!(
            privada_recebida(&mut s.rx_a).is_none(),
            "a resposta não sai do par"
        );

        // Um terceiro não responde a uma privada alheia — nem a pode desviar.
        s.hub
            .handle(s.room, s.a, privada("intrusa", Some(s.b), Some(mae)), None);
        assert!(privada_recebida(&mut s.rx_b).is_none());
        assert!(recolher(&mut s.rx_a)
            .iter()
            .any(|m| matches!(m, ServerMsg::Error { .. })));
    }

    #[tokio::test]
    async fn privada_para_quem_nao_esta_na_sala_ou_para_si_e_recusada() {
        let mut s = sala();
        s.hub
            .handle(s.room, s.b, privada("?", Some(Uuid::new_v4()), None), None);
        s.hub
            .handle(s.room, s.b, privada("eu", Some(s.b), None), None);
        assert!(privada_recebida(&mut s.rx_a).is_none());
        assert!(privada_recebida(&mut s.rx_c).is_none());
        let erros = recolher(&mut s.rx_b)
            .into_iter()
            .filter(|m| matches!(m, ServerMsg::Error { .. }))
            .count();
        assert_eq!(erros, 2);
    }

    #[tokio::test]
    async fn com_o_chat_fechado_a_privada_tambem_so_sai_do_anfitriao() {
        let mut s = sala();
        s.hub
            .handle(s.room, s.a, ClientMsg::ChatToggle { on: false }, None);
        recolher(&mut s.rx_c);
        s.hub
            .handle(s.room, s.b, privada("fechado", Some(s.c), None), None);
        assert!(privada_recebida(&mut s.rx_c).is_none());
        s.hub
            .handle(s.room, s.a, privada("do anfitrião", Some(s.c), None), None);
        assert!(privada_recebida(&mut s.rx_c).is_some());
    }

    #[tokio::test]
    async fn as_reaccoes_de_uma_privada_so_vao_ao_par_e_so_o_par_reage() {
        let mut s = sala();
        s.hub
            .handle(s.room, s.b, privada("olá", Some(s.c), None), None);
        let (id, ..) = privada_recebida(&mut s.rx_c).unwrap();
        recolher(&mut s.rx_b);
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::ChatReact {
                id,
                emoji: "👍".into(),
            },
            None,
        );
        assert!(
            recolher(&mut s.rx_b).is_empty(),
            "um terceiro não reage a uma privada"
        );
        s.hub.handle(
            s.room,
            s.c,
            ClientMsg::ChatReact {
                id,
                emoji: "👍".into(),
            },
            None,
        );
        let reaccoes = |rx: &mut mpsc::Receiver<ServerMsg>| {
            recolher(rx)
                .into_iter()
                .any(|m| matches!(m, ServerMsg::ChatReactions { id: i, .. } if i == id))
        };
        assert!(reaccoes(&mut s.rx_b) && reaccoes(&mut s.rx_c));
        assert!(
            !reaccoes(&mut s.rx_a),
            "a anfitriã não recebe as reacções da privada"
        );
    }

    #[tokio::test]
    async fn a_privada_persiste_com_o_destinatario() {
        let mut s = sala();
        let (store, mut writes, _m) = crate::room_chat::ChatStore::for_test(8);
        s.hub.chat_store = Some(store);
        s.hub
            .handle(s.room, s.b, privada("guardada", Some(s.c), None), None);
        recolher(&mut s.rx_c);
        match writes.try_recv().unwrap() {
            crate::room_chat::ChatWrite::Message {
                to_user_id,
                to_username,
                ..
            } => {
                assert_eq!(to_user_id, Some(s.c));
                assert_eq!(to_username.as_deref(), Some("carlos"));
            }
            other => panic!("esperava a mensagem: {other:?}"),
        }
    }

    fn chat_id(rx: &mut mpsc::Receiver<ServerMsg>) -> Option<(Uuid, i64, Option<Uuid>)> {
        recolher(rx).into_iter().find_map(|m| match m {
            ServerMsg::Chat {
                id, at, reply_to, ..
            } => Some((id, at, reply_to)),
            _ => None,
        })
    }

    // ------------------------------------------------------------- chat

    #[test]
    fn um_cliente_antigo_continua_a_mandar_chat_so_com_texto() {
        let msg: ClientMsg = serde_json::from_str(r#"{"type":"chat","text":"olá"}"#).unwrap();
        match msg {
            ClientMsg::Chat {
                reply_to,
                client_id,
                to: None,
                ..
            } => assert!(reply_to.is_none() && client_id.is_none()),
            _ => panic!("variante errada"),
        }
        // E um cliente antigo que LEIA um chat novo ignora os campos a mais; o
        // contrário (servidor antigo, cliente novo) dá id nulo e at 0.
        let antigo: ServerMsg = serde_json::from_str(
            r#"{"type":"chat","from":"00000000-0000-0000-0000-000000000001","username":"x","text":"y"}"#,
        )
        .unwrap();
        assert!(matches!(antigo, ServerMsg::Chat { at: 0, .. }));
    }

    #[tokio::test]
    async fn o_chat_leva_id_e_hora_e_o_remetente_recebe_a_confirmacao() {
        let mut s = sala();
        s.hub
            .handle(s.room, s.b, chat("olá", None, Some("c-1")), None);
        let (id, at, reply) = chat_id(&mut s.rx_a).expect("a anfitriã recebe o chat");
        assert!(!id.is_nil() && at > 0 && reply.is_none());
        let confirmacao = recolher(&mut s.rx_b);
        assert!(
            confirmacao.iter().any(|m| matches!(
                m,
                ServerMsg::ChatSent { client_id, id: i, .. } if client_id == "c-1" && *i == id
            )),
            "o remetente tem de saber o id da mensagem que desenhou: {confirmacao:?}"
        );
        // Sem `client_id` (cliente antigo) não há eco nenhum.
        s.hub.handle(s.room, s.b, chat("outra", None, None), None);
        assert!(
            recolher(&mut s.rx_b).is_empty(),
            "o cliente antigo não recebe eco"
        );
    }

    #[tokio::test]
    async fn um_fio_so_se_aceita_sobre_uma_mensagem_recente_da_sala() {
        let mut s = sala();
        s.hub
            .handle(s.room, s.a, chat("pergunta", None, None), None);
        let (mae, _, _) = chat_id(&mut s.rx_b).unwrap();
        recolher(&mut s.rx_c);

        s.hub
            .handle(s.room, s.b, chat("resposta", Some(mae), None), None);
        assert_eq!(chat_id(&mut s.rx_c).unwrap().2, Some(mae));

        // Um id que não é desta sala (ou inventado) é recusado, com erro a quem
        // mandou — não entra como mensagem solta.
        s.hub.handle(
            s.room,
            s.b,
            chat("perdida", Some(Uuid::new_v4()), None),
            None,
        );
        assert!(
            chat_id(&mut s.rx_c).is_none(),
            "fio inválido não é difundido"
        );
        assert!(recolher(&mut s.rx_b)
            .iter()
            .any(|m| matches!(m, ServerMsg::Error { .. })));
    }

    #[tokio::test]
    async fn o_chat_e_as_reaccoes_vao_para_a_fila_de_persistencia() {
        let mut s = sala();
        let (store, mut writes, _m) = crate::room_chat::ChatStore::for_test(16);
        s.hub.chat_store = Some(store);
        s.hub.handle(s.room, s.b, chat("guardar", None, None), None);
        let (id, _, _) = chat_id(&mut s.rx_a).unwrap();
        s.hub.handle(s.room, s.c, chat("fio", Some(id), None), None);
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::ChatReact {
                id,
                emoji: "👍".into(),
            },
            None,
        );
        let w1 = writes.try_recv().expect("a mensagem foi enfileirada");
        match w1 {
            ChatWrite::Message {
                id: i,
                room_id,
                user_id,
                parent_id,
                ..
            } => {
                assert_eq!((i, room_id, user_id, parent_id), (id, s.room, s.b, None));
            }
            other => panic!("esperava a mensagem: {other:?}"),
        }
        assert!(matches!(
            writes.try_recv().unwrap(),
            ChatWrite::Message { parent_id: Some(p), .. } if p == id
        ));
        assert!(matches!(
            writes.try_recv().unwrap(),
            ChatWrite::Reaction { message_id, on: true, .. } if message_id == id
        ));
    }

    #[tokio::test]
    async fn fila_de_persistencia_cheia_descarta_e_conta_sem_travar_a_sala() {
        let mut s = sala();
        let (store, _writes, m) = crate::room_chat::ChatStore::for_test(1);
        s.hub.chat_store = Some(store);
        s.hub.handle(s.room, s.b, chat("1", None, None), None);
        s.hub.handle(s.room, s.b, chat("2", None, None), None);
        // A sala recebeu as duas; o histórico perdeu uma e contou-a.
        let n = recolher(&mut s.rx_a)
            .iter()
            .filter(|m| matches!(m, ServerMsg::Chat { .. }))
            .count();
        assert_eq!(n, 2);
        assert_eq!(m.chat_persist_dropped_total.load(Relaxed), 1);
    }

    #[tokio::test]
    async fn reaccao_liga_e_desliga_por_conta_e_chega_a_toda_a_sala() {
        let mut s = sala();
        s.hub.handle(s.room, s.b, chat("x", None, None), None);
        let (id, _, _) = chat_id(&mut s.rx_a).unwrap();
        let reagir = |hub: &SignalingHub, quem| {
            hub.handle(
                s.room,
                quem,
                ClientMsg::ChatReact {
                    id,
                    emoji: "🎉".into(),
                },
                None,
            )
        };
        let contagem = |rx: &mut mpsc::Receiver<ServerMsg>| {
            recolher(rx).into_iter().rev().find_map(|m| match m {
                ServerMsg::ChatReactions { counts, .. } => Some(counts),
                _ => None,
            })
        };
        reagir(&s.hub, s.a);
        reagir(&s.hub, s.c);
        assert_eq!(contagem(&mut s.rx_b).unwrap().get("🎉"), Some(&2));
        // Quem reage também recebe a contagem (é estado, não eco).
        assert!(contagem(&mut s.rx_c).is_some());
        reagir(&s.hub, s.c);
        assert_eq!(contagem(&mut s.rx_b).unwrap().get("🎉"), Some(&1));
        // Mensagem desconhecida: nada.
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::ChatReact {
                id: Uuid::new_v4(),
                emoji: "🎉".into(),
            },
            None,
        );
        assert!(contagem(&mut s.rx_b).is_none());
    }

    #[tokio::test]
    async fn com_o_chat_fechado_um_participante_nao_reage() {
        let mut s = sala();
        s.hub.handle(s.room, s.b, chat("x", None, None), None);
        let (id, _, _) = chat_id(&mut s.rx_a).unwrap();
        s.hub
            .handle(s.room, s.a, ClientMsg::ChatToggle { on: false }, None);
        recolher(&mut s.rx_a);
        s.hub.handle(
            s.room,
            s.c,
            ClientMsg::ChatReact {
                id,
                emoji: "👍".into(),
            },
            None,
        );
        assert!(!recolher(&mut s.rx_a)
            .iter()
            .any(|m| matches!(m, ServerMsg::ChatReactions { .. })));
    }

    // ------------------------------------------------------------- papéis

    fn papel(hub: &SignalingHub, room: Uuid, p: Uuid) -> Role {
        hub.rooms
            .get(&room)
            .unwrap()
            .peers
            .get(&p)
            .unwrap()
            .effective_role()
    }

    /// **A-09** — num webinar, dar ou tirar a palavra muda o que o SFU
    /// encaminha, não só o crachá. O efeito na media está em
    /// `sfu_e2e::webinar_quem_esta_fora_de_palco_nao_chega_a_ninguem`; aqui
    /// mede-se o que o `Hub` PEDE ao SFU.
    ///
    /// Controlo: numa reunião normal, o mesmo `SetRole` não mexe no palco —
    /// senão todas as salas passavam a calar quem não é orador.
    #[tokio::test]
    async fn num_webinar_o_papel_decide_quem_publica_no_sfu() {
        let s = sala();
        let palco = Arc::new(PalcoFalso::default());
        let _ = s.hub.stage.set(palco.clone() as Arc<dyn StageControl>);

        // Reunião normal: o papel não toca no palco.
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::SetRole {
                to: s.b,
                role: Role::Speaker,
            },
            None,
        );
        assert!(
            palco.1.lock().unwrap().is_empty(),
            "fora de um webinar, o SetRole não pode mexer no palco"
        );

        // Webinar: promover põe em palco, despromover tira.
        s.hub.set_broadcast(s.room, true);
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::SetRole {
                to: s.c,
                role: Role::Speaker,
            },
            None,
        );
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::SetRole {
                to: s.c,
                role: Role::Attendee,
            },
            None,
        );
        assert_eq!(
            palco.1.lock().unwrap().as_slice(),
            &[(s.c, true), (s.c, false)],
            "promover e despromover o Carlos num webinar"
        );

        // Quem não é anfitrião não muda papéis — nem o palco.
        palco.1.lock().unwrap().clear();
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::SetRole {
                to: s.c,
                role: Role::Speaker,
            },
            None,
        );
        assert!(
            palco.1.lock().unwrap().is_empty(),
            "só o anfitrião dá a palavra"
        );
    }

    #[test]
    fn em_palco_sao_os_papeis_que_publicam() {
        for r in [Role::Host, Role::Cohost, Role::Speaker, Role::Broadcast] {
            assert!(em_palco(r), "{r:?}");
        }
        assert!(!em_palco(Role::Attendee));
    }

    #[tokio::test]
    async fn anfitria_da_um_papel_e_toda_a_sala_sabe() {
        let mut s = sala();
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::SetRole {
                to: s.b,
                role: Role::Speaker,
            },
            None,
        );
        assert_eq!(papel(&s.hub, s.room, s.b), Role::Speaker);
        assert!(recolher(&mut s.rx_c).iter().any(|m| matches!(
            m,
            ServerMsg::PeerRole { peer_id, role: Role::Speaker, can_admit: false } if *peer_id == s.b
        )));
    }

    #[tokio::test]
    async fn participante_nao_da_papeis_a_ninguem() {
        let s = sala();
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::SetRole {
                to: s.c,
                role: Role::Cohost,
            },
            None,
        );
        assert_eq!(papel(&s.hub, s.room, s.c), Role::Attendee);
    }

    #[tokio::test]
    async fn host_nao_se_da_por_set_role_nem_se_tira_ao_anfitriao() {
        let s = sala();
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::SetRole {
                to: s.b,
                role: Role::Host,
            },
            None,
        );
        assert_eq!(papel(&s.hub, s.room, s.b), Role::Attendee);
        assert!(!s.hub.is_host(s.room, s.b));
    }

    #[tokio::test]
    async fn co_anfitriao_recebe_a_fila_e_admite() {
        let mut s = sala();
        let (g, _gtx, _grx) = peer();
        let (admit_tx, mut admit_rx) = oneshot::channel();
        s.hub.add_waiting_with(
            s.room,
            g,
            "convidado".into(),
            JoinExtras {
                origin: Some(Origin::Guest),
                ..Default::default()
            },
            admit_tx,
        );
        // Antes da promoção, `b` não admite ninguém.
        s.hub.handle(s.room, s.b, ClientMsg::Admit { to: g }, None);
        assert!(admit_rx.try_recv().is_err(), "participante não admite");

        recolher(&mut s.rx_b);
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::SetRole {
                to: s.b,
                role: Role::Cohost,
            },
            None,
        );
        let fila = recolher(&mut s.rx_b);
        assert!(
            fila.iter().any(|m| matches!(
                m,
                ServerMsg::WaitingJoin { peer } if peer.peer_id == g && peer.origin == Some(Origin::Guest)
            )),
            "quem passa a admitir recebe quem já está à espera: {fila:?}"
        );
        s.hub.handle(s.room, s.b, ClientMsg::Admit { to: g }, None);
        assert_eq!(admit_rx.try_recv().ok(), Some(true));
    }

    #[tokio::test]
    async fn o_papel_volta_com_o_lugar_reclamado() {
        let s = sala();
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::SetRole {
                to: s.b,
                role: Role::Cohost,
            },
            None,
        );
        let segredo = s
            .hub
            .rooms
            .get(&s.room)
            .unwrap()
            .peers
            .get(&s.b)
            .unwrap()
            .reconnect_secret
            .expose()
            .to_string();
        assert!(s.hub.disconnect(s.room, s.b));
        let lugar = s
            .hub
            .reclaim(s.room, &segredo, std::time::Duration::from_secs(30))
            .expect("reclama");
        assert_eq!(lugar.role, Role::Cohost);
    }

    // ------------------------------------------------------------- destaque

    #[tokio::test]
    async fn destaque_para_todos_fica_na_sala_e_cai_quando_a_pessoa_sai() {
        let mut s = sala();
        s.hub
            .handle(s.room, s.a, ClientMsg::Spotlight { peer: Some(s.b) }, None);
        assert!(recolher(&mut s.rx_c)
            .iter()
            .any(|m| matches!(m, ServerMsg::Spotlight { peer: Some(p) } if *p == s.b)));
        assert!(s
            .hub
            .join_snapshot(s.room)
            .iter()
            .any(|m| matches!(m, ServerMsg::Spotlight { peer: Some(_) })));
        s.hub.leave(s.room, s.b);
        assert!(recolher(&mut s.rx_c)
            .iter()
            .any(|m| matches!(m, ServerMsg::Spotlight { peer: None })));
        assert!(s.hub.join_snapshot(s.room).is_empty());
    }

    #[tokio::test]
    async fn participante_nao_destaca_ninguem() {
        let mut s = sala();
        s.hub
            .handle(s.room, s.b, ClientMsg::Spotlight { peer: Some(s.c) }, None);
        assert!(!recolher(&mut s.rx_a)
            .iter()
            .any(|m| matches!(m, ServerMsg::Spotlight { .. })));
        assert!(s.hub.join_snapshot(s.room).is_empty());
    }

    /// **R225** — destacar passa a valer no ENCAMINHAMENTO, não só na interface.
    ///
    /// Antes, o `Spotlight` guardava e difundia; o SFU nunca sabia, e numa sala
    /// de cinco ou mais podia suprimir o microfone da pessoa destacada. Aqui
    /// mede-se o que o `Hub` PEDE ao SFU — o efeito na media está em
    /// `sfu_e2e::palco_impede_o_selector_de_calar_quem_esta_destacado`.
    #[tokio::test]
    async fn destacar_fixa_o_audio_no_sfu_e_liberta_o_anterior() {
        let mut s = sala();
        let palco = Arc::new(PalcoFalso::default());
        let _ = s.hub.stage.set(palco.clone() as Arc<dyn StageControl>);

        s.hub
            .handle(s.room, s.a, ClientMsg::Spotlight { peer: Some(s.b) }, None);
        assert_eq!(
            palco.0.lock().unwrap().as_slice(),
            &[(s.b, true)],
            "destacar a Bia tem de a fixar no SFU"
        );

        // Trocar de destacado liberta o anterior: senão ficavam dois fora do
        // top-N para sempre, e o selector deixava de selecionar.
        palco.0.lock().unwrap().clear();
        s.hub
            .handle(s.room, s.a, ClientMsg::Spotlight { peer: Some(s.c) }, None);
        let pedidos = palco.0.lock().unwrap().clone();
        assert!(
            pedidos.contains(&(s.b, false)) && pedidos.contains(&(s.c, true)),
            "trocar de destacado liberta o anterior e fixa o novo: {pedidos:?}"
        );

        // Limpar o destaque liberta quem estava.
        palco.0.lock().unwrap().clear();
        s.hub
            .handle(s.room, s.a, ClientMsg::Spotlight { peer: None }, None);
        assert_eq!(
            palco.0.lock().unwrap().as_slice(),
            &[(s.c, false)],
            "limpar o destaque devolve o Carlos ao top-N"
        );

        // E quem não é anfitrião não mexe no palco (R94: as duas metades).
        palco.0.lock().unwrap().clear();
        s.hub
            .handle(s.room, s.b, ClientMsg::Spotlight { peer: Some(s.c) }, None);
        assert!(
            palco.0.lock().unwrap().is_empty(),
            "um participante não destaca ninguém, logo não fixa nada no SFU"
        );
        let _ = (&mut s.rx_a, &mut s.rx_b, &mut s.rx_c);
    }

    // ------------------------------------------------------ início e ao vivo

    #[tokio::test]
    async fn a_hora_de_inicio_e_a_da_primeira_entrada_e_nao_muda() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _r) = peer();
        let (b, tx_b, _r2) = peer();
        let e1 = hub.join(room, a, a, "a".into(), true, true, false, tx_a);
        assert!(e1.started_at > 0);
        let e2 = hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        assert_eq!(e1.started_at, e2.started_at);
    }

    #[tokio::test]
    async fn ao_vivo_chega_a_toda_a_sala_e_a_quem_entra_depois() {
        let mut s = sala();
        let info = LiveInfo {
            on: true,
            destinations: vec![LiveDestination {
                label: "YouTube".into(),
                state: "live".into(),
                kbps: Some(4500),
            }],
            since: None,
        };
        let g = s.hub.set_live(s.room, info).expect("sala existe");
        let since = g.since.expect("carimbado ao arrancar");
        for rx in [&mut s.rx_a, &mut s.rx_b, &mut s.rx_c] {
            assert!(recolher(rx)
                .iter()
                .any(|m| matches!(m, ServerMsg::Live { on: true, .. })));
        }
        // Uma actualização de estado mantém a hora de arranque.
        let g2 = s
            .hub
            .set_live(
                s.room,
                LiveInfo {
                    on: true,
                    destinations: vec![],
                    since: None,
                },
            )
            .unwrap();
        assert_eq!(g2.since, Some(since));
        assert!(s
            .hub
            .join_snapshot(s.room)
            .iter()
            .any(|m| matches!(m, ServerMsg::Live { on: true, .. })));
        s.hub.set_live(s.room, LiveInfo::default());
        assert!(s.hub.join_snapshot(s.room).is_empty());
        // Sala que não existe neste nó: não cria estado.
        assert!(s
            .hub
            .set_live(Uuid::new_v4(), LiveInfo::default())
            .is_none());
    }

    // ------------------------------------------------------- sala de espera

    #[test]
    fn quem_nao_tem_entrada_directa_espera_mesmo_com_a_sala_de_espera_desligada() {
        let sem_convite = WaitPolicy {
            token_wait: true,
            lobby: Some(true),
            waiting_room: Some(false),
        };
        assert!(sem_convite.must_wait(Some(false)));
        let convidado = WaitPolicy {
            token_wait: true,
            lobby: Some(false),
            waiting_room: Some(true),
        };
        assert!(convidado.must_wait(None), "vale a configuração da sala");
        assert!(
            !convidado.must_wait(Some(false)),
            "o runtime do anfitrião ganha"
        );
        // Token antigo: só há `wait`.
        let antigo = WaitPolicy {
            token_wait: true,
            lobby: None,
            waiting_room: None,
        };
        assert!(antigo.must_wait(Some(false)));
    }

    #[tokio::test]
    async fn anfitria_liga_a_sala_de_espera_e_participante_nao() {
        let mut s = sala();
        s.hub
            .handle(s.room, s.b, ClientMsg::WaitingRoom { on: true }, None);
        assert_eq!(s.hub.waiting_room_of(s.room), None);
        s.hub
            .handle(s.room, s.a, ClientMsg::WaitingRoom { on: true }, None);
        assert_eq!(s.hub.waiting_room_of(s.room), Some(true));
        assert!(recolher(&mut s.rx_c).iter().any(|m| matches!(
            m,
            ServerMsg::RoomSettings {
                waiting_room: true,
                ..
            }
        )));
        // O token do dono não se sobrepõe ao que o anfitrião decidiu.
        s.hub.init_waiting_room(s.room, false);
        assert_eq!(s.hub.waiting_room_of(s.room), Some(true));
    }

    #[tokio::test]
    async fn admitir_todos_so_para_quem_admite() {
        let s = sala();
        let mut decisoes = Vec::new();
        for i in 0..3 {
            let (admit_tx, admit_rx) = oneshot::channel();
            s.hub
                .add_waiting(s.room, Uuid::new_v4(), format!("g{i}"), admit_tx);
            decisoes.push(admit_rx);
        }
        s.hub.handle(s.room, s.b, ClientMsg::AdmitAll, None);
        assert_eq!(
            s.hub.waiting_list(s.room).len(),
            3,
            "participante não admite"
        );
        s.hub.handle(s.room, s.a, ClientMsg::AdmitAll, None);
        assert!(s.hub.waiting_list(s.room).is_empty());
        for mut d in decisoes {
            assert_eq!(d.try_recv().ok(), Some(true));
        }
    }

    // ------------------------------------------------------------- Q&A

    fn pergunta(s: &Sala) -> Uuid {
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::QaAsk {
                text: "porquê?".into(),
            },
            None,
        );
        s.hub
            .rooms
            .get(&s.room)
            .unwrap()
            .questions
            .last()
            .unwrap()
            .id
    }

    fn ultima_qa(rx: &mut mpsc::Receiver<ServerMsg>) -> Option<Vec<QaView>> {
        recolher(rx).into_iter().rev().find_map(|m| match m {
            ServerMsg::Qa { questions } => Some(questions),
            _ => None,
        })
    }

    #[tokio::test]
    async fn pergunta_escondida_nao_sai_para_os_participantes() {
        let mut s = sala();
        let id = pergunta(&s);
        s.hub
            .handle(s.room, s.a, ClientMsg::QaHide { id, hidden: true }, None);
        let da_anfitria = ultima_qa(&mut s.rx_a).unwrap();
        assert!(da_anfitria[0].hidden, "a anfitriã vê-a marcada");
        assert!(
            ultima_qa(&mut s.rx_c).unwrap().is_empty(),
            "esconder na interface não esconde nada a quem lê o socket"
        );
        assert!(s.hub.qa_view_for(s.room, false).is_empty());
    }

    #[tokio::test]
    async fn participante_nao_esconde_nem_destaca_perguntas() {
        let s = sala();
        let id = pergunta(&s);
        s.hub
            .handle(s.room, s.c, ClientMsg::QaHide { id, hidden: true }, None);
        s.hub
            .handle(s.room, s.c, ClientMsg::QaSpotlight { id: Some(id) }, None);
        let q = &s.hub.qa_view_for(s.room, true)[0];
        assert!(!q.hidden && !q.spotlight);
    }

    #[tokio::test]
    async fn so_uma_pergunta_em_destaque_e_destacar_mostra() {
        let s = sala();
        let p1 = pergunta(&s);
        let p2 = pergunta(&s);
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::QaHide {
                id: p2,
                hidden: true,
            },
            None,
        );
        s.hub
            .handle(s.room, s.a, ClientMsg::QaSpotlight { id: Some(p1) }, None);
        s.hub
            .handle(s.room, s.a, ClientMsg::QaSpotlight { id: Some(p2) }, None);
        let v = s.hub.qa_view_for(s.room, true);
        let q1 = v.iter().find(|q| q.id == p1).unwrap();
        let q2 = v.iter().find(|q| q.id == p2).unwrap();
        assert!(!q1.spotlight && q2.spotlight && !q2.hidden);
    }

    // ------------------------------------------------------------- quadro

    fn traco(id: Option<Uuid>) -> WbStrokeData {
        WbStrokeData {
            pts: vec![[0.1, 0.1], [0.2, 0.2]],
            c: "#000".into(),
            w: 2.0,
            id,
            kind: WbKind::Stroke,
            text: None,
            shape: None,
            by: Some("mentira".into()),
            page: 0,
            p: None,
        }
    }

    fn objectos(hub: &SignalingHub, room: Uuid) -> Vec<WbStrokeData> {
        hub.wb_snapshot(room)
    }

    #[tokio::test]
    async fn quem_entra_depois_nao_apaga_o_quadro_de_uma_sala_activa() {
        // Defeito visto na stack de validação (com Redis): a cada entrada o
        // estado do Redis — sem traços, porque o quadro não é lá escrito —
        // substituía o da memória. Quem entrava depois via o quadro vazio, e o
        // servidor esquecia os traços para toda a gente.
        let s = sala();
        for _ in 0..3 {
            s.hub.handle(
                s.room,
                s.b,
                ClientMsg::WbStroke {
                    stroke: traco(None),
                },
                None,
            );
        }
        assert_eq!(objectos(&s.hub, s.room).len(), 3);
        // O que o `handle_socket` faz ANTES de juntar quem chega, com o Redis vazio.
        s.hub
            .apply_redis_state(s.room, vec![], vec![], vec![], None, false, false);
        assert_eq!(
            objectos(&s.hub, s.room).len(),
            3,
            "o Redis não apaga o quadro de uma sala com gente"
        );
    }

    #[test]
    fn uma_sala_que_acorda_neste_no_recupera_o_quadro_do_redis() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        hub.apply_redis_state(
            room,
            vec![],
            vec![],
            vec![traco(Some(Uuid::new_v4()))],
            None,
            true,
            false,
        );
        assert_eq!(objectos(&hub, room).len(), 1);
        assert!(hub.is_locked(room));
    }

    #[test]
    fn um_traco_antigo_sem_campos_novos_continua_valido() {
        let t: WbStrokeData =
            serde_json::from_str(r#"{"pts":[[0,0],[1,1]],"c":"red","w":3}"#).unwrap();
        assert!(t.is_valid(1));
        assert_eq!(t.kind, WbKind::Stroke);
    }

    #[test]
    fn objectos_mal_formados_sao_recusados() {
        let mut nota = traco(None);
        nota.kind = WbKind::Note;
        nota.pts = vec![[0.5, 0.5]];
        assert!(!nota.is_valid(1), "nota sem texto");
        nota.text = Some("lembrar".into());
        assert!(nota.is_valid(1));
        let mut forma = traco(None);
        forma.kind = WbKind::Shape;
        forma.shape = Some("hexagono".into());
        assert!(!forma.is_valid(1));
        let mut pressao = traco(None);
        pressao.p = Some(vec![0.5, f32::NAN]);
        assert!(!pressao.is_valid(1), "pressão com NaN");
        pressao.p = Some(vec![0.5]);
        assert!(!pressao.is_valid(1), "pressão com comprimento errado");
        pressao.p = Some(vec![0.2, 0.9]);
        assert!(pressao.is_valid(1));
        let mut pagina = traco(None);
        pagina.page = 1;
        assert!(!pagina.is_valid(1), "página que não existe");
    }

    #[tokio::test]
    async fn o_servidor_carimba_o_autor_e_o_id() {
        let mut s = sala();
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::WbStroke {
                stroke: traco(None),
            },
            None,
        );
        let recebido = recolher(&mut s.rx_c)
            .into_iter()
            .find_map(|m| match m {
                ServerMsg::WbStroke { stroke } => Some(stroke),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            recebido.by.as_deref(),
            Some("bia"),
            "o autor é o do servidor"
        );
        assert!(recebido.id.is_some());
    }

    #[tokio::test]
    async fn um_id_repetido_nao_reescreve_o_objecto_de_outra_pessoa() {
        let s = sala();
        let id = Uuid::new_v4();
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::WbStroke {
                stroke: traco(Some(id)),
            },
            None,
        );
        s.hub.handle(
            s.room,
            s.c,
            ClientMsg::WbStroke {
                stroke: traco(Some(id)),
            },
            None,
        );
        let v = objectos(&s.hub, s.room);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].by.as_deref(), Some("bia"));
    }

    #[tokio::test]
    async fn apagar_e_mover_so_o_autor_ou_a_anfitria() {
        let mut s = sala();
        let id = Uuid::new_v4();
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::WbStroke {
                stroke: traco(Some(id)),
            },
            None,
        );
        // c não é o autor.
        s.hub.handle(s.room, s.c, ClientMsg::WbErase { id }, None);
        s.hub.handle(
            s.room,
            s.c,
            ClientMsg::WbTransform {
                id,
                dx: 0.3,
                dy: 0.0,
            },
            None,
        );
        let v = objectos(&s.hub, s.room);
        assert_eq!(v.len(), 1, "outro participante não apaga");
        assert_eq!(v[0].pts[0], [0.1, 0.1], "outro participante não move");
        // O autor move.
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::WbTransform {
                id,
                dx: 0.1,
                dy: 0.0,
            },
            None,
        );
        assert!((objectos(&s.hub, s.room)[0].pts[0][0] - 0.2).abs() < 1e-6);
        // A anfitriã apaga.
        recolher(&mut s.rx_c);
        s.hub.handle(s.room, s.a, ClientMsg::WbErase { id }, None);
        assert!(objectos(&s.hub, s.room).is_empty());
        assert!(recolher(&mut s.rx_c)
            .iter()
            .any(|m| matches!(m, ServerMsg::WbErase { id: i } if *i == id)));
    }

    #[tokio::test]
    async fn editar_texto_so_em_notas_e_caixas_de_texto() {
        let s = sala();
        let traco_id = Uuid::new_v4();
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::WbStroke {
                stroke: traco(Some(traco_id)),
            },
            None,
        );
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::WbUpdate {
                id: traco_id,
                text: "x".into(),
            },
            None,
        );
        assert!(objectos(&s.hub, s.room)[0].text.is_none());

        let nota_id = Uuid::new_v4();
        let mut nota = traco(Some(nota_id));
        nota.kind = WbKind::Note;
        nota.pts = vec![[0.4, 0.4]];
        nota.text = Some("antes".into());
        s.hub
            .handle(s.room, s.b, ClientMsg::WbStroke { stroke: nota }, None);
        s.hub.handle(
            s.room,
            s.c,
            ClientMsg::WbUpdate {
                id: nota_id,
                text: "vandalismo".into(),
            },
            None,
        );
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::WbUpdate {
                id: nota_id,
                text: "depois".into(),
            },
            None,
        );
        let v = objectos(&s.hub, s.room);
        let n = v.iter().find(|o| o.id == Some(nota_id)).unwrap();
        assert_eq!(n.text.as_deref(), Some("depois"));
    }

    #[tokio::test]
    async fn quadro_restrito_so_deixa_escrever_quem_foi_autorizado() {
        let s = sala();
        s.hub
            .handle(s.room, s.a, ClientMsg::WbLock { on: true }, None);
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::WbStroke {
                stroke: traco(None),
            },
            None,
        );
        assert!(
            objectos(&s.hub, s.room).is_empty(),
            "sem autorização não escreve"
        );
        s.hub.handle(s.room, s.b, ClientMsg::WbClear, None);
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::WbGrant {
                to: s.b,
                allowed: true,
            },
            None,
        );
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::WbStroke {
                stroke: traco(None),
            },
            None,
        );
        s.hub.handle(
            s.room,
            s.a,
            ClientMsg::WbStroke {
                stroke: traco(None),
            },
            None,
        );
        assert_eq!(
            objectos(&s.hub, s.room).len(),
            2,
            "autorizado e anfitriã escrevem"
        );
        // `c` sem autorização não limpa o quadro dos outros.
        s.hub.handle(s.room, s.c, ClientMsg::WbClear, None);
        assert_eq!(objectos(&s.hub, s.room).len(), 2);
        assert!(s
            .hub
            .join_snapshot(s.room)
            .iter()
            .any(|m| matches!(m, ServerMsg::WbWriters { restricted: true, writers } if writers == &vec![s.b])));
    }

    #[tokio::test]
    async fn participante_nao_restringe_o_quadro_nem_se_autoriza() {
        let s = sala();
        s.hub
            .handle(s.room, s.b, ClientMsg::WbLock { on: true }, None);
        assert!(!s.hub.rooms.get(&s.room).unwrap().wb_restricted);
        s.hub
            .handle(s.room, s.a, ClientMsg::WbLock { on: true }, None);
        s.hub.handle(
            s.room,
            s.b,
            ClientMsg::WbGrant {
                to: s.c,
                allowed: true,
            },
            None,
        );
        assert!(s.hub.rooms.get(&s.room).unwrap().wb_writers.is_empty());
    }

    #[tokio::test]
    async fn paginas_quem_escreve_acrescenta_e_so_quem_manda_muda_a_de_todos() {
        let mut s = sala();
        s.hub.handle(s.room, s.b, ClientMsg::WbAddPage, None);
        let mut t = traco(None);
        t.page = 1;
        s.hub
            .handle(s.room, s.b, ClientMsg::WbStroke { stroke: t }, None);
        assert_eq!(
            objectos(&s.hub, s.room).len(),
            1,
            "página nova aceita traços"
        );
        s.hub
            .handle(s.room, s.c, ClientMsg::WbPage { page: 1 }, None);
        assert_eq!(
            s.hub.rooms.get(&s.room).unwrap().wb_page,
            0,
            "participante não muda a página de todos"
        );
        s.hub
            .handle(s.room, s.a, ClientMsg::WbPage { page: 5 }, None);
        assert_eq!(
            s.hub.rooms.get(&s.room).unwrap().wb_page,
            0,
            "página inexistente"
        );
        recolher(&mut s.rx_c);
        s.hub
            .handle(s.room, s.a, ClientMsg::WbPage { page: 1 }, None);
        assert!(recolher(&mut s.rx_c).iter().any(|m| matches!(
            m,
            ServerMsg::WbPages {
                count: 2,
                current: 1
            }
        )));
    }

    #[tokio::test]
    async fn cursores_sao_descartaveis_e_travados_por_emissor() {
        let mut s = sala();
        for _ in 0..200 {
            s.hub.handle(
                s.room,
                s.b,
                ClientMsg::WbCursor {
                    x: 0.5,
                    y: 2.0,
                    laser: true,
                    input: Some("pen".into()),
                },
                None,
            );
        }
        let recebidos: Vec<ServerMsg> = recolher(&mut s.rx_c)
            .into_iter()
            .filter(|m| matches!(m, ServerMsg::WbCursor { .. }))
            .collect();
        assert!(!recebidos.is_empty() && recebidos.len() <= CURSOR_BURST as usize + 2);
        assert!(matches!(recebidos[0], ServerMsg::WbCursor { y, .. } if y == 1.0));
        assert!(recebidos[0].is_droppable());
        // Tipo de entrada desconhecido: recusado.
        let (_, tx_d, _rx) = peer();
        let d = Uuid::new_v4();
        s.hub
            .join(s.room, d, d, "d".into(), false, false, false, tx_d);
        recolher(&mut s.rx_c);
        s.hub.handle(
            s.room,
            d,
            ClientMsg::WbCursor {
                x: 0.1,
                y: 0.1,
                laser: false,
                input: Some("joystick".into()),
            },
            None,
        );
        assert!(!recolher(&mut s.rx_c)
            .iter()
            .any(|m| matches!(m, ServerMsg::WbCursor { .. })));
    }

    #[test]
    fn os_controlos_novos_nao_sao_descartaveis() {
        for m in [
            ServerMsg::PeerRole {
                peer_id: Uuid::nil(),
                role: Role::Cohost,
                can_admit: true,
            },
            ServerMsg::Spotlight { peer: None },
            ServerMsg::WbErase { id: Uuid::nil() },
            ServerMsg::WbWriters {
                restricted: true,
                writers: vec![],
            },
            ServerMsg::ChatReactions {
                id: Uuid::nil(),
                counts: Default::default(),
            },
            ServerMsg::Live {
                on: true,
                destinations: vec![],
                since: None,
            },
        ] {
            assert!(!m.is_droppable(), "{m:?}");
        }
    }

    // ------------------------------------------------ origem, cargo, grupos

    #[tokio::test]
    async fn origem_e_cargo_viajam_no_roster_e_um_bot_e_sempre_bot() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, mut rx_a) = peer();
        let (b, tx_b, _rx_b) = peer();
        hub.join_with(
            room,
            a,
            a,
            "ana".into(),
            true,
            true,
            false,
            tx_a,
            JoinExtras {
                origin: Some(Origin::Sso),
                title: Some("Engenheira".into()),
                ..Default::default()
            },
        );
        let e = hub.join_with(
            room,
            b,
            b,
            "bot".into(),
            false,
            false,
            true,
            tx_b,
            JoinExtras {
                origin: Some(Origin::Password),
                role: Role::Host,
                ..Default::default()
            },
        );
        let ana = &e.roster[0];
        assert_eq!(ana.origin, Some(Origin::Sso));
        assert_eq!(ana.title.as_deref(), Some("Engenheira"));
        assert_eq!(ana.role, Role::Host);
        assert!(ana.can_admit);
        let anuncio = recolher(&mut rx_a)
            .into_iter()
            .find_map(|m| match m {
                ServerMsg::PeerJoined { peer } if peer.peer_id == b => Some(peer),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            anuncio.origin,
            Some(Origin::Bot),
            "a origem de um bot não se declara"
        );
        assert_eq!(
            anuncio.role,
            Role::Attendee,
            "ninguém recebe `host` pelos extras"
        );
    }

    #[test]
    fn assign_das_salas_de_grupo() {
        assert_eq!(BreakoutAssign::parse(None), Some(BreakoutAssign::Auto));
        assert_eq!(
            BreakoutAssign::parse(Some("manual")),
            Some(BreakoutAssign::Manual)
        );
        assert_eq!(BreakoutAssign::parse(Some("aleatorio")), None);
        let m: ClientMsg =
            serde_json::from_str(r#"{"type":"breakouts-create","count":3,"minutes":null}"#)
                .unwrap();
        assert!(matches!(m, ClientMsg::BreakoutsCreate { assign: None, .. }));
    }

    #[tokio::test]
    async fn trocar_de_anfitriao_reenvia_a_vista_do_qa_a_cada_lado() {
        let mut s = sala();
        let id = pergunta(&s);
        s.hub
            .handle(s.room, s.a, ClientMsg::QaHide { id, hidden: true }, None);
        recolher(&mut s.rx_a);
        recolher(&mut s.rx_b);
        s.hub
            .handle(s.room, s.a, ClientMsg::TransferHost { to: s.b }, None);
        assert!(
            ultima_qa(&mut s.rx_a).unwrap().is_empty(),
            "quem deixou de mandar deixa de ver as escondidas"
        );
        assert_eq!(ultima_qa(&mut s.rx_b).unwrap().len(), 1);
    }

    use crate::room_chat::ChatWrite;

    // ---------------------------------------------------------------
    //  Convidado SEM conta (guests.rs). A metade negativa: o convidado
    //  não passa a espera sozinho, não admite, não recebe o papel, e
    //  não o ganha por reclamar um lugar.
    // ---------------------------------------------------------------

    fn claims_de_sala(
        owner: bool,
        wait: bool,
        origin: Option<&str>,
        guest: bool,
    ) -> crate::auth::Claims {
        crate::auth::Claims {
            sub: Uuid::new_v4(),
            typ: "room".into(),
            iat: 0,
            exp: 1,
            room: Some(Uuid::new_v4()),
            name: Some("x".into()),
            topo: None,
            owner,
            wait,
            adm: owner,
            is_bot: false,
            origin: origin.map(str::to_string),
            title: None,
            lobby: None,
            wr: None,
            guest,
            embed: false,
            sid: None,
        }
    }

    /// A mesma conta que o `handle_socket` faz: o anfitrião nunca espera.
    fn espera(p: &SeatPolicy, runtime: Option<bool>) -> bool {
        !p.is_host && p.wait.must_wait(runtime)
    }

    /// Extras de um convidado sem conta, como o `seat_policy` os monta.
    fn extras_de_convidado() -> JoinExtras {
        JoinExtras {
            origin: Some(Origin::Guest),
            is_guest: true,
            ..JoinExtras::default()
        }
    }

    #[test]
    fn convidado_espera_sempre_mesmo_com_um_token_mal_emitido() {
        // Um token de convidado com `owner`/`adm`/`wait: false` por erro de
        // emissão continua a esperar e continua sem papel: o claim `guest`
        // manda.
        let p = seat_policy(&claims_de_sala(
            true,
            false,
            Some(crate::auth::ORIGIN_GUEST),
            true,
        ));
        assert!(p.extras.is_guest);
        assert_eq!(p.extras.origin, Some(Origin::Guest));
        assert_eq!(p.extras.role, Role::Attendee, "nem co-anfitrião por `adm`");
        assert!(espera(&p, None), "um convidado nunca entra directo");
        assert!(
            espera(&p, Some(false)),
            "nem quando o anfitrião desliga a sala de espera a meio"
        );
        assert!(!p.is_host && !p.can_admit, "nem manda em nada");

        // Controlo: o dono (membro) entra directo e admite.
        let dono = seat_policy(&claims_de_sala(true, false, None, false));
        assert!(dono.is_host && dono.can_admit && !espera(&dono, None) && !dono.extras.is_guest);
        // E um membro com `wait` espera, como sempre.
        let membro = seat_policy(&claims_de_sala(false, true, None, false));
        assert!(espera(&membro, None) && !membro.is_host && !membro.extras.is_guest);
        // `origin: "guest"` SEM o claim é quem tem conta e entrou pelo link
        // (`rooms::join_room`): não é convidado sem conta, e fica como estava.
        let externo = seat_policy(&claims_de_sala(
            false,
            true,
            Some(crate::auth::ORIGIN_GUEST),
            false,
        ));
        assert!(!externo.extras.is_guest);
        assert_eq!(externo.extras.origin, Some(Origin::Guest));
    }

    #[tokio::test]
    async fn o_anfitriao_ve_o_convidado_como_convidado_na_espera_e_na_sala() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, mut rx_h) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        recolher(&mut rx_h);

        let guest = Uuid::new_v4();
        let (admit_tx, _admit_rx) = oneshot::channel();
        hub.add_waiting_with(room, guest, "Ana".into(), extras_de_convidado(), admit_tx);
        match rx_h.recv().await.unwrap() {
            ServerMsg::WaitingJoin { peer } => {
                assert_eq!(peer.peer_id, guest);
                assert!(
                    peer.is_guest,
                    "a origem tem de chegar ao anfitrião na sala de espera"
                );
            }
            other => panic!("inesperado: {other:?}"),
        }
        // E a quem espreita a sala de espera pela REST.
        assert!(hub.waiting_list(room).iter().any(|w| w.is_guest));

        // Admitido, entra na sala marcado — no anúncio e no roster de quem chega depois.
        let (g, tx_g, _rx_g) = peer();
        hub.join_with(
            room,
            g,
            Uuid::new_v4(),
            "Ana".into(),
            false,
            false,
            false,
            tx_g,
            extras_de_convidado(),
        );
        let anuncio = recolher(&mut rx_h).into_iter().find_map(|m| match m {
            ServerMsg::PeerJoined { peer } if peer.peer_id == g => Some(peer),
            _ => None,
        });
        assert!(anuncio.expect("o anfitrião vê a entrada").is_guest);
        let (m, tx_m, _rx_m) = peer();
        let e = hub.join(room, m, m, "membro".into(), false, false, false, tx_m);
        let visto = e.roster.iter().find(|p| p.peer_id == g).expect("no roster");
        assert!(visto.is_guest && !visto.host);
        // Controlo: um membro não vai marcado.
        let (n, tx_n, _rx_n) = peer();
        let e = hub.join(room, n, n, "outro".into(), false, false, false, tx_n);
        assert!(!e.roster.iter().find(|p| p.peer_id == m).unwrap().is_guest);
    }

    #[tokio::test]
    async fn convidado_nao_admite_ninguem() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, _rx_h) = peer();
        let (g, tx_g, _rx_g) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        // Mesmo que alguém chame `join_with` com papel, um convidado não o leva.
        hub.join_with(
            room,
            g,
            Uuid::new_v4(),
            "Ana".into(),
            true,
            true,
            false,
            tx_g,
            JoinExtras {
                role: Role::Cohost,
                ..extras_de_convidado()
            },
        );
        assert!(
            !hub.is_host(room, g),
            "um convidado nunca entra como anfitrião"
        );

        let outro = Uuid::new_v4();
        let (admit_tx, mut admit_rx) = oneshot::channel();
        hub.add_waiting_with(room, outro, "Bruno".into(), extras_de_convidado(), admit_tx);
        hub.handle(room, g, ClientMsg::Admit { to: outro }, None);
        assert!(
            admit_rx.try_recv().is_err(),
            "um convidado não abre a porta a outro"
        );
        // Nem depois de o anfitrião tentar dar-lhe esse poder, por qualquer
        // das duas vias.
        hub.handle(
            room,
            host,
            ClientMsg::PromoteAdmit {
                to: g,
                allowed: true,
            },
            None,
        );
        hub.handle(
            room,
            host,
            ClientMsg::SetRole {
                to: g,
                role: Role::Cohost,
            },
            None,
        );
        hub.handle(room, g, ClientMsg::Admit { to: outro }, None);
        assert!(
            admit_rx.try_recv().is_err(),
            "um convidado não passa a admitir por promoção"
        );
        // Controlo positivo: o anfitrião abre.
        hub.handle(room, host, ClientMsg::Admit { to: outro }, None);
        assert_eq!(admit_rx.await, Ok(true));
    }

    #[tokio::test]
    async fn um_membro_promovido_admite_e_o_convidado_vai_a_palco() {
        // Controlo positivo das guardas de cima: as MESMAS mensagens para um
        // membro passam; e o papel de apresentação não é vedado ao convidado.
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (host, tx_h, _rx_h) = peer();
        let (b, tx_b, _rx_b) = peer();
        let (g, tx_g, mut rx_g) = peer();
        hub.join(room, host, host, "host".into(), true, true, false, tx_h);
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);
        hub.join_with(
            room,
            g,
            Uuid::new_v4(),
            "Ana".into(),
            false,
            false,
            false,
            tx_g,
            extras_de_convidado(),
        );
        hub.handle(
            room,
            host,
            ClientMsg::SetRole {
                to: b,
                role: Role::Cohost,
            },
            None,
        );
        let outro = Uuid::new_v4();
        let (admit_tx, admit_rx) = oneshot::channel();
        hub.add_waiting(room, outro, "Bruno".into(), admit_tx);
        hub.handle(room, b, ClientMsg::Admit { to: outro }, None);
        assert_eq!(admit_rx.await, Ok(true));

        recolher(&mut rx_g);
        hub.handle(
            room,
            host,
            ClientMsg::SetRole {
                to: g,
                role: Role::Speaker,
            },
            None,
        );
        assert!(recolher(&mut rx_g).into_iter().any(|m| matches!(
            m,
            ServerMsg::PeerRole { peer_id, role: Role::Speaker, can_admit: false } if peer_id == g
        )));
    }

    #[tokio::test]
    async fn convidado_nao_e_promovido_a_anfitriao() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        let (g, tx_g, _rx_g) = peer();
        let (b, tx_b, _rx_b) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        hub.join_with(
            room,
            g,
            Uuid::new_v4(),
            "Ana".into(),
            false,
            false,
            false,
            tx_g,
            extras_de_convidado(),
        );
        hub.join(room, b, b, "b".into(), false, false, false, tx_b);

        hub.handle(room, a, ClientMsg::TransferHost { to: g }, None);
        assert!(!hub.is_host(room, g), "o papel não passa para um convidado");
        assert!(
            hub.is_host(room, a),
            "e o anfitrião não o perde pelo caminho"
        );

        // Controlo positivo: a MESMA chamada para um membro passa. Sem isto, a
        // asserção de cima passaria com a transferência simplesmente partida.
        hub.handle(room, a, ClientMsg::TransferHost { to: b }, None);
        assert!(hub.is_host(room, b) && !hub.is_host(room, a));
    }

    #[tokio::test]
    async fn convidado_que_reclama_o_lugar_continua_convidado() {
        let hub = SignalingHub::default();
        let room = Uuid::new_v4();
        let (a, tx_a, _rx_a) = peer();
        let (g, tx_g, _rx_g) = peer();
        hub.join(room, a, a, "anfitriã".into(), true, true, false, tx_a);
        let segredo = hub
            .join_with(
                room,
                g,
                Uuid::new_v4(),
                "Ana".into(),
                false,
                false,
                false,
                tx_g,
                extras_de_convidado(),
            )
            .reconnect_secret;
        assert!(hub.disconnect(room, g));
        let lugar = hub
            .reclaim(room, &segredo, std::time::Duration::from_secs(45))
            .expect("reclama o próprio lugar");
        assert!(lugar.is_guest, "a origem é do LUGAR: voltar não a apaga");
        assert!(!lugar.is_host && !lugar.can_admit);
    }
}
