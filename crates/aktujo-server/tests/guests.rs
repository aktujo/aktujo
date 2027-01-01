// SPDX-License-Identifier: AGPL-3.0-or-later
//! Guest links at a server (`docs/rfc/0011-servers-and-accounts.md`, section 5): seen without an account, and nothing
//! else is.

mod common;

use axum::http::StatusCode;
use common::{Place, Running};
use kernoid_accounts::policies::PolicyScope;
use serde_json::{Value, json};

const FORM: &str = "application/x-www-form-urlencoded";

async fn page(running: &Running, method: &str, path: &str, password: &str) -> (StatusCode, String) {
    let body = if password.is_empty() { String::new() } else { format!("password={password}") };
    let (status, page) = running.send_bytes(method, path, "", FORM, body.into_bytes()).await;
    (status, String::from_utf8(page).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guest_opens_a_link_and_does_not_guess_its_password() {
    let Some(place) = Place::new().await else { return };
    let mut running = place.server().await;
    let tenant = running.organisation("Two", "two.example").await;
    running.account(tenant, "cleo@two.example", "Cleo").await;
    let cleo = running.sign_in("cleo@two.example").await;
    let api = "/aktujo/api/v1/spaces";
    let (_, space) = running.send("POST", api, &cleo, json!({"name": "Library"})).await;
    let documents = format!("{api}/{}/documents", space["id"].as_str().unwrap());
    let (_, added) = running
        .send_bytes("POST", &format!("{documents}?name=rules.txt"), &cleo, "text/plain", b"be quiet".into())
        .await;
    let added: Value = serde_json::from_slice(&added).unwrap();
    let links = format!("{documents}/{}/links", added["document"].as_str().unwrap());
    let make = async |password: Value| {
        let asked = json!({"exactly_this": false, "password": password, "download": true});
        let (status, link) = running.send("POST", &links, &cleo, asked).await;
        assert_eq!(status, StatusCode::OK, "{link}");
        link["path"].as_str().unwrap().to_owned()
    };
    let (open, closed) = (make(Value::Null).await, make(json!("sesame")).await);
    assert!(open.starts_with(&format!("/aktujo/links/{tenant}/g/")), "{open}");

    let (status, html) = page(&running, "GET", &open, "").await;
    assert!(status == StatusCode::OK && html.contains("rules.txt"), "{status} {html}");
    assert_eq!(page(&running, "GET", &format!("{open}/0/0"), "").await, (StatusCode::OK, "be quiet".into()));
    // Not at another organisation, not with another secret – and that is all there is without an account.
    let one = running.first().await;
    for wrong in [open.replace(&tenant.to_string(), &one.to_string()), format!("{open}00")] {
        assert_eq!(page(&running, "GET", &wrong, "").await.0, StatusCode::NOT_FOUND, "{wrong}");
    }
    assert_eq!(page(&running, "GET", &links, "").await.0, StatusCode::UNAUTHORIZED);

    assert_eq!(page(&running, "GET", &closed, "").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(page(&running, "POST", &closed, "sesame").await.0, StatusCode::OK);
    for _ in 0..aktujo_api::WRONG_PER_ADDRESS {
        assert_eq!(page(&running, "POST", &closed, "open").await.0, StatusCode::UNAUTHORIZED);
    }
    // Now the right one is not taken either, also after a restart; other links are as they were.
    assert_eq!(page(&running, "POST", &closed, "sesame").await.0, StatusCode::TOO_MANY_REQUESTS);
    running.server.stop().await.unwrap();
    running = place.start().await;
    assert_eq!(page(&running, "POST", &closed, "sesame").await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(page(&running, "GET", &open, "").await.0, StatusCode::OK);

    // Of an organisation that is deactivated nothing is shown.
    let identity = running.server.kernoid().unwrap().state().identity.clone();
    let instance = identity.tenant_instance(tenant).await.unwrap();
    let off = kernoid_accounts::TenantUpdate { active: Some(false), ..Default::default() };
    identity.update_tenant(instance, tenant, &off, "test").await.unwrap();
    assert_eq!(page(&running, "GET", &open, "").await.0, StatusCode::NOT_FOUND);
    running.server.stop().await.unwrap();
    place.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rules_of_the_administration_hold_for_guest_links() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let ada = running.sign_in("ada@one.example").await;
    let api = "/aktujo/api/v1/spaces";
    // A document with a link that is there before any rule, in a space.
    let linked = async |token: &str, name: &str| {
        let (_, space) = running.send("POST", api, token, json!({"name": name})).await;
        let space = space["id"].as_str().unwrap().to_owned();
        let documents = format!("{api}/{space}/documents");
        let (_, added) = running
            .send_bytes("POST", &format!("{documents}?name=rules.txt"), token, "text/plain", b"be quiet".into())
            .await;
        let added: Value = serde_json::from_slice(&added).unwrap();
        let links = format!("{documents}/{}/links", added["document"].as_str().unwrap());
        let (status, link) = running.send("POST", &links, token, json!({"download": true})).await;
        assert_eq!(status, StatusCode::OK, "{link}");
        (space, links, link["path"].as_str().unwrap().to_owned())
    };
    let (home, links, here) = linked(&ada, "Home").await;
    let (_, _, beside) = linked(&ada, "Work").await;
    let two = running.organisation("Two", "two.example").await;
    running.account(two, "cleo@two.example", "Cleo").await;
    let cleo = running.sign_in("cleo@two.example").await;
    let (_, _, elsewhere) = linked(&cleo, "Library").await;
    let open = async || {
        let mut open = Vec::new();
        for link in [&here, &beside, &elsewhere] {
            let (page_status, _) = page(&running, "GET", link, "").await;
            let (file_status, _) = page(&running, "GET", &format!("{link}/0/0"), "").await;
            assert_eq!(page_status, file_status, "{link}");
            open.push(page_status == StatusCode::OK);
        }
        open
    };
    assert_eq!(open().await, [true, true, true]);

    // Each set as an administrator does, over kernoid's own API.
    let rule = |at: &str| format!("/v1/tenant/policies/links.allowed{at}");
    let set = async |at: &str, value: bool| {
        let (status, answer) = running.send("PUT", &rule(at), &ada, json!({"value": value})).await;
        assert!(status.is_success(), "{status} {answer}");
    };
    let here_only = format!("?place=space:{home}");
    set(&here_only, false).await;
    assert_eq!(open().await, [false, true, true]);
    let (_, listed) = running.send("GET", &links, &ada, Value::Null).await;
    assert_eq!((&listed[0]["open"], &listed[0]["closed_by"]), (&json!(false), &json!("links.allowed")), "{listed}");
    let (status, refused) = running.send("POST", &links, &ada, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!((&refused["policy"], &refused["origin"]), (&json!("links.allowed"), &json!("place")), "{refused}");
    let (_, rules) = running.send("GET", &format!("{api}/{home}/link-rules"), &ada, Value::Null).await;
    assert_eq!(rules["allowed"], json!(false), "{rules}");
    assert_eq!(
        running.send("GET", &format!("{api}/{home}/link-rules"), &cleo, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );

    set("", false).await;
    assert_eq!(open().await, [false, false, true]);
    assert!(running.send("DELETE", &rule(""), &ada, Value::Null).await.0.is_success());
    assert!(running.send("DELETE", &rule(&here_only), &ada, Value::Null).await.0.is_success());
    assert_eq!(open().await, [true, true, true], "the links were closed, not removed");

    // The operator's, for everybody.
    let identity = running.server.kernoid().unwrap().state().identity.clone();
    let instance = PolicyScope::Instance(identity.tenant_instance(two).await.unwrap());
    identity.set_policy(instance, "links.allowed", Some(&json!(false)), "test").await.unwrap();
    assert_eq!(open().await, [false, false, false]);
    identity.set_policy(instance, "links.allowed", None, "test").await.unwrap();
    assert_eq!(open().await, [true, true, true]);

    // Rules that cannot be read are not rules that allow everything.
    place.execute("ALTER TABLE aktujo.policies RENAME TO policies_away").await;
    for path in [here.clone(), format!("{here}/0/0")] {
        assert_eq!(page(&running, "GET", &path, "").await.0, StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(running.send("POST", &links, &ada, json!({})).await.0, StatusCode::SERVICE_UNAVAILABLE);
    place.execute("ALTER TABLE aktujo.policies_away RENAME TO policies").await;
    assert_eq!(open().await, [true, true, true]);
    running.server.stop().await.unwrap();
    place.remove().await;
}
