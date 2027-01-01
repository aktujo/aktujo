// SPDX-License-Identifier: AGPL-3.0-or-later
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;

fn server() -> Router {
    router(Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap())), Background::default())
}

async fn send(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}

fn request(method: &str, uri: &str) -> axum::http::request::Builder {
    Request::builder().method(method).uri(uri).header(header::HOST, "127.0.0.1:8071")
}

async fn call(router: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = request(method, uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map(|b| Body::from(b.to_string())).unwrap_or_default())
        .unwrap();
    let (status, _, bytes) = send(router, request).await;
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn upload(router: &Router, uri: &str, bytes: &'static [u8]) -> (StatusCode, Value) {
    let request = request("POST", uri).header(header::CONTENT_TYPE, "application/pdf").body(Body::from(bytes)).unwrap();
    let (status, _, bytes) = send(router, request).await;
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn the_archive_through_the_api() {
    let router = server();
    assert_eq!(call(&router, "GET", "/api/v1/spaces", None).await.1, json!([]));
    let (status, space) = call(&router, "POST", "/api/v1/spaces", Some(json!({"name": " Home "}))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(space["name"], "Home");
    let space = space["id"].as_str().unwrap().to_owned();
    let (status, _) = call(&router, "POST", "/api/v1/spaces", Some(json!({"name": ""}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let documents = format!("/api/v1/spaces/{space}/documents");
    let (status, added) = upload(&router, &format!("{documents}?name=Mietvertrag%202026.pdf"), b"%PDF-1.7 lease").await;
    assert_eq!((status, &added["new"]), (StatusCode::CREATED, &json!(true)));
    let (status, again) = upload(&router, &format!("{documents}?name=copy.pdf"), b"%PDF-1.7 lease").await;
    assert_eq!((status, &again["document"]), (StatusCode::OK, &added["document"]));
    let document = format!("{documents}/{}", added["document"].as_str().unwrap());

    let (status, view) = call(&router, "GET", &document, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["title"], "Mietvertrag 2026");
    assert_eq!(view["reading"], "waiting");
    assert_eq!(view["versions"][0]["media_type"], "application/pdf");

    // A space has no kinds until someone defines or imports them.
    let kinds = format!("/api/v1/spaces/{space}/kinds");
    assert_eq!(call(&router, "GET", &kinds, None).await.1, json!([]));
    assert_eq!(
        call(&router, "PUT", &format!("{document}/kind"), Some(json!({"kind": "contract"}))).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, kind) = call(&router, "POST", &kinds, Some(json!({"name": "Contract"}))).await;
    assert_eq!((status, &kind), (StatusCode::OK, &json!({"id": "contract", "name": "Contract", "fields": []})));
    let contract = json!({"id": "contract", "name": "Contract", "names": {"de": "Vertrag"},
        "fields": [{"key": "deposit", "name": "Deposit", "type": "money",
            "find": [{"way": "label", "labels": ["kaution"]}]}],
        "words": [{"word": "mietvertrag", "weight": 6}]});
    let (status, kind) = call(&router, "PUT", &format!("{kinds}/contract"), Some(contract.clone())).await;
    assert_eq!((status, &kind), (StatusCode::OK, &contract));
    let mut renamed = contract.clone();
    renamed["id"] = json!("lease");
    let refused = call(&router, "PUT", &format!("{kinds}/contract"), Some(renamed)).await.0;
    assert_eq!(refused, StatusCode::UNPROCESSABLE_ENTITY);
    let bad = json!({"id": "contract", "name": "", "fields": []});
    assert_eq!(call(&router, "PUT", &format!("{kinds}/contract"), Some(bad)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let template = json!({"name": "Books", "kinds": [{"id": "book", "name": "Book",
        "fields": [{"key": "isbn", "name": "ISBN", "type": "text", "code": true}]}]});
    let (status, imported) =
        call(&router, "POST", &format!("/api/v1/spaces/{space}/kind-import"), Some(template)).await;
    assert_eq!((status, imported), (StatusCode::OK, json!({"changed": 1})));
    assert_eq!(call(&router, "GET", &kinds, None).await.1.as_array().unwrap().len(), 2);
    assert_eq!(call(&router, "DELETE", &format!("{kinds}/book"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&router, "GET", &kinds, None).await.1, json!([contract]));

    call(&router, "PUT", &format!("{document}/kind"), Some(json!({"kind": "contract"}))).await;
    let deposit = json!({"value": {"type": "money", "value": {"amount": "1500.00", "currency": "EUR"}}});
    let (status, view) = call(&router, "PUT", &format!("{document}/fields/deposit"), Some(deposit)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["kind"], "contract");
    assert_eq!(view["fields"][0]["confirmed"]["value"]["amount"], "1500.00");
    let bad = json!({"value": {"type": "date", "value": "2026-02-30"}});
    assert_eq!(
        call(&router, "PUT", &format!("{document}/fields/deposit"), Some(bad)).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let folders = format!("/api/v1/spaces/{space}/folders");
    let (status, flat) = call(&router, "POST", &folders, Some(json!({"name": "Wohnung"}))).await;
    assert_eq!((status, &flat["owner"]), (StatusCode::OK, &json!("space")));
    let flat = flat["id"].as_str().unwrap().to_owned();
    call(&router, "POST", &format!("{document}/folders"), Some(json!({"folder": flat}))).await;
    let (_, view) = call(&router, "PUT", &format!("{document}/title"), Some(json!({"title": "Lease"}))).await;
    assert_eq!((&view["title"], &view["folders"][0]["name"]), (&json!("Lease"), &json!("Wohnung")));
    assert_eq!(view["owner"].as_str().map(|o| o != "space"), Some(true), "the adder's, as a new space offers");

    let (_, found) = call(&router, "POST", "/api/v1/search", Some(json!({"words": "lea"}))).await;
    assert_eq!(found[0]["title"], "Lease");
    assert_eq!(found[0]["excerpt"][0], json!({"text": "Lease", "hit": true}));
    let (_, found) =
        call(&router, "POST", "/api/v1/search", Some(json!({"folders": [flat], "kind": "contract"}))).await;
    assert_eq!(found.as_array().unwrap().len(), 1);
    let (_, listed) = call(&router, "GET", &folders, None).await;
    assert_eq!((&listed[0]["name"], listed[0]["documents"].as_array().unwrap().len()), (&json!("Wohnung"), 1));

    // Roles, a lock and a guest link.
    let (_, roles) = call(&router, "GET", &format!("/api/v1/spaces/{space}/roles"), None).await;
    assert!(roles["mine"].as_array().unwrap().contains(&json!("lock")), "{roles}");
    let (status, view) = call(&router, "POST", &format!("{document}/locks"), Some(json!({"reason": "Signed"}))).await;
    assert_eq!((status, &view["locked"]), (StatusCode::OK, &json!(true)));
    let revision = view["locks"][0]["revision"].as_str().unwrap().to_owned();
    let (_, kept) = call(&router, "GET", &format!("{document}/revisions/{revision}"), None).await;
    assert_eq!(kept["title"], "Lease");
    assert_eq!(call(&router, "POST", &format!("{document}/trash"), None).await.0, StatusCode::FORBIDDEN);
    let lock = view["locks"][0]["id"].as_str().unwrap().to_owned();
    call(&router, "DELETE", &format!("{document}/locks/{lock}"), None).await;
    let (status, link) = call(&router, "POST", &format!("{document}/links"), Some(json!({"download": true}))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(link["path"].as_str().unwrap().starts_with("/g/"));
    assert_eq!(call(&router, "GET", &format!("{document}/links"), None).await.1.as_array().unwrap().len(), 1);

    let (status, view) =
        upload(&router, &format!("{document}/versions?name=signed.pdf"), b"%PDF-1.7 lease, signed").await;
    assert_eq!((status, view["versions"].as_array().unwrap().len()), (StatusCode::OK, 2));
    let (status, headers, bytes) =
        send(&router, request("GET", &format!("{document}/versions/1/file")).body(Body::empty()).unwrap()).await;
    assert_eq!((status, bytes.as_slice()), (StatusCode::OK, &b"%PDF-1.7 lease"[..]));
    assert_eq!(headers[header::CONTENT_TYPE], "application/pdf");
    assert_eq!(headers[header::CONTENT_DISPOSITION], "inline; filename*=UTF-8''Mietvertrag%202026.pdf");
    assert_eq!(call(&router, "GET", &format!("{document}/versions/3/file"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&router, "GET", &format!("{document}/text"), None).await.0, StatusCode::NOT_FOUND);

    let (status, view) = call(&router, "POST", &format!("{document}/read"), None).await;
    assert_eq!((status, &view["reading"]), (StatusCode::OK, &json!("waiting")));

    // A part cut out of it that nobody has to read, until somebody asks.
    let (status, part) = upload(&router, &format!("{documents}?name=part.pdf&read=false"), b"%PDF-1.7 part").await;
    assert_eq!(status, StatusCode::CREATED);
    let part = format!("{documents}/{}", part["document"].as_str().unwrap());
    assert_eq!(call(&router, "GET", &part, None).await.1["reading"], "skipped");
    assert_eq!(call(&router, "POST", &format!("{part}/read"), None).await.1["reading"], "waiting");
    call(&router, "POST", &format!("{part}/trash"), None).await;
    call(&router, "DELETE", &part, None).await;

    let (_, view) = call(&router, "POST", &format!("{document}/trash"), None).await;
    assert_eq!(view["trashed"], true);
    assert_eq!(call(&router, "POST", "/api/v1/search", Some(json!({}))).await.1, json!([]));
    let (_, found) = call(&router, "POST", "/api/v1/search", Some(json!({"bin": "inside"}))).await;
    assert_eq!(found[0]["trashed"], true);
    call(&router, "POST", &format!("{document}/restore"), None).await;
    assert_eq!(call(&router, "GET", "/api/v1/spaces", None).await.1[0]["documents"], 1);

    assert_eq!(call(&router, "GET", "/api/v1/spaces/nothing/folders", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&router, "GET", "/api/v1/nothing", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&router, "GET", "/api/v1/status", None).await.1["ocr"], false);
}

#[tokio::test]
async fn some_bytes_of_a_file() {
    let router = server();
    let (_, space) = call(&router, "POST", "/api/v1/spaces", Some(json!({"name": "Home"}))).await;
    let documents = format!("/api/v1/spaces/{}/documents", space["id"].as_str().unwrap());
    let (_, added) = upload(&router, &format!("{documents}?name=lease.pdf"), b"0123456789").await;
    let file = format!("{documents}/{}/versions/1/file", added["document"].as_str().unwrap());
    let ask = async |given: &[(header::HeaderName, &str)]| {
        let request = given.iter().fold(request("GET", &file), |request, (name, value)| request.header(name, *value));
        send(&router, request.body(Body::empty()).unwrap()).await
    };
    let (status, headers, bytes) = ask(&[]).await;
    assert_eq!((status, bytes.as_slice()), (StatusCode::OK, &b"0123456789"[..]));
    assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
    assert!(!headers.contains_key(header::CONTENT_RANGE));
    let tag = headers[header::ETAG].to_str().unwrap().to_owned();

    let (status, headers, bytes) = ask(&[(header::RANGE, "bytes=2-4")]).await;
    assert_eq!((status, bytes.as_slice()), (StatusCode::PARTIAL_CONTENT, &b"234"[..]));
    assert_eq!(headers[header::CONTENT_RANGE], "bytes 2-4/10");
    assert_eq!(headers[header::ETAG], tag.as_str());
    assert_eq!(headers[header::CONTENT_TYPE], "application/pdf");
    assert_eq!(ask(&[(header::RANGE, "bytes=-3")]).await.2, b"789");
    let (status, headers, bytes) = ask(&[(header::RANGE, "bytes=10-")]).await;
    assert_eq!((status, bytes.len()), (StatusCode::RANGE_NOT_SATISFIABLE, 0));
    assert_eq!(headers[header::CONTENT_RANGE], "bytes */10");

    // Of the file as it was known; of another one, all of it. And several ranges are not taken.
    let of = async |known: &str| ask(&[(header::RANGE, "bytes=2-4"), (header::IF_RANGE, known)]).await.0;
    assert_eq!((of(&tag).await, of("\"other\"").await), (StatusCode::PARTIAL_CONTENT, StatusCode::OK));
    assert_eq!(ask(&[(header::RANGE, "bytes=0-1,4-5")]).await.0, StatusCode::OK);
    assert_eq!(ask(&[(header::RANGE, "bytes=0-1"), (header::RANGE, "bytes=4-5")]).await.0, StatusCode::OK);
}

#[tokio::test]
async fn many_changes_in_one_request() {
    let router = server();
    let (_, space) = call(&router, "POST", "/api/v1/spaces", Some(json!({"name": "Home"}))).await;
    let space = format!("/api/v1/spaces/{}", space["id"].as_str().unwrap());
    let mut ids = Vec::new();
    for name in ["a", "b", "c"] {
        let (status, added) = upload(&router, &format!("{space}/documents?name={name}.txt"), name.as_bytes()).await;
        assert!(status.is_success(), "{added}");
        ids.push(added["document"].as_str().unwrap_or_else(|| panic!("{added}")).to_owned());
    }
    let (_, folder) = call(&router, "POST", &format!("{space}/folders"), Some(json!({"name": "Band"}))).await;
    let changes = format!("{space}/changes");
    let make = |changes: Value| Some(json!({ "changes": changes }));
    let (status, changed) = call(
        &router,
        "POST",
        &changes,
        make(json!([
            {"documents": ids, "change": {"type": "owner", "value": "space"}},
            {"documents": ids, "change": {"type": "audience", "value": {"grants": [{"to": "space"}]}}},
            {"documents": ids[..2], "change": {"type": "file", "value": folder["id"]}},
            {"documents": [ids[0]], "change": {"type": "title", "value": "Flute"}},
            {"documents": [ids[0]], "change": {"type": "field", "value": {"key": "copies", "value": {"type": "number", "value": "3"}}}},
            {"documents": [ids[2]], "change": {"type": "trash"}}
        ])),
    )
    .await;
    assert_eq!((status, changed["documents"].as_array().map(Vec::len)), (StatusCode::OK, Some(3)), "{changed}");
    let (_, first) = call(&router, "GET", &format!("{space}/documents/{}", ids[0]), None).await;
    assert_eq!((&first["title"], &first["owner"]), (&json!("Flute"), &json!("space")));
    assert_eq!((&first["folders"][0]["name"], &first["fields"][0]["key"]), (&json!("Band"), &json!("copies")));
    assert_eq!(first["audience"]["grants"].as_array().unwrap().len(), 1);
    let again = make(json!([{"documents": ids, "change": {"type": "owner", "value": "space"}}]));
    assert_eq!(call(&router, "POST", &changes, again).await.1, json!({"documents": []}));

    // One is refused: none is made, and the answer names it.
    let refused = make(json!([{"documents": ids[..2], "change": {"type": "title", "value": "Oboe"}},
        {"documents": [ids[1]], "change": {"type": "kind", "value": "nothing"}}]));
    let (status, problem) = call(&router, "POST", &changes, refused).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(problem["error"].as_str().unwrap().contains(&ids[1]), "{problem}");
    let (_, first) = call(&router, "GET", &format!("{space}/documents/{}", ids[0]), None).await;
    assert_eq!(first["title"], "Flute");
    let many = vec![ids[0].clone(); CHANGES_MAX + 1];
    let many = make(json!([{"documents": many, "change": {"type": "trash"}}]));
    assert_eq!(call(&router, "POST", &changes, many).await.0, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn other_hosts_and_other_sites_are_refused() {
    let router = server();
    let rebound = Request::get("/api/v1/spaces").header(header::HOST, "evil.example:8071").body(Body::empty()).unwrap();
    assert_eq!(send(&router, rebound).await.0, StatusCode::MISDIRECTED_REQUEST);
    for host in ["localhost:8071", "[::1]:8071", "127.0.0.1"] {
        let local = Request::get("/api/v1/spaces").header(header::HOST, host).body(Body::empty()).unwrap();
        assert_eq!(send(&router, local).await.0, StatusCode::OK, "{host}");
    }
    let foreign = request("POST", "/api/v1/spaces")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "https://evil.example")
        .body(Body::from(r#"{"name":"x"}"#))
        .unwrap();
    assert_eq!(send(&router, foreign).await.0, StatusCode::FORBIDDEN);
    let own = request("POST", "/api/v1/spaces")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "http://127.0.0.1:8071")
        .header("sec-fetch-site", "same-origin")
        .body(Body::from(r#"{"name":"x"}"#))
        .unwrap();
    assert_eq!(send(&router, own).await.0, StatusCode::CREATED);
}

#[test]
fn the_description_names_every_route() {
    let description = openapi();
    for path in [
        "/api/v1/spaces",
        "/api/v1/search",
        "/api/v1/join",
        "/api/v1/spaces/{space}/members/{member}",
        "/api/v1/spaces/{space}/kinds/{kind}",
        "/api/v1/spaces/{space}/kind-import",
        "/api/v1/watches",
        "/api/v1/spaces/{space}/changes",
        "/api/v1/spaces/{space}/documents/{document}/fields/{key}",
    ] {
        assert!(description.contains(path), "{path}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sharing_through_the_api() {
    let url = kernoid_relay::testing::start(aktujo_service::CRYPT_DOMAIN.scheme);
    let laptop = server();
    let phone = router(Arc::new(Mutex::new(Workspace::in_memory("phone").unwrap())), Background::default());
    assert_eq!(call(&laptop, "PUT", "/api/v1/device", Some(json!({"name": "Laptop"}))).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&laptop, "GET", "/api/v1/status", None).await.1["device_name"], "Laptop");
    call(&phone, "PUT", "/api/v1/device", Some(json!({"name": "Phone"}))).await;

    let (_, space) = call(&laptop, "POST", "/api/v1/spaces", Some(json!({"name": "Home"}))).await;
    let space = space["id"].as_str().unwrap().to_owned();
    let (_, spaces) = call(&laptop, "GET", "/api/v1/spaces", None).await;
    assert!(spaces[0]["queued"].as_u64().unwrap() > 0, "written here, waiting for a relay");
    let (status, code) =
        call(&laptop, "POST", &format!("/api/v1/spaces/{space}/sync/start"), Some(json!({"relay": url}))).await;
    assert_eq!(status, StatusCode::OK, "{code}");
    assert!(code["recovery_code"].as_str().unwrap().len() > 20);
    let (_, spaces) = call(&laptop, "GET", "/api/v1/spaces", None).await;
    assert_eq!(spaces[0]["permissions"], json!(["write", "members", "purge"]));
    assert_eq!((&spaces[0]["queued"], &spaces[0]["sync_problem"]), (&json!(0), &Value::Null));
    assert!(spaces[0]["synced_at"].as_u64().is_some());

    let (_, invitation) =
        call(&laptop, "POST", &format!("/api/v1/spaces/{space}/invitations"), Some(json!({"another_person": false})))
            .await;
    let (status, joined) = call(&phone, "POST", "/api/v1/join", Some(invitation.clone())).await;
    assert_eq!(status, StatusCode::OK, "{joined}");
    assert_eq!(joined["waiting"], true);
    call(&phone, "POST", &format!("/api/v1/spaces/{space}/sync"), None).await;
    let (_, report) = call(&laptop, "POST", &format!("/api/v1/spaces/{space}/sync"), None).await;
    assert_eq!(report["added"].as_array().unwrap().len(), 1);
    let (_, report) = call(&phone, "POST", &format!("/api/v1/spaces/{space}/sync"), None).await;
    assert_eq!(report["waiting"], false);
    let (_, spaces) = call(&phone, "GET", "/api/v1/spaces", None).await;
    assert_eq!((&spaces[0]["name"], &spaces[0]["permissions"]), (&json!("Home"), &json!(["write"])));
    let (status, _) = call(
        &phone,
        "POST",
        &format!("/api/v1/spaces/{space}/invitations"),
        Some(json!({"another_person": false, "permissions": ["members"]})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no more than the phone may");
    let (status, _) = call(
        &phone,
        "POST",
        &format!("/api/v1/spaces/{space}/invitations"),
        Some(json!({"another_person": false, "permissions": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a reader");

    let (_, members) = call(&laptop, "GET", &format!("/api/v1/spaces/{space}/members"), None).await;
    let members = members.as_array().unwrap();
    assert_eq!(members.len(), 1, "one person with two devices");
    assert_eq!(members[0]["you"], true);
    let devices = members[0]["devices"].as_array().unwrap();
    let phone_id = devices.iter().find(|d| d["name"] == "Phone").unwrap()["id"].as_str().unwrap().to_owned();
    assert!(devices.iter().any(|d| d["name"] == "Laptop" && d["this"] == true));
    let path = format!("/api/v1/spaces/{space}/members/{phone_id}");
    assert_eq!(call(&laptop, "DELETE", &path, None).await.0, StatusCode::NO_CONTENT);
    call(&laptop, "POST", &format!("/api/v1/spaces/{space}/sync"), None).await;
    let (status, _) = call(&phone, "POST", &format!("/api/v1/spaces/{space}/sync"), None).await;
    assert_ne!(status, StatusCode::OK, "removed");
    let (_, spaces) = call(&phone, "GET", "/api/v1/spaces", None).await;
    assert!(spaces[0]["sync_problem"].is_string());
}

async fn catalog_source(files: Arc<Mutex<std::collections::HashMap<String, Vec<u8>>>>) -> String {
    let app = Router::new().fallback(move |uri: axum::http::Uri| {
        let files = files.clone();
        async move {
            match files.lock().unwrap().get(uri.path().trim_start_matches('/')) {
                Some(bytes) => (StatusCode::OK, bytes.clone()).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// Puts a template with `kinds` into the catalog's files, as `tools/catalog.py` of aktujo/catalog writes them.
fn publish(files: &Mutex<std::collections::HashMap<String, Vec<u8>>>, kinds: Value) {
    let template =
        serde_json::to_vec(&json!({"author": "someone", "license": "MIT", "name": "Books", "kinds": kinds})).unwrap();
    let sha256 = aktujo_service::Sha256Hash::of(&template).hex();
    let catalog = json!({"format": 1, "source": {"name": "test"}, "templates": [{
        "id": "someone.books", "author": "someone", "path": "templates/someone/books/template.json",
        "sha256": sha256, "name": "Books", "kinds": [{"id": "book", "name": "Book"}]}]});
    let mut files = files.lock().unwrap();
    files.insert("templates/someone/books/template.json".into(), template);
    files.insert("catalog.json".into(), serde_json::to_vec(&catalog).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn templates_from_a_catalog_are_taken_and_updated() {
    let files = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let book = json!({"id": "book", "name": "Book", "fields": [{"key": "isbn", "name": "ISBN", "type": "text"}]});
    publish(&files, json!([book]));
    let url = catalog_source(files.clone()).await;
    let router = server();
    let (_, space) = call(&router, "POST", "/api/v1/spaces", Some(json!({"name": "Books"}))).await;
    let space = space["id"].as_str().unwrap().to_owned();

    // The official catalog is switched off, so that the test reads nothing from the internet; ours is added.
    let (_, sources) = call(&router, "PUT", "/api/v1/sources", Some(json!({"url": DEFAULT, "on": false}))).await;
    assert_eq!(sources[0], json!({"url": DEFAULT, "on": false, "default": true}));
    let removed = call(&router, "DELETE", &format!("/api/v1/sources?url={DEFAULT}"), None).await.0;
    assert_eq!(removed, StatusCode::FORBIDDEN);
    let (status, sources) = call(&router, "POST", "/api/v1/sources", Some(json!({"url": url}))).await;
    assert_eq!((status, sources.as_array().unwrap().len()), (StatusCode::OK, 2));

    let catalog = format!("/api/v1/spaces/{space}/catalog");
    let (status, view) = call(&router, "GET", &catalog, None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["sources"], json!([{"url": url, "name": "test", "description": "", "error": null}]));
    assert_eq!((&view["templates"][0]["standing"], &view["templates"][0]["official"]), (&json!("new"), &json!(false)));

    let which = json!({"source": url, "template": "someone.books"});
    let (_, plan) = call(&router, "POST", &format!("{catalog}/plan"), Some(which.clone())).await;
    assert_eq!(plan["kinds"][0]["step"], "new");
    let (_, taken) = call(&router, "POST", &format!("{catalog}/take"), Some(which.clone())).await;
    assert_eq!(taken, json!({"changed": 1}));
    assert_eq!(call(&router, "GET", &catalog, None).await.1["templates"][0]["standing"], "taken");

    // A person renames the kind; the template gets a field.
    let mut mine = book.clone();
    mine["name"] = json!("Volume");
    call(&router, "PUT", &format!("/api/v1/spaces/{space}/kinds/book"), Some(mine)).await;
    let mut newer = book.clone();
    newer["fields"].as_array_mut().unwrap().push(json!({"key": "year", "name": "Year", "type": "number"}));
    publish(&files, json!([newer]));
    assert_eq!(call(&router, "GET", &catalog, None).await.1["templates"][0]["standing"], "update");
    let (_, plan) = call(&router, "POST", &format!("{catalog}/plan"), Some(which.clone())).await;
    assert_eq!((&plan["kinds"][0]["step"], &plan["kinds"][0]["conflicts"]), (&json!("merge"), &json!([])));
    assert_eq!(plan["kinds"][0]["proposed"]["name"], "Volume");
    call(&router, "POST", &format!("{catalog}/take"), Some(which)).await;
    let (_, kinds) = call(&router, "GET", &format!("/api/v1/spaces/{space}/kinds"), None).await;
    assert_eq!((&kinds[0]["name"], kinds[0]["fields"].as_array().unwrap().len()), (&json!("Volume"), 2));
    assert_eq!(call(&router, "GET", &catalog, None).await.1["templates"][0]["standing"], "taken");

    // A source switched off is not read; one that cannot be read says why.
    let other = json!({"url": "http://127.0.0.1:9"});
    call(&router, "POST", "/api/v1/sources", Some(other)).await;
    call(&router, "PUT", "/api/v1/sources", Some(json!({"url": url, "on": false}))).await;
    let (_, view) = call(&router, "GET", &catalog, None).await;
    assert_eq!(view["templates"], json!([]));
    assert!(view["sources"][0]["error"].as_str().is_some());
}

const DEFAULT: &str = aktujo_service::DEFAULT_SOURCE;

#[tokio::test]
async fn watched_folders_through_the_api() {
    let workspace = Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()));
    let router = router(workspace.clone(), Background::default());
    let (_, space) = call(&router, "POST", "/api/v1/spaces", Some(json!({"name": "Scans"}))).await;
    let space = space["id"].as_str().unwrap().to_owned();
    let folder = std::env::temp_dir().join(format!("aktujo-api-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let folder = folder.canonicalize().unwrap().to_string_lossy().into_owned();

    let refused = call(&router, "POST", "/api/v1/watches", Some(json!({"space": space, "folder": "scans"}))).await.0;
    assert_eq!(refused, StatusCode::UNPROCESSABLE_ENTITY, "not an absolute path");
    let (status, watches) =
        call(&router, "POST", "/api/v1/watches", Some(json!({"space": space, "folder": folder}))).await;
    assert_eq!(status, StatusCode::OK, "{watches}");
    let expected = json!([{"space": space, "folder": folder, "after": "leave", "on": true, "subfolders": false,
        "looked_at": null, "taken": 0, "problem": null}]);
    assert_eq!(watches, expected);

    std::fs::write(std::path::Path::new(&folder).join("letter.pdf"), b"%PDF-1.7 letter").unwrap();
    let mut looks = aktujo_service::Looks::default();
    aktujo_service::look(&workspace, &mut looks);
    assert_eq!(aktujo_service::look(&workspace, &mut looks), 1);
    let (_, watches) = call(&router, "GET", "/api/v1/watches", None).await;
    assert_eq!(watches[0]["taken"], 1);
    assert_eq!(call(&router, "GET", "/api/v1/spaces", None).await.1[0]["documents"], 1);

    let switch = json!({"space": space, "folder": folder, "on": false, "after": "move"});
    let (_, watches) = call(&router, "PUT", "/api/v1/watches", Some(switch)).await;
    assert_eq!((&watches[0]["on"], &watches[0]["after"]), (&json!(false), &json!("move")));
    let query = format!("/api/v1/watches?space={space}&folder={}", folder.replace('/', "%2F"));
    assert_eq!(call(&router, "DELETE", &query, None).await.1, json!([]));
    std::fs::remove_dir_all(&folder).unwrap();
}

#[cfg(feature = "scan")]
#[tokio::test(flavor = "multi_thread")]
async fn pages_are_shown_improved_and_combined() {
    fn png(width: u32, height: u32) -> &'static [u8] {
        let image = image::RgbImage::from_fn(width, height, |x, y| image::Rgb([(x * 3) as u8, (y * 3) as u8, 90]));
        let mut bytes = Vec::new();
        image.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        bytes.leak()
    }
    let router = server();
    let (_, space) = call(&router, "POST", "/api/v1/spaces", Some(json!({"name": "Scans"}))).await;
    let space = space["id"].as_str().unwrap().to_owned();
    assert_eq!(call(&router, "GET", "/api/v1/status", None).await.1["improve"], true);
    let add = |name: &'static str, bytes: &'static [u8]| {
        let router = router.clone();
        let space = space.clone();
        async move {
            let request = request("POST", &format!("/api/v1/spaces/{space}/documents?name={name}"))
                .header(header::CONTENT_TYPE, "image/png")
                .body(Body::from(bytes))
                .unwrap();
            let (_, _, body) = send(&router, request).await;
            serde_json::from_slice::<Value>(&body).unwrap()["document"].as_str().unwrap().to_owned()
        }
    };
    let first = add("one.png", png(60, 80)).await;
    let second = add("two.png", png(80, 60)).await;
    let document = format!("/api/v1/spaces/{space}/documents/{first}");

    assert_eq!(call(&router, "GET", &format!("{document}/versions/1/pages"), None).await.1, json!({"pages": 1}));
    let (status, headers, bytes) =
        send(&router, request("GET", &format!("{document}/versions/1/pages/0?width=30")).body(Body::empty()).unwrap())
            .await;
    assert_eq!(
        (status, &headers[header::CONTENT_TYPE]),
        (StatusCode::OK, &"image/png".parse::<axum::http::HeaderValue>().unwrap())
    );
    assert_eq!(image::load_from_memory(&bytes).unwrap().width(), 30);
    assert_eq!(
        call(&router, "GET", &format!("{document}/versions/1/pages/1"), None).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let (status, found) = call(&router, "GET", &format!("{document}/versions/1/pages/0/corners"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(found.get("corners").is_some(), "{found}");
    let half = json!({"corners": [{"points": [[0, 0], [0.5, 0], [0.5, 0.5], [0, 0.5]]}], "turns": [1]});
    let preview = request("POST", &format!("{document}/improve/preview?page=0&width=800"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(half.to_string()))
        .unwrap();
    let shown = image::load_from_memory(&send(&router, preview).await.2).unwrap();
    assert_eq!((shown.width(), shown.height()), (40, 30), "the top left quarter, turned");

    let steps = json!({"turns": [1], "colour": "grey"});
    let preview = request("POST", &format!("{document}/improve/preview?page=0&width=800"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(steps.to_string()))
        .unwrap();
    let (status, _, bytes) = send(&router, preview).await;
    let shown = image::load_from_memory(&bytes).unwrap();
    assert_eq!((status, shown.width(), shown.height()), (StatusCode::OK, 80, 60), "turned by a quarter");
    let (status, view) = call(&router, "POST", &format!("{document}/improve"), Some(steps)).await;
    assert_eq!((status, view["versions"].as_array().unwrap().len()), (StatusCode::OK, 2));
    assert_eq!(view["versions"][1]["media_type"], "image/png");

    let combine = json!({"documents": [first, second], "improve": {"colour": "black_white"}});
    let (status, view) = call(&router, "POST", &format!("/api/v1/spaces/{space}/combine"), Some(combine)).await;
    assert_eq!((status, &view["versions"][2]["media_type"]), (StatusCode::OK, &json!("application/pdf")));
    assert_eq!(call(&router, "GET", &format!("{document}/versions/3/pages"), None).await.1, json!({"pages": 2}));
    let one = json!({"documents": [first]});
    assert_eq!(
        call(&router, "POST", &format!("/api/v1/spaces/{space}/combine"), Some(one)).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_space_is_exported_as_a_zip() {
    let router = server();
    let (_, space) = call(&router, "POST", "/api/v1/spaces", Some(json!({"name": "Home"}))).await;
    let space = space["id"].as_str().unwrap().to_owned();
    upload(&router, &format!("/api/v1/spaces/{space}/documents?name=lease.pdf"), b"%PDF-1.7 lease").await;
    let (status, headers, bytes) =
        send(&router, request("GET", &format!("/api/v1/spaces/{space}/export")).body(Body::empty()).unwrap()).await;
    assert_eq!(
        (status, &headers[header::CONTENT_TYPE]),
        (StatusCode::OK, &"application/zip".parse::<axum::http::HeaderValue>().unwrap())
    );
    let disposition = headers[header::CONTENT_DISPOSITION].to_str().unwrap();
    assert!(disposition.starts_with("attachment; filename*=UTF-8''aktujo%20Home%20"), "{disposition}");
    assert_eq!(&bytes[..4], b"PK\x03\x04");
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("/documents/0001 lease/v1 lease.pdf") && text.contains("%PDF-1.7 lease"));
    assert_eq!(call(&router, "GET", "/api/v1/spaces/nothing/export", None).await.0, StatusCode::NOT_FOUND);

    // The export comes back as a new space.
    let import = request("POST", "/api/v1/space-import?name=Home%20again")
        .header(header::CONTENT_TYPE, "application/zip")
        .body(Body::from(bytes))
        .unwrap();
    let (status, _, answer) = send(&router, import).await;
    let imported: Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(status, StatusCode::CREATED, "{imported}");
    assert_eq!((imported["documents"].as_u64(), imported["skipped"].as_array().map(Vec::len)), (Some(1), Some(0)));
    let spaces = call(&router, "GET", "/api/v1/spaces", None).await.1;
    let again = spaces.as_array().unwrap().iter().find(|s| s["name"] == "Home again").unwrap();
    assert_eq!((&again["id"], &again["documents"]), (&imported["space"], &json!(1)));
    let not_a_zip = request("POST", "/api/v1/space-import").body(Body::from("no zip")).unwrap();
    assert_eq!(send(&router, not_a_zip).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn every_way_to_find_a_field_passes_the_api() {
    let kind: aktujo_service::Kind = serde_json::from_value(json!({
        "id": "part", "name": "Part",
        "fields": [{"key": "title", "name": "Title", "type": "text", "find": [
            {"way": "label", "labels": ["title"]}, {"way": "largest", "labels": ["sum"]}, {"way": "first"},
            {"way": "sender", "markers": ["gmbh"]}, {"way": "present", "phrases": ["paid"]},
            {"way": "tallest"}, {"way": "tallest", "area": {"left": 0, "top": 0, "right": 1000, "bottom": 300}},
            {"way": "within", "area": {"left": 600, "top": 0, "right": 1000, "bottom": 200}}
        ]}]
    }))
    .unwrap();
    let view = crate::views::KindView::from(kind.clone());
    assert_eq!(aktujo_service::Kind::from(view), kind);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_not_shown_yet_is_told_and_confirmed() {
    let url = kernoid_relay::testing::start(aktujo_service::CRYPT_DOMAIN.scheme);
    let workspace = Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()));
    let laptop = router(workspace.clone(), Background::default());
    let (_, space) = call(&laptop, "POST", "/api/v1/spaces", Some(json!({"name": "Home"}))).await;
    let space = space["id"].as_str().unwrap().to_owned();
    call(&laptop, "POST", &format!("/api/v1/spaces/{space}/sync/start"), Some(json!({"relay": url}))).await;
    let (_, added) = upload(&laptop, &format!("/api/v1/spaces/{space}/documents?name=a.pdf"), b"%PDF a").await;
    let document = format!("/api/v1/spaces/{space}/documents/{}", added["document"].as_str().unwrap());
    let (_, spaces) = call(&laptop, "GET", "/api/v1/spaces", None).await;
    assert_eq!(spaces[0]["held_back"], Value::Null);

    let year = 365 * 24 * 60 * 60 * 1000;
    let (space_id, id) = (space.parse().unwrap(), added["document"].as_str().unwrap().parse().unwrap());
    workspace.lock().unwrap().arrives_ahead(&space_id, None, year).unwrap();
    let (_, spaces) = call(&laptop, "GET", "/api/v1/spaces", None).await;
    assert_eq!((&spaces[0]["name"], &spaces[0]["held_back"]["changes"]), (&json!("Home"), &json!(1)));
    assert!(spaces[0]["held_back"]["until"].as_u64() > spaces[0]["synced_at"].as_u64());
    assert_eq!(call(&laptop, "GET", &document, None).await.1["held_back"], Value::Null, "it is not about this one");

    workspace.lock().unwrap().arrives_ahead(&space_id, Some(&id), year).unwrap();
    let (status, shown) = call(&laptop, "POST", &format!("{document}/trash"), None).await;
    assert_eq!((status, &shown["held_back"]["changes"]), (StatusCode::OK, &json!(1)));
    assert_eq!(shown["held_back"]["by"][0]["device"], "laptop");
    for confirmed in ["", "?confirmed=", "?confirmed=000000000000"] {
        let (status, problem) = call(&laptop, "POST", &format!("{document}/purge{confirmed}"), None).await;
        assert_eq!((status, &problem["held_back"]), (StatusCode::CONFLICT, &shown["held_back"]), "{problem}");
    }
    assert_eq!(call(&laptop, "GET", &document, None).await.1["trashed"], true, "it is still there");
    let code = shown["held_back"]["code"].as_str().unwrap();
    let (status, _) = call(&laptop, "POST", &format!("{document}/purge?confirmed={code}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(call(&laptop, "GET", &document, None).await.0, StatusCode::NOT_FOUND);
}
