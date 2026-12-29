//! A dobragem ao vivo de ponta a ponta (ADR-0030): o anfitrião liga uma língua
//! pelo `/ws`, alguém fala noutra, e a frase chega traduzida ao `tts-server`.
//!
//! PORQUE EXISTE: a primeira versão tinha testes em cada peça e nenhum pelo
//! caminho que uma pessoa usa. Passavam todos, e a dobragem não se conseguia
//! ligar: a origem fixa era igual à única voz, e a tradução não conhecia a
//! etiqueta `pt-PT`. Aqui só o LLM e o Piper são falsos.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{extract::State, routing::post, Json, Router};
use common::fake_ollama::{FakeOllama, Reply};
use common::{Account, TestApp};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type Asked = Arc<Mutex<Vec<Value>>>;

/// 100 ms de WAV PCM 16-bit mono a 48 kHz.
fn wav() -> Vec<u8> {
    let data = vec![1u8; 4_800 * 2];
    let mut w = Vec::new();
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEdata");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    w
}

/// Um `tts-server` falso: guarda o que lhe pediram e devolve som.
async fn fake_tts() -> (String, Asked) {
    async fn say(State(asked): State<Asked>, Json(body): Json<Value>) -> Vec<u8> {
        asked.lock().unwrap().push(body);
        wav()
    }
    let asked = Asked::default();
    let app = Router::new()
        .route("/synthesize", post(say))
        .with_state(asked.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, asked)
}

async fn room(app: &TestApp, owner: &Account, e2ee: bool) -> String {
    let (st, room) = app
        .post(
            "/api/rooms",
            Some(&owner.token),
            json!({"name": "Reunião", "topology": "sfu", "e2ee": e2ee}),
        )
        .await;
    assert_eq!(st, 200, "criar sala: {room}");
    room["code"].as_str().unwrap().to_string()
}

async fn enter(app: &TestApp, code: &str, who: &Account) -> Ws {
    let (st, join) = app
        .post(
            &format!("/api/rooms/{code}/join"),
            Some(&who.token),
            json!({}),
        )
        .await;
    assert_eq!(st, 200, "{join}");
    let url = format!(
        "{}/ws?token={}",
        app.base.replacen("http://", "ws://", 1),
        join["room_token"].as_str().unwrap()
    );
    tokio_tungstenite::connect_async(url)
        .await
        .expect("o /ws recusou a ligação")
        .0
}

async fn send(ws: &mut Ws, msg: Value) {
    ws.send(Message::Text(msg.to_string())).await.unwrap();
}

/// A próxima mensagem do tipo `kind` que satisfaça `ok`.
async fn next_of(ws: &mut Ws, kind: &str, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let wait = async {
        while let Some(m) = ws.next().await {
            if let Message::Text(t) = m.expect("erro no socket") {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["type"] == kind && ok(&v) {
                    return v;
                }
            }
        }
        panic!("o socket fechou à espera de: {what}");
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .unwrap_or_else(|_| panic!("não chegou: {what}"))
}

async fn dub_until(ws: &mut Ws, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    next_of(ws, "dub-languages", what, ok).await
}

/// Recebeu alguma `dub-languages` nesta janela?
async fn any_dub(ws: &mut Ws, window: Duration) -> bool {
    tokio::time::timeout(window, async {
        while let Some(Ok(m)) = ws.next().await {
            if matches!(&m, Message::Text(t) if t.contains("\"dub-languages\"")) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}

#[sqlx::test(migrations = "./migrations")]
async fn quem_fala_frances_ouve_se_em_portugues(db: sqlx::PgPool) {
    let llm = FakeOllama::start(&[], Reply::Answer("bom dia a todos".into())).await;
    let (tts, asked) = fake_tts().await;
    let app = TestApp::spawn_with(db, &[("OLLAMA_URL", &llm.url), ("TTS_URL", &tts)]).await;
    let host = app.new_org("dobra.ao").await;
    let code = room(&app, &host, false).await;
    let mut ws = enter(&app, &code, &host).await;

    // À entrada: o que se pode ligar, e nada ligado.
    let first = dub_until(&mut ws, "a oferta à entrada", |_| true).await;
    assert_eq!(first["available"], json!(["pt-PT"]), "{first}");
    assert_eq!(first["tracks"], json!([]), "{first}");

    send(
        &mut ws,
        json!({"type": "dub-language", "lang": "pt-PT", "on": true}),
    )
    .await;
    let on = dub_until(&mut ws, "a língua ligada", |_| true).await;
    assert_eq!(on["error"], Value::Null, "{on}");
    assert_eq!(on["tracks"][0]["state"], "waiting", "{on}");

    // Português não se dobra para português; francês sim.
    send(
        &mut ws,
        json!({"type": "transcript", "text": "já se ouve", "lang": "pt-AO"}),
    )
    .await;
    send(
        &mut ws,
        json!({"type": "transcript", "text": "bonjour à tous", "lang": "fr-FR"}),
    )
    .await;
    let live = dub_until(&mut ws, "a pista ao vivo", |v| {
        v["tracks"][0]["state"] == "live"
    })
    .await;
    assert!(live["tracks"][0]["delay_ms"].is_u64(), "{live}");
    assert_eq!(
        *asked.lock().unwrap(),
        vec![json!({"text": "bom dia a todos", "lang": "pt-PT"})],
        "só a frase francesa chega à voz, e já traduzida"
    );

    // O LLM cai: a sala fica a saber que a pista parou.
    llm.set_reply(Reply::Status(500, "{}".into()));
    send(
        &mut ws,
        json!({"type": "transcript", "text": "encore", "lang": "fr-FR"}),
    )
    .await;
    dub_until(&mut ws, "a pista parada", |v| {
        v["tracks"][0]["state"] == "stalled"
    })
    .await;

    send(
        &mut ws,
        json!({"type": "dub-language", "lang": "pt-PT", "on": false}),
    )
    .await;
    dub_until(&mut ws, "a língua desligada", |v| v["tracks"] == json!([])).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn as_recusas_dizem_porque_e_nada_fica_ligado(db: sqlx::PgPool) {
    let llm = FakeOllama::start(&[], Reply::Answer("x".into())).await;
    let (tts, _) = fake_tts().await;
    let app = TestApp::spawn_with(db, &[("OLLAMA_URL", &llm.url), ("TTS_URL", &tts)]).await;
    let host = app.new_org("recusa.ao").await;
    let turn_on = json!({"type": "dub-language", "lang": "pt-PT", "on": true});

    // Cifrada ponta a ponta: a voz nasceria no servidor.
    let code = room(&app, &host, true).await;
    let mut ws = enter(&app, &code, &host).await;
    send(&mut ws, turn_on.clone()).await;
    let no = dub_until(&mut ws, "a recusa E2EE", |v| !v["error"].is_null()).await;
    assert_eq!(no["error"], "dubbing.e2ee");
    assert_eq!(no["tracks"], json!([]));

    // Sem a capacidade, mesmo sendo o anfitrião da sala.
    sqlx::query(
        "UPDATE org_role_effective_capabilities SET org_decision = 'deny', dept_decision = 'deny'
          WHERE capability = 'studio.generate_captions'",
    )
    .execute(&app.db)
    .await
    .unwrap();
    let code = room(&app, &host, false).await;
    let mut ws = enter(&app, &code, &host).await;
    send(&mut ws, turn_on.clone()).await;
    let no = dub_until(&mut ws, "a recusa por capacidade", |v| {
        !v["error"].is_null()
    })
    .await;
    assert_eq!(no["error"], "authz.missing_capability");
    assert_eq!(no["tracks"], json!([]));

    // Quem não é anfitrião não liga nada: nem estado, nem recusa.
    let member = app.add_member(&host, "bia", "member").await;
    let mut other = enter(&app, &code, &member).await;
    let knock = next_of(&mut ws, "waiting-join", "o pedido de entrada", |_| true).await;
    send(
        &mut ws,
        json!({"type": "admit", "to": knock["peer"]["peer_id"]}),
    )
    .await;
    dub_until(&mut other, "a oferta à entrada", |_| true).await;
    send(&mut other, turn_on).await;
    assert!(!any_dub(&mut other, Duration::from_secs(1)).await);
}

/// Sem `TTS_URL` não se oferece nada — nem o botão ao anfitrião.
#[sqlx::test(migrations = "./migrations")]
async fn sem_voz_instalada_nao_se_oferece_a_dobragem(db: sqlx::PgPool) {
    let llm = FakeOllama::start(&[], Reply::Answer("x".into())).await;
    let app = TestApp::spawn_with(db, &[("OLLAMA_URL", &llm.url)]).await;
    let host = app.new_org("semvoz.ao").await;
    let code = room(&app, &host, false).await;
    let mut ws = enter(&app, &code, &host).await;
    assert!(!any_dub(&mut ws, Duration::from_secs(1)).await);
    send(
        &mut ws,
        json!({"type": "dub-language", "lang": "pt-PT", "on": true}),
    )
    .await;
    let no = dub_until(&mut ws, "a recusa", |_| true).await;
    assert_eq!(no["error"], "dubbing.unavailable");
}
