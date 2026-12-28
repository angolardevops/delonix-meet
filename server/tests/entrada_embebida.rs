//! A entrada na sala embebida noutro produto (ADR-0033), contra Postgres real:
//! quem pode pedir um bilhete, o que ele abre, e tudo o que ele não abre.
mod common;

use chrono::{Duration, Utc};
use common::{jwt_claims, Account, TestApp};
use serde_json::{json, Value};

const ORIGEM: &str = "https://360.exemplo.ao";
const COM_ORIGEM: &[(&str, &str)] = &[("EMBED_ORIGINS", ORIGEM)];

async fn chave(app: &TestApp, dono: &Account, escopos: &[&str]) -> String {
    let (st, k) = app
        .post(
            &format!("/api/orgs/{}/api-keys", dono.org()),
            Some(&dono.token),
            json!({"name": "delonix 360", "scopes": escopos}),
        )
        .await;
    assert_eq!(st, 200, "{k}");
    k["key"].as_str().unwrap().to_string()
}

async fn reuniao(app: &TestApp, chave: &str, dono: &str, convidados: &[&str]) -> String {
    let inv: Vec<Value> = convidados.iter().map(|e| json!({"email": e})).collect();
    let (st, m) = app
        .post(
            "/api/v1/meetings",
            Some(chave),
            json!({"title": "Comité", "host_email": dono, "invitees": inv,
                   "starts_at": (Utc::now() + Duration::minutes(1)).to_rfc3339()}),
        )
        .await;
    assert_eq!(st, 200, "{m}");
    m["room_code"].as_str().unwrap().to_string()
}

async fn bilhete(app: &TestApp, chave: &str, sala: &str, email: &str) -> (u16, Value) {
    app.post(
        &format!("/api/v1/rooms/{sala}/entry-tickets"),
        Some(chave),
        json!({"email": email, "origin": ORIGEM}),
    )
    .await
}

async fn trocar(app: &TestApp, bilhete: &str, origem: &str) -> (u16, Value) {
    app.post(
        "/api/entry",
        None,
        json!({"ticket": bilhete, "origin": origem}),
    )
    .await
}

const ESCOPOS: &[&str] = &["org:read", "meetings:read", "meetings:write", "entry:issue"];

#[sqlx::test(migrations = "./migrations")]
async fn o_bilhete_abre_a_sala_uma_vez_e_mais_nada(db: sqlx::PgPool) {
    let app = TestApp::spawn_with(db, COM_ORIGEM).await;
    let dono = app.new_org("kianda.ao").await;
    let ana = app.add_member(&dono, "ana", "member").await;
    let k = chave(&app, &dono, ESCOPOS).await;
    let sala = reuniao(&app, &k, "admin@kianda.ao", &["ana@kianda.ao"]).await;
    let outra = reuniao(&app, &k, "admin@kianda.ao", &["ana@kianda.ao"]).await;

    let (st, b) = bilhete(&app, &k, &sala, "ana@kianda.ao").await;
    assert_eq!(st, 200, "{b}");
    let b = b["ticket"].as_str().unwrap().to_string();

    // De outra origem não serve — e não se gasta por alguém o tentar.
    assert_eq!(trocar(&app, &b, "https://mau.exemplo").await.0, 401);
    let (st, e) = trocar(&app, &b, ORIGEM).await;
    assert_eq!(st, 200, "{e}");
    assert_eq!(e["room"]["code"], sala.as_str());
    assert_eq!(e["user"]["id"], ana.user_id.as_str());
    assert_eq!(e["scheduled"], true);
    assert!(e["ice_servers"]["iceServers"].is_array(), "{e}");
    assert!(e.get("access_token").is_none(), "nunca uma sessão: {e}");
    // Uma vez.
    assert_eq!(trocar(&app, &b, ORIGEM).await.0, 401);

    let t = e["room_token"].as_str().unwrap();
    let c = jwt_claims(t);
    assert_eq!((&c["typ"], &c["embed"]), (&json!("room"), &json!(true)));
    // Convidada: entra directa, não é anfitriã nem admite.
    assert_eq!(c["lobby"], false, "{c}");
    assert!(c.get("owner").is_none() && c.get("adm").is_none(), "{c}");

    // As rotas da SUA sala.
    let msgs = |s: &str| format!("/api/rooms/{s}/messages");
    assert_eq!(app.get(&msgs(&sala), Some(t)).await.0, 200);
    let acta = json!({"minutes": "decidido", "transcript": "[10:00] Ana: decidido"});
    let path = format!("/api/rooms/{sala}/minutes");
    assert_eq!(app.put(&path, Some(t), acta.clone()).await.0, 204);
    // De outra sala, mesmo sendo convidada dela: não.
    assert_eq!(app.get(&msgs(&outra), Some(t)).await.0, 404);
    let path = format!("/api/rooms/{outra}/minutes");
    assert_eq!(app.put(&path, Some(t), acta).await.0, 404);
    // E nada da conta.
    for p in [
        "/api/users/me",
        "/api/meetings",
        "/api/recordings",
        "/api/users/me/sessions",
        "/api/ice-servers",
        "/api/orgs",
    ] {
        assert_eq!(app.get(p, Some(t)).await.0, 401, "{p}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn so_quem_pode_pede_bilhetes_e_so_para_a_sua_casa(db: sqlx::PgPool) {
    let app = TestApp::spawn_with(db, COM_ORIGEM).await;
    let dono = app.new_org("kianda.ao").await;
    let ana = app.add_member(&dono, "ana", "member").await;
    let k = chave(&app, &dono, ESCOPOS).await;
    let sala = reuniao(&app, &k, "admin@kianda.ao", &[]).await;

    // Uma chave sem o escopo — e a que se cria sem dizer escopos também não o tem.
    let sem = chave(&app, &dono, &["meetings:read", "meetings:write"]).await;
    let (st, e) = bilhete(&app, &sem, &sala, "ana@kianda.ao").await;
    assert_eq!(
        (st, &e["code"]),
        (403, &json!("api_key.scope_missing")),
        "{e}"
    );
    let (_, omissa) = app.api_key(&dono).await;
    assert_eq!(bilhete(&app, &omissa, &sala, "ana@kianda.ao").await.0, 403);

    // Uma origem que o operador não nomeou.
    let (st, _) = app
        .post(
            &format!("/api/v1/rooms/{sala}/entry-tickets"),
            Some(&k),
            json!({"email": "ana@kianda.ao", "origin": "https://mau.exemplo"}),
        )
        .await;
    assert_eq!(st, 403);

    // Outra organização: nem a sala dela, nem as pessoas dela.
    let rival = app.new_org("rival.ao").await;
    let kr = chave(&app, &rival, ESCOPOS).await;
    assert_eq!(bilhete(&app, &kr, &sala, "admin@rival.ao").await.0, 404);
    assert_eq!(bilhete(&app, &k, &sala, "admin@rival.ao").await.0, 409);

    // Colega não convidada: entra pela sala de espera, como pelo link.
    let (_, b) = bilhete(&app, &k, &sala, "ana@kianda.ao").await;
    let (_, e) = trocar(&app, b["ticket"].as_str().unwrap(), ORIGEM).await;
    assert_eq!(jwt_claims(e["room_token"].as_str().unwrap())["lobby"], true);

    // Arquivada depois de o bilhete sair: já não entra, nem leva outro.
    let (_, b) = bilhete(&app, &k, &sala, "ana@kianda.ao").await;
    app.archive_member(dono.org(), &ana.user_id).await;
    assert_eq!(
        trocar(&app, b["ticket"].as_str().unwrap(), ORIGEM).await.0,
        401
    );
    assert_eq!(bilhete(&app, &k, &sala, "ana@kianda.ao").await.0, 409);
}

#[sqlx::test(migrations = "./migrations")]
async fn um_bilhete_vencido_nao_serve_e_so_o_hash_se_guarda(db: sqlx::PgPool) {
    let app = TestApp::spawn_with(db, COM_ORIGEM).await;
    let dono = app.new_org("kianda.ao").await;
    let k = chave(&app, &dono, ESCOPOS).await;
    let sala = reuniao(&app, &k, "admin@kianda.ao", &[]).await;
    let (_, b) = bilhete(&app, &k, &sala, "admin@kianda.ao").await;
    let b = b["ticket"].as_str().unwrap();
    let guardado: String = sqlx::query_scalar("SELECT token_hash FROM entry_tickets")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_ne!(guardado, b);
    sqlx::query("UPDATE entry_tickets SET expires_at = now() - interval '1 second'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(trocar(&app, b, ORIGEM).await.0, 401);
}

/// Convidada só pelo endereço, a pessoa aparece na sala com o nome dela; e uma conta
/// que já tem nome próprio não o perde.
#[sqlx::test(migrations = "./migrations")]
async fn quem_foi_convidado_pelo_endereco_ganha_o_nome(db: sqlx::PgPool) {
    let app = TestApp::spawn_with(db, COM_ORIGEM).await;
    let dono = app.new_org("kianda.ao").await;
    let k = chave(&app, &dono, ESCOPOS).await;
    let sala = reuniao(&app, &k, "admin@kianda.ao", &["bruno@kianda.ao"]).await;
    let antes = app.get("/api/users/me", Some(&dono.token)).await.1["username"].clone();
    for (email, nome, fica) in [
        (
            "bruno@kianda.ao",
            "Bruno Comercial",
            json!("Bruno Comercial"),
        ),
        ("bruno@kianda.ao", "Outro Nome", json!("Bruno Comercial")),
        ("admin@kianda.ao", "Outro Nome", antes),
    ] {
        let (st, b) = app
            .post(
                &format!("/api/v1/rooms/{sala}/entry-tickets"),
                Some(&k),
                json!({"email": email, "name": nome, "origin": ORIGEM}),
            )
            .await;
        assert_eq!(st, 200, "{b}");
        let (_, e) = trocar(&app, b["ticket"].as_str().unwrap(), ORIGEM).await;
        assert_eq!(e["user"]["username"], fica, "{email}");
    }
}

/// Um token de sala vulgar continua a não abrir nenhuma rota `/api`.
#[sqlx::test(migrations = "./migrations")]
async fn um_token_de_sala_sem_bilhete_nao_abre_a_api(db: sqlx::PgPool) {
    let app = TestApp::spawn_with(db, COM_ORIGEM).await;
    let dono = app.new_org("kianda.ao").await;
    let sala = app.new_room(&dono, "Sala").await;
    let code = sala["code"].as_str().unwrap();
    let (st, j) = app
        .post(
            &format!("/api/rooms/{code}/join"),
            Some(&dono.token),
            json!({}),
        )
        .await;
    assert_eq!(st, 200, "{j}");
    let t = j["room_token"].as_str().unwrap();
    let path = format!("/api/rooms/{code}/messages");
    assert_eq!(app.get(&path, Some(t)).await.0, 401);
    assert_eq!(app.get(&path, Some(&dono.token)).await.0, 200);
}
