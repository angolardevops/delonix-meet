//! Envio de SMS de ponta a ponta: quem pode, a quem, por onde, e a entrega
//! pelo agente (ADR-0005). Fixa o comportamento que a migração não pode mudar.
mod common;

use common::{Account, TestApp};
use reqwest::Method;
use serde_json::{json, Value};

fn messages(org: &str) -> String {
    format!("/api/orgs/{org}/sms/messages")
}

/// Um gateway com um telefone capaz, escolhido para ponto de envio. Devolve o
/// token do agente.
async fn connect_phone(app: &TestApp, a: &Account) -> String {
    let base = format!("/api/orgs/{}/sms", a.org());
    let (st, gw) = app
        .post(
            &format!("{base}/gateways"),
            Some(&a.token),
            json!({"name": "Balcão"}),
        )
        .await;
    assert_eq!(st, 201, "{gw}");
    let agent = gw["token"].as_str().unwrap().to_string();
    let phone = json!({"device_key": "phone-1", "vendor_id": "04e8", "product_id": "6860",
        "manufacturer": "Samsung", "product": "A14", "serial": null, "kind": "android_adb",
        "transport": "at_serial", "port": null, "capable": true, "reason": null,
        "operator_name": "UNITEL", "signal_percent": 70});
    let (st, v) = app
        .put(
            "/api/integrations/sms-agent/v1/devices",
            Some(&agent),
            json!({"devices": [phone]}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    let (_, devices) = app.get(&format!("{base}/devices"), Some(&a.token)).await;
    let device = devices[0]["id"].as_str().unwrap();
    let (st, v) = app
        .put(
            &format!("{base}/route"),
            Some(&a.token),
            json!({"device_id": device}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    agent
}

async fn send(app: &TestApp, from: &Account, org: &str, key: &str, body: Value) -> (u16, Value) {
    let bearer = format!("Bearer {}", from.token);
    let mut headers = vec![("authorization", bearer.as_str())];
    if !key.is_empty() {
        headers.push(("idempotency-key", key));
    }
    let r = app
        .raw(Method::POST, &messages(org), &headers, Some(body))
        .await;
    (r.status, r.json())
}

fn says(v: &Value, what: &str) -> bool {
    v.to_string().contains(what)
}

#[sqlx::test(migrations = "./migrations")]
async fn who_may_send_what_to_whom(db: sqlx::PgPool) {
    let app = TestApp::spawn(db).await;
    let a = app.new_org("alfa.test").await;
    let b = app.new_org("beta.test").await;
    let carla = app.add_member(&a, "carla", "member").await;
    let org = a.org();
    let number = json!({"to": "923 000 111", "body": "ola"});
    let to_ana = json!({"user_id": a.user_id, "body": "ola"});

    // Sem telefone nem operadora: não há por onde, e diz porquê.
    let (st, v) = send(&app, &a, org, "", number.clone()).await;
    assert_eq!(st, 422, "{v}");
    assert!(
        says(&v, "sem rota") && says(&v, "failed_precondition"),
        "{v}"
    );
    connect_phone(&app, &a).await;

    // A forma do pedido.
    let both = json!({"to": "923000111", "user_id": carla.user_id, "body": "x"});
    let (st, v) = send(&app, &a, org, "", both).await;
    assert!(st == 400 && says(&v, "sms.target_ambiguous"), "{st} {v}");
    let (st, v) = send(&app, &a, org, "", json!({"body": "x"})).await;
    assert!(st == 400 && says(&v, "sms.target_missing"), "{st} {v}");
    let (st, _) = send(&app, &a, org, "", json!({"to": "923000111", "body": "  "})).await;
    assert_eq!(st, 422);
    let foreign = json!({"to": "+351912345678", "body": "x"});
    assert_eq!(send(&app, &a, org, "", foreign).await.0, 422);
    let odd = json!({"to": "923000111", "body": "x", "route": "pombo"});
    let (st, v) = send(&app, &a, org, "", odd).await;
    assert!(st == 400 && says(&v, "invalid_argument"), "{st} {v}");
    let long = "k".repeat(129);
    assert_eq!(send(&app, &a, org, &long, number.clone()).await.0, 400);

    // Um membro: nada, até a política abrir; e o número escrito nunca.
    for body in [number.clone(), to_ana.clone()] {
        let (st, v) = send(&app, &carla, org, "", body).await;
        assert!(st == 403 && says(&v, "permission_denied"), "{st} {v}");
    }
    let (st, _) = app
        .put(
            &format!("/api/orgs/{org}/sms/policy"),
            Some(&a.token),
            json!({"send_policy": "members"}),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(send(&app, &carla, org, "", number.clone()).await.0, 403);
    let (st, v) = send(&app, &carla, org, "", to_ana.clone()).await;
    assert!(st == 422 && says(&v, "sms.recipient_no_phone"), "{st} {v}");

    // Com número: aceite, mascarado, e assinado por quem o mandou.
    let phone = format!("/api/orgs/{org}/members/{}/phone", a.user_id);
    let (st, _) = app
        .put(&phone, Some(&a.token), json!({"phone": "923 000 222"}))
        .await;
    assert_eq!(st, 200);
    let (st, v) = send(&app, &carla, org, "", to_ana.clone()).await;
    assert_eq!(st, 202, "{v}");
    assert_eq!(v["to"], "+244*******22");
    assert_eq!(v["purpose"], "contact");
    assert_eq!(v["recipient_user_id"], a.user_id.as_str());
    assert_eq!(v["body"], "carla-alfa.test (Delonix Meet): ola");

    // Quem desligou não recebe.
    let (st, _) = app
        .put(
            "/api/users/me/sms-preferences",
            Some(&a.token),
            json!({"contact_opt_out": true}),
        )
        .await;
    assert_eq!(st, 200);
    let (st, v) = send(&app, &carla, org, "", to_ana).await;
    assert!(st == 409 && says(&v, "sms.recipient_opted_out"), "{st} {v}");

    // Outra organização: nem a minha gente, nem a minha org.
    assert_eq!(send(&app, &b, org, "", number).await.0, 404);
    let stranger = json!({"user_id": b.user_id, "body": "x"});
    assert_eq!(send(&app, &a, org, "", stranger).await.0, 404);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_message_is_queued_once_seen_by_its_people_and_delivered(db: sqlx::PgPool) {
    let app = TestApp::spawn(db.clone()).await;
    let a = app.new_org("alfa.test").await;
    let b = app.new_org("beta.test").await;
    let carla = app.add_member(&a, "carla", "member").await;
    let org = a.org();
    let agent = connect_phone(&app, &a).await;
    let other_agent = connect_phone(&app, &b).await;
    app.put(
        &format!("/api/orgs/{org}/sms/policy"),
        Some(&a.token),
        json!({"send_policy": "members"}),
    )
    .await;

    // A mesma chave devolve a mesma mensagem, mesmo com outro corpo.
    let number = json!({"to": "923 000 111", "body": "Olá, ação"});
    let (st, sent) = send(&app, &a, org, "k1", number).await;
    assert_eq!(st, 202, "{sent}");
    assert_eq!(sent["to"], "+244923000111");
    assert_eq!(sent["route"], "usb");
    assert_eq!(sent["status"], "queued");
    assert_eq!(sent["operator"], "unitel");
    assert_eq!(sent["encoding"], "ucs2");
    assert_eq!(sent["purpose"], "direct");
    let again = json!({"to": "923 000 999", "body": "outra"});
    let (st, same) = send(&app, &a, org, "k1", again).await;
    assert_eq!((st, &same["id"]), (202, &sent["id"]));
    // A chave de outra pessoa não dá a ler a mensagem dela.
    let contact = json!({"user_id": a.user_id, "body": "x"});
    let (st, v) = send(&app, &carla, org, "k1", contact).await;
    assert!(
        st == 409 && says(&v, "sms.idempotency_key_in_use"),
        "{st} {v}"
    );

    // Quem vê o quê.
    let one = format!("{}/{}", messages(org), sent["id"].as_str().unwrap());
    let (_, all) = app.get(&messages(org), Some(&a.token)).await;
    assert_eq!(all["items"].as_array().unwrap().len(), 1, "{all}");
    assert_eq!(all["next_page_token"], Value::Null);
    let (_, mine) = app.get(&messages(org), Some(&carla.token)).await;
    assert_eq!(mine["items"], json!([]));
    assert_eq!(app.get(&one, Some(&a.token)).await.0, 200);
    assert_eq!(app.get(&one, Some(&carla.token)).await.0, 404);
    assert_eq!(app.get(&one, Some(&b.token)).await.0, 404);
    let oversized = format!("{}?page_size=101", messages(org));
    assert_eq!(app.get(&oversized, Some(&a.token)).await.0, 400);

    // Só o agente desta organização a leva, e uma vez.
    let claim = "/api/integrations/sms-agent/v1/claim";
    let (_, none) = app.post(claim, Some(&other_agent), json!({})).await;
    assert_eq!(none["messages"], json!([]));
    let (st, taken) = app.post(claim, Some(&agent), json!({})).await;
    assert_eq!(st, 200, "{taken}");
    assert_eq!(taken["messages"][0]["id"], sent["id"]);
    assert_eq!(taken["messages"][0]["to"], "+244923000111");
    let pdu = &taken["messages"][0]["pdus"][0];
    assert!(pdu["hex"].is_string() && pdu["tpdu_len"].is_u64(), "{pdu}");
    let (_, none) = app.post(claim, Some(&agent), json!({})).await;
    assert_eq!(none["messages"], json!([]));

    // O resultado: só de quem a levou, e só uma vez.
    let result = format!(
        "/api/integrations/sms-agent/v1/messages/{}/result",
        sent["id"].as_str().unwrap()
    );
    let ok = json!({"ok": true, "provider_ref": "42"});
    assert_eq!(
        app.post(&result, Some(&other_agent), ok.clone()).await.0,
        404
    );
    assert_eq!(app.post(&result, Some(&agent), ok.clone()).await.0, 204);
    assert_eq!(app.post(&result, Some(&agent), ok).await.0, 404);
    let (_, done) = app.get(&one, Some(&a.token)).await;
    assert_eq!(done["status"], "sent");
    assert_eq!(done["provider_ref"], "42");
    assert!(done["sent_at"].is_string());

    // O número não entra na trilha.
    let trail: Vec<(String, String)> =
        sqlx::query_as("SELECT action, target FROM audit_logs WHERE action LIKE 'sms.%'")
            .fetch_all(&db)
            .await
            .unwrap();
    let queued: Vec<_> = trail.iter().filter(|(a, _)| a == "sms.queued").collect();
    assert_eq!(queued.len(), 1, "{trail:?}");
    assert_eq!(queued[0].1, sent["id"].as_str().unwrap());
    assert!(!format!("{trail:?}").contains("923000111"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_refused_message_does_not_spend_the_senders_quota(db: sqlx::PgPool) {
    let app = TestApp::spawn(db).await;
    let a = app.new_org("alfa.test").await;
    let org = a.org();
    let number = json!({"to": "923 000 111", "body": "ola"});
    for _ in 0..6 {
        assert_eq!(send(&app, &a, org, "", number.clone()).await.0, 422);
    }
    connect_phone(&app, &a).await;
    for n in 0..5 {
        let (st, v) = send(&app, &a, org, &format!("q{n}"), number.clone()).await;
        assert_eq!(st, 202, "{v}");
    }
    // Repetir uma chave não gasta; uma mensagem nova já não passa.
    assert_eq!(send(&app, &a, org, "q0", number.clone()).await.0, 202);
    let (st, v) = send(&app, &a, org, "", number).await;
    assert!(st == 429 && says(&v, "rate_limited"), "{st} {v}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_meeting_tells_its_guests_by_sms_or_says_why_not(db: sqlx::PgPool) {
    let app = TestApp::spawn(db.clone()).await;
    let a = app.new_org("alfa.test").await;
    let b = app.new_org("beta.test").await;
    let carla = app.add_member(&a, "carla", "member").await;
    let dino = app.add_member(&a, "dino", "member").await;
    let elsa = app.add_member(&a, "elsa", "member").await;
    let org = a.org();
    let starts = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let meeting = json!({"title": "Coordenação", "kind": "video", "starts_at": starts,
        "duration_min": 30, "sms_invite": true, "sms_reminder_min": 15,
        "invitee_ids": [carla.user_id, dino.user_id, elsa.user_id]});

    // Quem não pode enviar não agenda com SMS: nem a reunião fica.
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM meetings")
        .fetch_one(&db)
        .await
        .unwrap();
    let (st, v) = app
        .post("/api/meetings", Some(&carla.token), meeting.clone())
        .await;
    assert!(st == 403 && says(&v, "permission_denied"), "{st} {v}");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM meetings")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(before, after);

    // A Carla tem número; o Dino desligou; a Elsa não tem número.
    for (who, phone) in [(&carla, "923000111"), (&dino, "923000222")] {
        let path = format!("/api/orgs/{org}/members/{}/phone", who.user_id);
        let (st, v) = app
            .put(&path, Some(&a.token), json!({"phone": phone}))
            .await;
        assert_eq!(st, 200, "{v}");
    }
    let (st, _) = app
        .put(
            "/api/users/me/sms-preferences",
            Some(&dino.token),
            json!({"meeting_opt_out": true}),
        )
        .await;
    assert_eq!(st, 200);

    // Sem por onde sair, a reunião marca-se na mesma e diz porquê.
    let (st, v) = app
        .post("/api/meetings", Some(&a.token), meeting.clone())
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["sms"]["invite"]["queued"], 0);
    assert!(says(&v["sms"], "sms.no_route"), "{v}");

    connect_phone(&app, &a).await;
    let (st, v) = app.post("/api/meetings", Some(&a.token), meeting).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["sms"]["reminder_min"], 15);
    assert_eq!(v["sms"]["invite"]["queued"], 1);
    let reason = |who: &Account| {
        let skipped = v["sms"]["invite"]["skipped"].as_array().unwrap();
        let mine = skipped
            .iter()
            .find(|s| s["user_id"] == who.user_id.as_str());
        mine.map(|s| s["reason"].as_str().unwrap().to_string())
    };
    assert_eq!(reason(&dino).as_deref(), Some("sms.recipient_opted_out"));
    assert_eq!(reason(&elsa).as_deref(), Some("sms.recipient_no_phone"));
    assert_eq!(reason(&carla), None);

    let (_, all) = app.get(&messages(org), Some(&a.token)).await;
    let sent = &all["items"][0];
    assert_eq!(all["items"].as_array().unwrap().len(), 1, "{all}");
    assert_eq!(sent["purpose"], "meeting_invite");
    assert_eq!(sent["to"], "+244923000111");
    assert_eq!(sent["meeting_id"], v["id"]);
    assert!(says(&sent["body"], "convite para") && says(&sent["body"], "Coordenacao"));

    // Um convidado de outra organização nunca recebe por esta.
    let (_, other) = app.get(&messages(b.org()), Some(&b.token)).await;
    assert_eq!(other["items"], json!([]));
}
