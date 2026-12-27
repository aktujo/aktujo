// SPDX-License-Identifier: AGPL-3.0-or-later
//! The API of a server (`docs/rfc/0011-servers-and-accounts.md`, section 4): it answers whoever is signed in, with what
//! they may see and do.

mod common;

use aktujo_server::Program;
use axum::http::StatusCode;
use common::Place;
use kernoid_accounts::role::{Principal, Role};
use serde_json::{Value, json};

const API: &str = "/aktujo/api/v1";

#[tokio::test(flavor = "multi_thread")]
async fn two_accounts_in_one_space() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let first = running.first().await;
    running.account(first, "bob@one.example", "Bob").await;
    let two = running.organisation("Two", "two.example").await;
    running.account(two, "cleo@two.example", "Cleo").await;
    let ada = running.sign_in("ada@one.example").await;
    let bob = running.sign_in("bob@one.example").await;
    let cleo = running.sign_in("cleo@two.example").await;
    let ask = async |method: &str, path: &str, token: &str, body: Value| {
        running.send(method, &format!("{API}{path}"), token, body).await
    };

    // Nobody without a session, with none that is one, or with someone else's.
    for token in ["", "nonsense"] {
        assert_eq!(ask("GET", "/spaces", token, Value::Null).await.0, StatusCode::UNAUTHORIZED);
        let upload = format!("{API}/spaces/x/documents?name=a.txt");
        let (status, _) = running.send_bytes("POST", &upload, token, "text/plain", b"a".to_vec()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (_, status) = ask("GET", "/status", &ada, Value::Null).await;
    assert_eq!(status["account"], json!({"managed_at": "/app/", "name": "Ada", "address": "ada@one.example"}));
    assert_eq!(
        ask("GET", "/status", &bob, Value::Null).await.1["may_found"],
        true,
        "everyone, unless a program says no"
    );

    let (status, library) = ask("POST", "/spaces", &ada, json!({"name": "Library"})).await;
    assert_eq!(status, StatusCode::CREATED, "{library}");
    let space = format!("/spaces/{}", library["id"].as_str().unwrap());
    let add = async |name: &str, token: &str, more: &str, bytes: &[u8]| {
        let path = format!("{API}{space}/documents?name={name}{more}");
        let (status, answer) = running.send_bytes("POST", &path, token, "text/plain", bytes.to_vec()).await;
        (status, serde_json::from_slice::<Value>(&answer).unwrap_or_default())
    };
    let (status, notes) = add("notes.txt", &ada, "&owner=space", b"what we know").await;
    assert_eq!(status, StatusCode::CREATED, "{notes}");
    assert_eq!(add("diary.txt", &ada, "&private=true", b"what I think").await.0, StatusCode::CREATED);

    // Before Bob is added, there is no such space for him; Cleo's organisation has none at all.
    for token in [&bob, &cleo] {
        assert_eq!(ask("GET", "/spaces", token, Value::Null).await.1, json!([]));
        assert_eq!(ask("GET", &format!("{space}/members"), token, Value::Null).await.0, StatusCode::NOT_FOUND);
        assert_eq!(add("a.txt", token, "", b"a").await.0, StatusCode::NOT_FOUND);
    }
    let accounts = format!("{space}/accounts");
    let someone = |address: &str, role: &str| json!({"address": address, "role": role});
    for unknown in ["nobody@one.example", "cleo@two.example", "nonsense"] {
        let (status, answer) = ask("POST", &accounts, &ada, someone(unknown, "user")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{unknown}: {answer}");
    }
    assert_eq!(ask("POST", &accounts, &ada, someone("bob@one.example", "king")).await.0, StatusCode::NOT_FOUND);
    let (status, added) = ask("POST", &accounts, &ada, someone("bob@one.example", "guest")).await;
    assert_eq!(status, StatusCode::CREATED, "{added}");
    let person = added["person"].as_str().unwrap();
    assert_eq!(ask("POST", &accounts, &ada, someone("bob@one.example", "user")).await.0, StatusCode::CONFLICT);

    // As a guest Bob reads what is shown to all, and changes nothing.
    let found = async |token: &str| {
        let (status, found) = ask("POST", "/search", token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        let mut titles: Vec<_> =
            found.as_array().unwrap().iter().map(|d| d["title"].as_str().unwrap().to_owned()).collect();
        titles.sort();
        titles
    };
    assert_eq!(found(&ada).await, ["diary", "notes"]);
    assert_eq!(found(&bob).await, ["notes"]);
    let document = format!("{space}/documents/{}", notes["document"].as_str().unwrap());
    let file = format!("{API}{document}/versions/1/file");
    assert_eq!(running.send_bytes("GET", &file, &bob, "", vec![]).await, (StatusCode::OK, b"what we know".to_vec()));
    let title = json!({"title": "Mine"});
    assert_eq!(ask("PUT", &format!("{document}/title"), &bob, title.clone()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ask("POST", &accounts, &bob, someone("ada@one.example", "user")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(add("a.txt", &bob, "", b"a").await.0, StatusCode::FORBIDDEN);

    // With another role he does; what he exports is what he sees.
    let role = format!("{space}/members/{person}/role");
    assert!(ask("PUT", &role, &ada, json!({"role": "user"})).await.0.is_success());
    let (status, changed) = ask("PUT", &format!("{document}/title"), &bob, title).await;
    assert_eq!((status, &changed["title"]), (StatusCode::OK, &json!("Mine")));
    let (status, zip) = running.send_bytes("GET", &format!("{API}{space}/export"), &bob, "", vec![]).await;
    assert_eq!(status, StatusCode::OK);
    let holds = |text: &str| zip.windows(text.len()).any(|bytes| bytes == text.as_bytes());
    assert!(holds("notes.txt") && !holds("diary.txt"));
    let (_, members) = ask("GET", &format!("{space}/members"), &bob, Value::Null).await;
    let you: Vec<_> = members.as_array().unwrap().iter().filter(|m| m["you"] == true).collect();
    assert_eq!((you.len(), &you[0]["name"]), (1, &json!("Bob")));

    // Bob goes; the space is not there for him any more, and he can come back.
    let member = format!("{space}/members/{person}");
    assert_eq!(ask("DELETE", &member, &bob, Value::Null).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ask("DELETE", &member, &ada, Value::Null).await.0, StatusCode::NO_CONTENT);
    assert_eq!(ask("GET", "/spaces", &bob, Value::Null).await.1, json!([]));
    assert_eq!(ask("POST", &accounts, &ada, someone("bob@one.example", "user")).await.0, StatusCode::CREATED);

    // What is about a device is not there, and kernoid's own API is where it always is.
    for (method, path) in [
        ("GET", "/watches".to_owned()),
        ("POST", "/sources".into()),
        ("POST", "/join".into()),
        ("PUT", "/device".into()),
        ("PUT", format!("{space}/name")),
        ("POST", format!("{space}/invitations")),
        ("POST", format!("{space}/sync/start")),
    ] {
        let (status, _) = ask(method, &path, &ada, json!({})).await;
        assert!([StatusCode::NOT_FOUND, StatusCode::METHOD_NOT_ALLOWED].contains(&status), "{method} {path}: {status}");
    }
    running.server.stop().await.unwrap();
    place.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn large_files_and_too_large_ones() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let ada = running.sign_in("ada@one.example").await;
    let (_, space) = running.send("POST", &format!("{API}/spaces"), &ada, json!({"name": "Library"})).await;
    let path = format!("{API}/spaces/{}/documents?name=film.bin", space["id"].as_str().unwrap());
    let film: Vec<u8> = (0..5_000_000u32).map(|n| (n % 251) as u8).collect();
    let (status, answer) = running.send_bytes("POST", &path, &ada, "application/octet-stream", film.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&answer));
    let document: Value = serde_json::from_slice(&answer).unwrap();
    let file = path.replace("?name=film.bin", &format!("/{}/versions/1/file", document["document"].as_str().unwrap()));
    assert!(running.send_bytes("GET", &file, &ada, "", vec![]).await.1 == film);
    // Refused by what it says it has, before it is read.
    let huge = vec![0; aktujo_api::UPLOAD_MAX + 1];
    let (status, _) = running.send_bytes("POST", &path, &ada, "application/octet-stream", huge).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    running.server.stop().await.unwrap();
    place.remove().await;
}

/// Every operation a server answers. A new one of the API is not at a server by chance: whoever adds one says here
/// that it is right for many people, each with rights of their own.
#[test]
fn what_a_server_answers() {
    let description = serde_json::to_value(aktujo_server::description()).unwrap();
    let mut operations = Vec::new();
    for (path, methods) in description["paths"].as_object().unwrap() {
        for method in methods.as_object().unwrap().keys().filter(|key| key.len() <= 6) {
            operations.push(format!("{method} {path}\n"));
        }
    }
    operations.sort();
    let known = include_str!("operations.txt");
    assert_eq!(operations.concat(), known);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_web_app_is_there_before_anyone_signs_in() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let (status, _) = running.send("GET", "/aktujo", "", Value::Null).await;
    assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
    for path in ["/aktujo/", "/aktujo/spaces/x"] {
        let (status, page) = running.send_bytes("GET", path, "", "text/html", vec![]).await;
        assert!(status == StatusCode::OK && page.starts_with(b"<!doctype html>"), "{path}: {status}");
    }
    let (status, answer) = running.send("GET", "/aktujo/api/v2/nothing", "", Value::Null).await;
    assert!(status == StatusCode::NOT_FOUND && answer["error"].is_string(), "{status} {answer}");
    running.server.stop().await.unwrap();
    place.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn administrators_found_spaces_where_people_do_not() {
    let Some(place) = Place::new().await else { return };
    let running = place.server_with(Program::new().without_own_spaces()).await;
    let first = running.first().await;
    let bob_id = running.account(first, "bob@one.example", "Bob").await;
    let two = running.organisation("Two", "two.example").await;
    running.account(two, "cleo@two.example", "Cleo").await;
    let ada = running.sign_in("ada@one.example").await;
    let bob = running.sign_in("bob@one.example").await;
    let cleo = running.sign_in("cleo@two.example").await;
    let ask = async |method: &str, path: &str, token: &str, body: Value| {
        running.send(method, &format!("{API}{path}"), token, body).await
    };
    let may = async |token: &str| ask("GET", "/status", token, Value::Null).await.1["may_found"].clone();
    let found = async |token: &str| ask("POST", "/spaces", token, json!({"name": "Library"})).await;

    assert_eq!(may(&ada).await, true);
    let (status, library) = found(&ada).await;
    assert_eq!(status, StatusCode::CREATED, "{library}");
    for token in [&bob, &cleo] {
        assert_eq!(may(token).await, false);
        let (status, refused) = found(token).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        assert!(refused["error"].as_str().unwrap().contains("ask an administrator"), "{refused}");
        assert_eq!(ask("GET", "/spaces", token, Value::Null).await.1, json!([]));
    }
    // An admin of a space, with every right in it, founds no other.
    let accounts = format!("/spaces/{}/accounts", library["id"].as_str().unwrap());
    let as_admin = json!({"address": "bob@one.example", "role": "admin"});
    assert_eq!(ask("POST", &accounts, &ada, as_admin).await.0, StatusCode::CREATED);
    assert_eq!(found(&bob).await.0, StatusCode::FORBIDDEN);

    // Only who administers the organisation counts, and as of now: not who manages its accounts, nor who did once.
    let identity = &running.server.kernoid().unwrap().state().identity;
    let bob_is = Principal::Account(bob_id);
    let manager = Role::parse("user_manager").unwrap();
    identity.grant_role(first, bob_is, &manager, "test").await.unwrap();
    assert_eq!(found(&bob).await.0, StatusCode::FORBIDDEN);
    identity.grant_role(first, bob_is, &Role::tenant_admin(), "test").await.unwrap();
    assert_eq!((may(&bob).await, found(&bob).await.0), (json!(true), StatusCode::CREATED));
    identity.revoke_role(first, bob_is, &Role::tenant_admin(), "test").await.unwrap();
    assert_eq!((may(&bob).await, found(&bob).await.0), (json!(false), StatusCode::FORBIDDEN));
    assert_eq!(ask("GET", "/spaces", &bob, Value::Null).await.1.as_array().unwrap().len(), 2, "those he is in stay");
    running.server.stop().await.unwrap();
    place.remove().await;
}
