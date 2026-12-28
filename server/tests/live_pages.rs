//! O link próprio de uma emissão ao vivo, de ponta a ponta contra Postgres real
//! e por um WebSocket a sério. O ffmpeg é um guião que imita as duas saídas: em
//! HLS escreve a playlist e um segmento; em RTMP é recusado pelo destino.
mod common;

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use common::{Account, TestApp};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const FAKE_FFMPEG: &str = r#"#!/bin/sh
for a; do out=$a; done
case "$out" in
  rtmp*) echo "Connection refused" >&2; exit 1 ;;
esac
head -c 5 > /dev/null
printf 'segmento' > "$(dirname "$out")/seg_0.ts"
printf '#EXTM3U\nseg_0.ts\n' > "$out"
echo "total_size=N/A"
echo "progress=continue"
exec cat > /dev/null
"#;

/// Uma aplicação com o ffmpeg falso, e a pasta onde ele está.
async fn spawn(db: sqlx::PgPool) -> (TestApp, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("dlx-live-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("ffmpeg-falso.sh");
    std::fs::write(&bin, FAKE_FFMPEG).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let app = TestApp::spawn_with(db, &[("FFMPEG_BIN", bin.to_str().unwrap())]).await;
    (app, dir)
}

fn pages(org: &str) -> String {
    format!("/api/orgs/{org}/live-pages")
}

async fn new_page(app: &TestApp, who: &Account, visibility: &str) -> Value {
    let (st, p) = app
        .post(
            &pages(who.org()),
            Some(&who.token),
            json!({"title": "Aula aberta", "visibility": visibility}),
        )
        .await;
    assert_eq!(st, 201, "{p}");
    p
}

/// Põe a sala no ar nos destinos dados.
async fn go_live(app: &TestApp, host: &Account, destinos: Value) -> Ws {
    let room = app.new_room(host, "Estúdio").await;
    let code = room["code"].as_str().unwrap();
    let (st, join) = app
        .post(
            &format!("/api/rooms/{code}/join"),
            Some(&host.token),
            json!({}),
        )
        .await;
    assert_eq!(st, 200, "{join}");
    let base = app.base.replacen("http://", "ws://", 1);
    let url = url::Url::parse_with_params(
        &format!("{base}/api/rooms/{code}/live"),
        &[
            ("token", join["room_token"].as_str().unwrap()),
            ("codec", "video/h264"),
        ],
    )
    .unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(url.as_str())
        .await
        .unwrap();
    ws.send(Message::Text(
        json!({"tipo": "iniciar", "destinos": destinos}).to_string(),
    ))
    .await
    .unwrap();
    // Sem media não há nada «no ar». Uma recusa pode já ter fechado o socket.
    let _ = ws.send(Message::Binary(b"media".to_vec())).await;
    ws
}

/// Lê tramas até uma cumprir a condição.
async fn until(ws: &mut Ws, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    let found = tokio::time::timeout(Duration::from_secs(40), async {
        while let Some(Ok(m)) = ws.next().await {
            if let Ok(v) = serde_json::from_str::<Value>(m.to_text().unwrap_or("")) {
                if ok(&v) {
                    return Some(v);
                }
                last = v;
            }
        }
        None
    })
    .await;
    match found {
        Ok(Some(v)) => v,
        _ => panic!("à espera de «{what}»; a última trama foi {last}"),
    }
}

async fn fetch(app: &TestApp, path: &str) -> (u16, String, String) {
    let r = app.http.get(app.url(path)).send().await.unwrap();
    let cache = r
        .headers()
        .get("cache-control")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    (r.status().as_u16(), cache, r.text().await.unwrap())
}

#[sqlx::test(migrations = "./migrations")]
async fn anyone_with_the_link_watches_even_while_the_other_destination_fails(db: sqlx::PgPool) {
    let (app, dir) = spawn(db).await;
    let host = app.new_org("alfa.ao").await;
    let page = new_page(&app, &host, "link").await;
    let watch = format!("/api/live/{}", page["slug"].as_str().unwrap());

    let (st, w) = app.get(&watch, None).await;
    assert_eq!((st, w["state"].as_str()), (200, Some("waiting")), "{w}");
    assert!(w["playlist_url"].is_null());

    let mut ws = go_live(
        &app,
        &host,
        json!([
            {"url": "rtmp://8.8.8.8/live", "chave": "k-123", "rotulo": "YouTube"},
            {"page_id": page["id"]},
        ]),
    )
    .await;
    let v = until(&mut ws, "a página no ar e o RTMP em erro", |v| {
        v["destinos"][0]["estado"] == "erro" && v["destinos"][1]["estado"] == "no-ar"
    })
    .await;
    assert_eq!(v["destinos"][1]["platform"], "page");

    // Sem conta: o estado, a playlist e o segmento, com cache partilhável.
    let (_, w) = app.get(&watch, None).await;
    assert_eq!(w["state"], "live", "{w}");
    for leaked in ["created_by", "org_id", "id"] {
        assert!(w[leaked].is_null(), "o espectador não vê «{leaked}»: {w}");
    }
    let playlist = w["playlist_url"].as_str().unwrap().to_string();
    let (st, cache, body) = fetch(&app, &playlist).await;
    assert_eq!((st, cache.as_str()), (200, "public, max-age=1"));
    assert!(body.starts_with("#EXTM3U"));
    let segment = playlist.replace("index.m3u8", "seg_0.ts");
    let (st, cache, body) = fetch(&app, &segment).await;
    assert_eq!(
        (st, cache.as_str(), body.as_str()),
        (200, "public, max-age=60", "segmento")
    );

    // Nada além da playlist e dos segmentos sai desta pasta.
    for bad in [
        "ffmpeg-falso.sh",
        "..%2F..%2Fffmpeg-falso.sh",
        "seg_0.ts.tmp",
    ] {
        let (st, ..) = fetch(&app, &playlist.replace("index.m3u8", bad)).await;
        assert_eq!(st, 404, "{bad}");
    }

    // A mesma página não leva duas emissões, e não se apaga no ar.
    let mut second = go_live(&app, &host, json!([{"page_id": page["id"]}])).await;
    let r = until(&mut second, "a recusa", |v| v["erro"].is_string()).await;
    assert!(r["erro"].as_str().unwrap().contains("já está no ar"), "{r}");
    let own = format!("{}/{}", pages(host.org()), page["id"].as_str().unwrap());
    let (st, e) = app.delete(&own, Some(&host.token)).await;
    assert_eq!(
        (st, e["code"].as_str()),
        (409, Some("live.page.on_air")),
        "{e}"
    );

    // Quem emite sai: a página diz que acabou.
    ws.close(None).await.unwrap();
    let mut state = Value::Null;
    for _ in 0..60 {
        state = app.get(&watch, None).await.1["state"].clone();
        if state == "ended" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(state, "ended");
    let (st, _) = app.delete(&own, Some(&host.token)).await;
    assert_eq!(st, 204);
    assert_eq!(app.get(&watch, None).await.0, 404);
    let _ = std::fs::remove_dir_all(dir);
}

#[sqlx::test(migrations = "./migrations")]
async fn an_organization_page_opens_only_to_members(db: sqlx::PgPool) {
    let (app, dir) = spawn(db).await;
    let host = app.new_org("alfa.ao").await;
    let member = app.add_member(&host, "ana", "member").await;
    let outsider = app.new_org("beta.ao").await;
    let page = new_page(&app, &host, "organization").await;
    let slug = page["slug"].as_str().unwrap();
    let watch = format!("/api/live/{slug}");
    let mut ws = go_live(&app, &host, json!([{"page_id": page["id"]}])).await;
    until(&mut ws, "no ar", |v| v["destinos"][0]["estado"] == "no-ar").await;

    let (st, e) = app.get(&watch, None).await;
    assert_eq!(
        (st, e["code"].as_str()),
        (401, Some("live.page.sign_in_required")),
        "{e}"
    );
    let (st, _) = app.get(&watch, Some(&outsider.token)).await;
    assert_eq!(st, 404, "a um estranho não se confirma que existe");

    let (st, w) = app.get(&watch, Some(&member.token)).await;
    assert_eq!(st, 200, "{w}");
    let signed = w["playlist_url"].as_str().unwrap().to_string();
    // O leitor não manda cabeçalhos: a assinatura no caminho chega.
    let (st, cache, _) = fetch(&app, &signed).await;
    assert_eq!((st, cache.as_str()), (200, "no-store"));
    // Sem assinatura, ou com ela estragada, nada.
    let access = signed.split('/').nth(5).unwrap();
    for bad in ["open", &access.replace('-', "-00"), "1-00"] {
        let (st, ..) = fetch(&app, &signed.replace(access, bad)).await;
        assert_eq!(st, 404, "{bad}");
    }

    // Abrir a página e voltar a fechá-la corta quem entrou pelo link aberto.
    let own = format!("{}/{}", pages(host.org()), page["id"].as_str().unwrap());
    let set = |v: &'static str| app.patch(&own, Some(&host.token), json!({"visibility": v}));
    assert_eq!(set("link").await.0, 200);
    let open = app.get(&watch, None).await.1["playlist_url"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(fetch(&app, &open).await.0, 200);
    assert_eq!(set("organization").await.0, 200);
    assert_eq!(fetch(&app, &open).await.0, 404);
    let _ = std::fs::remove_dir_all(dir);
}

#[sqlx::test(migrations = "./migrations")]
async fn pages_belong_to_one_organization_and_need_go_live(db: sqlx::PgPool) {
    let (app, dir) = spawn(db).await;
    let a = app.new_org("alfa.ao").await;
    let b = app.new_org("beta.ao").await;
    let member = app.add_member(&a, "ana", "member").await;
    let page = new_page(&app, &a, "link").await;
    let id = page["id"].as_str().unwrap();

    // Um membro sem a capacidade não cria nem vê a lista.
    let (st, e) = app.get(&pages(a.org()), Some(&member.token)).await;
    assert_eq!(st, 403, "{e}");
    // Outra organização: nem pelo caminho da dona, nem pelo seu.
    for org in [a.org(), b.org()] {
        let url = format!("{}/{id}", pages(org));
        let (st, _) = app.patch(&url, Some(&b.token), json!({"title": "x"})).await;
        assert_eq!(st, 404);
        assert_eq!(app.delete(&url, Some(&b.token)).await.0, 404);
    }
    let (_, l) = app.get(&pages(b.org()), Some(&b.token)).await;
    assert_eq!(l["items"].as_array().unwrap().len(), 0);

    // E não emite na página de outra organização, nem sem a capacidade.
    for (who, says) in [(&b, "não existe"), (&member, "broadcast.go_live")] {
        let mut ws = go_live(&app, who, json!([{"page_id": id}])).await;
        let r = until(&mut ws, "a recusa", |v| v["erro"].is_string()).await;
        assert!(r["erro"].as_str().unwrap().contains(says), "{r}");
    }
    let (_, w) = app
        .get(
            &format!("/api/live/{}", page["slug"].as_str().unwrap()),
            None,
        )
        .await;
    assert_eq!(w["state"], "waiting", "uma recusa não deixa a página presa");

    let (st, e) = app
        .post(&pages(a.org()), Some(&a.token), json!({"title": "  "}))
        .await;
    assert_eq!(
        (st, e["code"].as_str()),
        (400, Some("live.page.invalid_title")),
        "{e}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Um pod que morre a meio não deixa a página «ao vivo» nem a pasta no disco.
#[sqlx::test(migrations = "./migrations")]
async fn a_dead_pod_leaves_neither_a_live_page_nor_a_folder(db: sqlx::PgPool) {
    let (app, dir) = spawn(db).await;
    let a = app.new_org("alfa.ao").await;
    let page = new_page(&app, &a, "link").await;
    let run = uuid::Uuid::new_v4();
    sqlx::query(
        "UPDATE live_pages SET run_id = $2, started_at = now() - interval '2 hours',
                               last_seen_at = now() - interval '2 hours' WHERE id = $1::uuid",
    )
    .bind(page["id"].as_str().unwrap())
    .bind(run)
    .execute(&app.db)
    .await
    .unwrap();
    let watch = format!("/api/live/{}", page["slug"].as_str().unwrap());
    assert_eq!(app.get(&watch, None).await.1["state"], "ended");

    let live = app.state.config.recordings_dir.join("live");
    let old = live.join(run.to_string());
    let recent = live.join(uuid::Uuid::new_v4().to_string());
    let foreign = live.join("não-é-uma-emissão");
    for d in [&old, &recent, &foreign] {
        std::fs::create_dir_all(d).unwrap();
    }
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(7200);
    for d in [&old, &foreign] {
        std::fs::File::open(d)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
    }
    assert_eq!(
        delonix_server::live_pages_sweep_orphans(&app.state).await,
        1
    );
    assert!(!old.exists() && recent.exists() && foreign.exists());
    let _ = std::fs::remove_dir_all(dir);
}
