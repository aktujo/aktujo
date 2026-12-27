// SPDX-License-Identifier: AGPL-3.0-or-later
//! A server whose accounts are at an OpenID provider – one in the test –, with everything in one folder: signing in,
//! two accounts in one space, rights, guest links, and signing out.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use aktujo_server::{Caller, First, Program, Server, ServerError, Settings};
use aktujo_service::Workspace;
use axum::{
    Form, Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Request, StatusCode, header},
    routing::{get, post},
};
use kernoid_codec::percent::form;
use kernoid_crypt::{
    jose,
    signing::{Algorithm, SigningKey},
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "https://docs.example.org";
const CLIENT: &str = "aktujo";
const SPACES: &str = "/aktujo/api/v1/spaces";

/// Someone with an account at the provider.
#[derive(Clone)]
struct Someone {
    subject: &'static str,
    name: &'static str,
    roles: Value,
    tenant: Option<&'static str>,
}

fn someone(subject: &'static str, name: &'static str) -> Someone {
    Someone { subject, name, roles: json!({"archivist": {}}), tenant: None }
}

/// A sign-in that began: who it is, the PKCE challenge and the nonce.
type Begun = (Someone, String, String);

/// Signs tokens for whoever the test says signs in.
#[derive(Clone)]
struct Provider {
    issuer: String,
    key: Arc<SigningKey>,
    codes: Arc<Mutex<HashMap<String, Begun>>>,
}

impl Provider {
    async fn start() -> Provider {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Provider {
            issuer: format!("http://{}", listener.local_addr().unwrap()),
            key: Arc::new(SigningKey::generate(Algorithm::Es256).unwrap()),
            codes: Arc::default(),
        };
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/keys", get(keys))
            .route("/token", post(token))
            .with_state(provider.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        provider
    }

    fn sign(&self, typ: &str, who: &Someone, more: Value) -> String {
        let now = jiff::Timestamp::now().as_second();
        let mut claims = json!({ "iss": self.issuer, "sub": who.subject, "aud": CLIENT, "iat": now, "exp": now + 300,
            "sid": format!("login of {}", who.subject), "name": who.name,
            "email": format!("{}@Example.org", who.name), "email_verified": true,
            "urn:kernoid:project:roles": who.roles });
        if let Some(tenant) = who.tenant {
            claims["urn:kernoid:tenant"] = json!(tenant);
        }
        claims.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let head = json!({"typ": typ, "kid": "k1"}).as_object().unwrap().clone();
        jose::sign(&*self.key, head, &claims)
    }
}

async fn discovery(State(provider): State<Provider>) -> Json<Value> {
    let issuer = &provider.issuer;
    Json(json!({ "issuer": issuer, "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"), "jwks_uri": format!("{issuer}/keys"),
        "end_session_endpoint": format!("{issuer}/logout") }))
}

async fn keys(State(provider): State<Provider>) -> Json<Value> {
    let mut key = provider.key.public_key().to_jwk();
    key["kid"] = json!("k1");
    Json(json!({ "keys": [key] }))
}

async fn token(State(provider): State<Provider>, Form(form): Form<HashMap<String, String>>) -> Json<Value> {
    let (who, challenge, nonce) = provider.codes.lock().unwrap().remove(&form["code"]).unwrap();
    assert!(kernoid_crypt::pkce::verify(&form["code_verifier"], &challenge));
    Json(json!({ "id_token": provider.sign("JWT", &who, json!({"nonce": nonce})),
        "access_token": provider.sign("at+jwt", &who, json!({})), "token_type": "Bearer" }))
}

fn settings(folder: &Path, provider: &Provider, who_may: &str) -> Settings {
    let toml = format!(
        r#"
        public_url = "{ORIGIN}"
        key_file = '{folder}/key'
        data = '{folder}/data'
        [http]
        listen = "127.0.0.1:0"
        [provider]
        issuer = "{issuer}"
        client_id = "{CLIENT}"
        client_secret = "secret"
        allow_private = true
        {who_may}
        "#,
        folder = folder.display(),
        issuer = provider.issuer,
    );
    Settings::read(&toml, vec![]).unwrap()
}

struct Running {
    server: Server,
    app: Router,
    provider: Provider,
    /// Where someone is who has signed in.
    home: &'static str,
}

/// A browser, once signed in.
struct Browser<'a> {
    at: &'a Running,
    cookie: String,
}

impl Running {
    async fn start(settings: Settings, provider: &Provider) -> Running {
        let server = Server::start_with(settings, Program::new().in_process(), CancellationToken::new()).await.unwrap();
        Running { app: server.router(), server, provider: provider.clone(), home: "/aktujo/" }
    }

    async fn ask(&self, request: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
        let (parts, body) = self.app.clone().oneshot(request).await.unwrap().into_parts();
        (parts.status, parts.headers, axum::body::to_bytes(body, usize::MAX).await.unwrap().to_vec())
    }

    async fn get(&self, path: &str, cookie: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
        self.ask(Request::get(path).header(header::COOKIE, cookie).body(Body::empty()).unwrap()).await
    }

    /// The whole way, as a browser goes it.
    async fn sign_in(&self, who: &Someone) -> Browser<'_> {
        let (_, headers, _) = self.get("/aktujo/sign-in", "").await;
        let (status, headers, _) = self.get(headers[header::LOCATION].to_str().unwrap(), "").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let location = headers[header::LOCATION].to_str().unwrap();
        let (to, asked) = location.split_once('?').unwrap();
        assert_eq!(to, format!("{}/authorize", self.provider.issuer));
        let asked: HashMap<String, String> = form::parse(asked).collect();
        assert_eq!(asked["redirect_uri"], format!("{ORIGIN}/auth/callback"));
        let code = Uuid::new_v4().to_string();
        let kept = (who.clone(), asked["code_challenge"].clone(), asked["nonce"].clone());
        self.provider.codes.lock().unwrap().insert(code.clone(), kept);
        let back = format!("/auth/callback?code={code}&state={}", asked["state"]);
        let (status, headers, body) = self.get(&back, &cookies(&headers)).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{}", String::from_utf8_lossy(&body));
        assert_eq!(headers[header::LOCATION], self.home);
        Browser { at: self, cookie: cookies(&headers) }
    }
}

fn cookies(headers: &HeaderMap) -> String {
    let set = headers.get_all(header::SET_COOKIE).iter().map(|value| value.to_str().unwrap());
    set.map(|value| value.split(';').next().unwrap()).collect::<Vec<_>>().join("; ")
}

impl Browser<'_> {
    async fn send(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let body = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
        self.send_bytes(method, path, "application/json", body).await
    }

    async fn send_bytes(&self, method: &str, path: &str, media_type: &str, body: Vec<u8>) -> (StatusCode, Value) {
        let request = Request::builder().method(method).uri(path).header(header::COOKIE, &self.cookie);
        let request = request.header(header::ORIGIN, ORIGIN).header("kernoid-csrf", "1");
        let request = request.header(header::CONTENT_TYPE, media_type).body(Body::from(body)).unwrap();
        let (status, _, answer) = self.at.ask(request).await;
        (status, serde_json::from_slice(&answer).unwrap_or(Value::Null))
    }

    /// A space with one document of the space; the path of its documents, and the document.
    async fn library(&self) -> (String, String) {
        let (status, space) = self.send("POST", SPACES, json!({"name": "Library"})).await;
        assert_eq!(status, StatusCode::CREATED, "{space}");
        let documents = format!("{SPACES}/{}/documents", space["id"].as_str().unwrap());
        // Larger than what the relay keeps in its database.
        let file = vec![b'x'; 200 * 1024];
        let (status, added) = self.send_bytes("POST", &format!("{documents}?name=rules.txt"), "text/plain", file).await;
        assert!(status.is_success(), "{added}");
        (documents, added["document"].as_str().unwrap().to_owned())
    }

    async fn count(&self, documents: &str) -> usize {
        let space = documents.strip_prefix(&format!("{SPACES}/")).unwrap().strip_suffix("/documents").unwrap();
        let asked = json!({"spaces": [space]});
        let (status, found) = self.send("POST", "/aktujo/api/v1/search", asked).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        found.as_array().unwrap().len()
    }
}

/// Removes a server's folder. Windows removes no file that is still open, and the pool of the database closes its
/// connections in the background: given a few seconds, no more.
async fn remove(folder: &Path) {
    for _ in 0..100 {
        if std::fs::remove_dir_all(folder).is_ok() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    std::fs::remove_dir_all(folder).unwrap();
}

fn folder() -> PathBuf {
    let folder = std::env::temp_dir().join(format!("aktujo-provider-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

#[tokio::test(flavor = "multi_thread")]
async fn two_accounts_of_a_provider_share_a_space() {
    let (provider, folder) = (Provider::start().await, folder());
    let settings = settings(&folder, &provider, "role = \"archivist\"");
    let first = First { organisation: "One".into(), administrator: "ada@example.org".into(), name: None };
    assert!(matches!(aktujo_server::set_up(&settings, first).await, Err(ServerError::Elsewhere)));
    let running = Running::start(settings.clone(), &provider).await;
    assert_eq!(running.get(SPACES, "").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(running.get("/aktujo/", "").await.0, StatusCode::OK, "the web app, which leads to signing in");
    assert_eq!(running.get("/readyz", "").await.0, StatusCode::OK);

    let (ada, ben) = (someone("a-1", "Ada"), someone("b-1", "Ben"));
    let as_ada = running.sign_in(&ada).await;
    let (_, status) = as_ada.send("GET", "/aktujo/api/v1/status", Value::Null).await;
    assert_eq!(status["account"], json!({"managed_at": null, "name": "Ada", "address": "ada@example.org"}));
    let (documents, document) = as_ada.library().await;
    let accounts = documents.replace("/documents", "/accounts");
    let add_ben = json!({"address": "ben@example.org", "role": "guest"});
    let (code, answer) = as_ada.send("POST", &accounts, add_ben.clone()).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "Ben was never here: {answer}");

    // Without the role nobody comes in – and is known no more than before.
    let nobody = Someone { roles: json!({"reader": {}}), ..ben.clone() };
    let as_nobody = running.sign_in(&nobody).await;
    assert_eq!(as_nobody.send("GET", SPACES, Value::Null).await.0, StatusCode::FORBIDDEN);
    assert_eq!(as_ada.send("POST", &accounts, add_ben.clone()).await.0, StatusCode::NOT_FOUND);

    let as_ben = running.sign_in(&ben).await;
    assert_eq!(as_ben.send("GET", SPACES, Value::Null).await, (StatusCode::OK, json!([])));
    assert_eq!(as_ben.send("GET", &format!("{documents}/{document}"), Value::Null).await.0, StatusCode::NOT_FOUND);
    let (code, answer) = as_ada.send("POST", &accounts, add_ben).await;
    assert!(code.is_success(), "{code} {answer}");
    assert_eq!(as_ben.count(&documents).await, 1);
    // A guest reads, and changes nothing.
    let (code, _) = as_ben.send_bytes("POST", &format!("{documents}?name=b.txt"), "text/plain", b"mine".into()).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    assert_eq!((as_ada.count(&documents).await, as_ben.count(&documents).await), (1, 1));

    // The cookie alone changes nothing: a page elsewhere could have sent it.
    let forged =
        Request::post(SPACES).header(header::COOKIE, &as_ada.cookie).header("content-type", "application/json");
    let forged = forged.header(header::ORIGIN, "https://evil.example").body(Body::from(r#"{"name":"x"}"#)).unwrap();
    assert_eq!(running.ask(forged).await.0, StatusCode::FORBIDDEN);

    // An app's token is as good as the browser's session.
    let token = format!("Bearer {}", provider.sign("at+jwt", &ada, json!({})));
    let request = Request::get(SPACES).header(header::AUTHORIZATION, token).body(Body::empty()).unwrap();
    let (code, _, spaces) = running.ask(request).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&spaces).unwrap().as_array().unwrap().len(), 1);

    // A guest link, and what is not guessed of it.
    let links = format!("{documents}/{document}/links");
    let asked = json!({"exactly_this": false, "password": "sesame", "download": true});
    let (_, link) = as_ada.send("POST", &links, asked).await;
    let link = link["path"].as_str().unwrap().to_owned();
    let open = async |running: &Running, password: &str| {
        let request = Request::post(&link).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        running.ask(request.body(Body::from(format!("password={password}"))).unwrap()).await.0
    };
    assert_eq!(open(&running, "sesame").await, StatusCode::OK);
    for _ in 0..aktujo_api::WRONG_PER_ADDRESS {
        assert_eq!(open(&running, "open").await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(open(&running, "sesame").await, StatusCode::TOO_MANY_REQUESTS);

    // All of it is in the folder: another start goes on, sessions too.
    let cookie = as_ada.cookie.clone();
    running.server.stop().await.unwrap();
    drop(running);
    let running = Running::start(settings, &provider).await;
    let as_ada = Browser { at: &running, cookie };
    assert_eq!(as_ada.count(&documents).await, 1);
    let (code, _, file) = running.get(&format!("{documents}/{document}/versions/1/file"), &as_ada.cookie).await;
    assert_eq!((code, file.len()), (StatusCode::OK, 200 * 1024));
    assert_eq!(open(&running, "sesame").await, StatusCode::TOO_MANY_REQUESTS);

    // Signing out ends the session here, and names where it ends at the provider.
    let (code, answer) = as_ada.send("POST", "/auth/logout", Value::Null).await;
    assert_eq!(code, StatusCode::OK);
    assert!(answer["next"].as_str().unwrap().starts_with(&format!("{}/logout?", provider.issuer)), "{answer}");
    assert_eq!(as_ada.send("GET", SPACES, Value::Null).await.0, StatusCode::UNAUTHORIZED);
    // The provider says that a login ended: so does the session.
    let as_ben = running.sign_in(&ben).await;
    let events = json!({"events": {"http://schemas.openid.net/event/backchannel-logout": {}}, "jti": "j1"});
    let body = format!("logout_token={}", provider.sign("logout+jwt", &ben, events));
    let request = Request::post("/auth/backchannel-logout");
    let request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded").body(Body::from(body));
    assert_eq!(running.ask(request.unwrap()).await.0, StatusCode::OK);
    assert_eq!(as_ben.send("GET", SPACES, Value::Null).await.0, StatusCode::UNAUTHORIZED);
    running.server.stop().await.unwrap();
    drop(running);
    remove(&folder).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn organisations_of_a_provider_do_not_see_each_other() {
    let (provider, folder) = (Provider::start().await, folder());
    let running = Running::start(settings(&folder, &provider, "everyone = true"), &provider).await;
    let of = |who: Someone, tenant| Someone { tenant: Some(tenant), roles: json!({}), ..who };
    let (ada, ben) = (of(someone("a-1", "Ada"), "one"), of(someone("b-1", "Ben"), "two"));
    let (as_ada, as_ben) = (running.sign_in(&ada).await, running.sign_in(&ben).await);
    let (documents, _) = as_ada.library().await;
    let (elsewhere, _) = as_ben.library().await;
    assert_eq!((as_ada.count(&documents).await, as_ben.count(&elsewhere).await), (1, 1));
    let (code, _) = as_ben.send("GET", &documents.replace("/documents", "/members"), Value::Null).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    let add = json!({"address": "ben@example.org", "role": "user"});
    let (code, _) = as_ada.send("POST", &documents.replace("/documents", "/accounts"), add).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "Ben is not of Ada's organisation");
    running.server.stop().await.unwrap();
    drop(running);
    remove(&folder).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_built_on_it() {
    let (folder, provider) = (folder(), Provider::start().await);
    let settings = || settings(&folder, &provider, r#"role = "archivist""#);

    // Files are not read where the server runs unless the program says so.
    let refused = Server::start_with(settings(), Program::new(), CancellationToken::new()).await;
    assert!(matches!(refused, Err(ServerError::Program(_))));
    // Nobody would run its jobs, or ask what it keeps of someone.
    let jobs = Program::new().in_process().jobs(|_| Default::default());
    let refused = Server::start_with(settings(), jobs, CancellationToken::new()).await;
    assert!(matches!(refused, Err(ServerError::Program(_))));
    for home in ["/", "//evil.example/"] {
        let refused =
            Server::start_with(settings(), Program::new().in_process().web_app(home), CancellationToken::new()).await;
        assert!(matches!(refused, Err(ServerError::Program(_))), "{home}");
    }

    let notes =
        kernoid_db::Collection::new("music_notes").field(kernoid_db::Field::text("note").max(100)).key(&["note"]);
    let tables = kernoid_db::Part::declare("music", vec![vec![kernoid_db::Step::Create(notes)]]).unwrap();
    let tables: &'static kernoid_db::Part = Box::leak(Box::new(tables));
    let program = Program::new().in_process().tables(tables).web_app("/music/");
    let server = Server::start_with(settings(), program, CancellationToken::new()).await.unwrap();
    let db = server.organisations().db();
    db.insert(tables.of("music_notes"), kernoid_db::Object::new().set("note", "g")).await.unwrap();
    let quick = Router::new().route("/music/", get(async || "the program's")).route(
        "/music/me",
        get(async |caller: Caller| format!("{}@{}", caller.account.name, caller.organisation.name())),
    );
    let app = server.router_with(quick, Router::new());
    let running = Running { app, server, provider: provider.clone(), home: "/music/" };

    let (status, headers, _) = running.get("/", "").await;
    assert_eq!((status, &headers[header::LOCATION]), (StatusCode::TEMPORARY_REDIRECT, &"/music/".parse().unwrap()));
    assert_eq!(running.get("/aktujo/", "").await.0, StatusCode::NOT_FOUND);
    assert_eq!(running.get("/music/me", "").await.0, StatusCode::UNAUTHORIZED);
    let ada = running.sign_in(&someone("a", "Ada")).await;
    let (status, _, me) = running.get("/music/me", &ada.cookie).await;
    assert_eq!((status, me.as_slice()), (StatusCode::OK, b"Ada@all".as_slice()));
    let stranger = running.sign_in(&Someone { roles: json!({}), ..someone("s", "Sam") }).await;
    assert_eq!(running.get("/music/me", &stranger.cookie).await.0, StatusCode::FORBIDDEN, "without the role");
    assert_eq!(ada.send("GET", SPACES, Value::Null).await.0, StatusCode::OK, "aktujo's API stays");
    running.server.stop().await.unwrap();
    drop((ada, stranger));
    drop(running);
    remove(&folder).await;
}

/// Founds a space on a device – any program at all – and tries to bring it to the server, however it may say it.
async fn bring_from_a_device(running: &Running) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = running.app.clone();
    let serving = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let brought = tokio::task::spawn_blocking(move || {
        let mut device = Workspace::in_memory("laptop").unwrap();
        let space = device.found_space("From a device").unwrap();
        for relay in [format!("{origin}/relay/aktujo"), format!("{origin}/aktujo/relay/aktujo"), origin] {
            for key in [None, Some("a key")] {
                assert!(device.start_sync(&space, &relay, key).is_err(), "{relay} {key:?}");
            }
        }
        assert!(device.spaces().unwrap()[0].relay.is_none());
    });
    brought.await.unwrap();
    serving.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_may_leave_no_spaces_of_their_own_to_people() {
    let (folder, provider) = (folder(), Provider::start().await);
    let start = async |program: Program| {
        let settings = settings(&folder, &provider, r#"role = "archivist""#);
        let server = Server::start_with(settings, program.in_process(), CancellationToken::new()).await.unwrap();
        // The program decides itself for whom it founds one.
        let found = async |caller: Caller| {
            let (organisation, account) = (caller.organisation.clone(), caller.account.clone());
            let founded = tokio::task::spawn_blocking(move || organisation.found_for(&account, "The choir"));
            founded.await.unwrap().map(|space| space.to_string())
        };
        // Whoever gets at the workspace as an account founds none past it.
        let past = async |caller: Caller| caller.act(|w| Ok(w.found_space("Mine")?.to_string())).await;
        let quick = Router::new().route("/music/choir", post(found)).route("/music/mine", post(past));
        let app = server.router_with(quick, Router::new());
        Running { app, server, provider: provider.clone(), home: "/aktujo/" }
    };
    let status = async |browser: &Browser| browser.send("GET", "/aktujo/api/v1/status", Value::Null).await.1;
    let count = async |browser: &Browser| {
        browser.send("GET", SPACES, Value::Null).await.1.as_array().map(|spaces| spaces.len()).unwrap()
    };

    // Unless the program says so, everyone may.
    let running = start(Program::new()).await;
    let ada = running.sign_in(&someone("a", "Ada")).await;
    assert_eq!(status(&ada).await["may_found"], true);
    let (documents, _) = ada.library().await;
    assert_eq!(ada.send("POST", "/music/mine", Value::Null).await.0, StatusCode::FORBIDDEN);
    bring_from_a_device(&running).await;
    assert_eq!(count(&ada).await, 1);
    running.server.stop().await.unwrap();
    drop(ada);
    drop(running);

    // Then nobody does, over any way – and what is there goes on.
    let running = start(Program::new().without_own_spaces()).await;
    let ada = running.sign_in(&someone("a", "Ada")).await;
    assert_eq!(status(&ada).await["may_found"], false);
    let (code, refused) = ada.send("POST", SPACES, json!({"name": "Mine"})).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("ask an administrator"), "{refused}");
    // As a browser, an app with a token.
    let token = format!("Bearer {}", provider.sign("at+jwt", &someone("a", "Ada"), json!({})));
    let asked =
        Request::post(SPACES).header(header::AUTHORIZATION, token).header(header::CONTENT_TYPE, "application/json");
    assert_eq!(running.ask(asked.body(Body::from(r#"{"name":"Mine"}"#)).unwrap()).await.0, StatusCode::FORBIDDEN);
    // What a device has beside it is not there at a server.
    for path in ["space-import?name=Mine", "join", "recover"] {
        let (code, _) = ada.send_bytes("POST", &format!("/aktujo/api/v1/{path}"), "application/zip", vec![]).await;
        assert!([StatusCode::NOT_FOUND, StatusCode::METHOD_NOT_ALLOWED].contains(&code), "{path}: {code}");
    }
    assert_eq!(ada.send("POST", "/music/mine", Value::Null).await.0, StatusCode::FORBIDDEN);
    bring_from_a_device(&running).await;
    assert_eq!((count(&ada).await, ada.count(&documents).await), (1, 1));
    let (code, _) = ada.send_bytes("POST", &format!("{documents}?name=b.txt"), "text/plain", b"new".into()).await;
    assert!(code.is_success(), "{code}");
    assert_eq!(ada.send("POST", "/music/choir", Value::Null).await.0, StatusCode::OK);
    assert_eq!((count(&ada).await, ada.count(&documents).await), (2, 2));
    running.server.stop().await.unwrap();
    drop(ada);
    drop(running);
    remove(&folder).await;
}
