// SPDX-License-Identifier: AGPL-3.0-or-later
//! A program built on the server: its routes, tables, jobs, holder, recogniser and web app beside – or in place of –
//! aktujo's.

mod common;

use std::sync::{Arc, LazyLock};

use aktujo_extract::Extraction;
use aktujo_rules::{Found, Guess, Recogniser, Recognition};
use aktujo_server::{Brand, Caller, Organisations, Program};
use aktujo_service::{Kind, NewFile, Reader, Value as Known};
use axum::{
    Json, Router,
    body::Bytes,
    extract::DefaultBodyLimit,
    http::{StatusCode, header},
    routing::{get, post},
};
use common::{HOST, Place, Running, delete, until};
use kernoid_db::{Collection, Field, Object, Part, Step, op::is};
use kernoid_platform::{
    jobs::{
        kernoid_jobs::{NewJob, Outcome},
        worker::{Handlers, JobContext},
    },
    privacy::kernoid_privacy::holder::{
        ArchiveWriter, BoxFuture, DataKind, Erased, Holder, HolderError, Location, Scope, Subject,
    },
};
use serde_json::{Value, json};
use tower::ServiceExt;

/// What each account plays, and what the program noted.
static TABLES: LazyLock<Part> = LazyLock::new(|| {
    let players = Collection::new("music_players")
        .field(Field::text("account").max(100))
        .field(Field::text("instrument").max(100))
        .key(&["account"]);
    let notes = Collection::new("music_notes").field(Field::text("note").max(200)).key(&["note"]);
    Part::declare("music", vec![vec![Step::Create(players), Step::Create(notes)]]).unwrap()
});

async fn note(organisations: &Organisations, note: String) {
    organisations.db().put(TABLES.of("music_notes"), Object::new().set("note", note)).await.unwrap();
}

async fn noted(organisations: &Organisations, note: &str) -> bool {
    organisations.db().get(TABLES.of("music_notes").at([note])).await.unwrap().is_some()
}

struct Players(Arc<Organisations>);

impl Holder for Players {
    fn name(&self) -> &str {
        "music"
    }

    fn inventory(&self) -> Vec<DataKind> {
        let words = |text: &str| text.to_owned();
        vec![DataKind {
            kind: words("music.player"),
            purpose: words("who gets which part"),
            basis: words("the use of the service"),
            location: Location::Server,
            retention: words("until the account is deleted"),
        }]
    }

    fn objects<'a>(
        &'a self,
        _: &'a Subject,
        _: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<(String, String)>, HolderError>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }

    fn export<'a>(
        &'a self,
        subject: &'a Subject,
        out: &'a mut dyn ArchiveWriter,
    ) -> BoxFuture<'a, Result<(), HolderError>> {
        Box::pin(async move {
            let rows = self.0.db().find(TABLES.of("music_players").all().when(is("account", subject.id.as_str())));
            for row in rows.await.map_err(HolderError::new)? {
                let instrument: String = row.get("instrument").map_err(HolderError::new)?;
                out.entry("instrument.txt", instrument.as_bytes()).map_err(HolderError::new)?;
            }
            Ok(())
        })
    }

    fn erase<'a>(&'a self, subject: &'a Subject, _: &'a Scope) -> BoxFuture<'a, Result<Erased, HolderError>> {
        Box::pin(async move {
            let organisation = self.0.get(&subject.owner).await?;
            let account = subject.id.clone();
            let persons = tokio::task::spawn_blocking(move || organisation.persons(&account));
            let spaces = persons.await.map_err(HolderError::new)??.len();
            note(&self.0, format!("erased from {spaces}")).await;
            let gone = self.0.db().remove(TABLES.of("music_players").at([subject.id.as_str()])).await;
            gone.map_err(HolderError::new)?;
            Ok(Erased { erased: vec!["music.player".into()], held: Vec::new() })
        })
    }

    fn restrict<'a>(&'a self, _: &'a Subject, _: bool) -> BoxFuture<'a, Result<(), HolderError>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// Takes everything for a part of the flute, whatever stands in it.
struct Parts;

impl Recogniser for Parts {
    fn recognise(&self, _: &[Kind], _: &Extraction, _: Option<&str>) -> Recognition {
        let part = Guess { kind: "part".into(), score: 10.0, confidence: 1.0 };
        let (key, rule) = ("instrument".into(), "music.instrument".into());
        let flute = Found { key, value: Known::Text("Flute".into()), confidence: 1.0, rule, page: 0, line: 0 };
        Recognition { kind: Some(part), kinds: Vec::new(), fields: vec![flute] }
    }
}

fn program() -> Program {
    let counting = |organisations: &Arc<Organisations>| {
        let organisations = organisations.clone();
        Handlers::new().on("music.count", move |_: JobContext, asked: Value| {
            let organisations = organisations.clone();
            async move {
                let organisation = organisations.get(asked["organisation"].as_str().unwrap()).await.unwrap();
                let count = tokio::task::spawn_blocking(move || organisation.lock().spaces().unwrap().len());
                note(&organisations, format!("counted {}", count.await.unwrap())).await;
                Outcome::Done
            }
        })
    };
    Program::new()
        .tables(&TABLES)
        .jobs(counting)
        .holder(|organisations| Arc::new(Players(organisations.clone())))
        .reader(Reader::text_layer().with_recogniser(Box::new(Parts)))
        .web_app("/music/")
        .brand(Brand::new("Music School").unwrap())
}

/// Adds a file to the space `Library` as whoever asks, and founds it if it is not there.
async fn add(caller: Caller, file: Bytes) -> aktujo_server::Result<(StatusCode, Json<Value>)> {
    let organisation = caller.organisation.clone();
    let account = caller.account.clone();
    let found = caller.act(|workspace| Ok(workspace.spaces()?.into_iter().next().map(|space| space.id))).await?;
    let space = match found {
        Some(space) => space,
        None => common::blocking(move || organisation.found_for(&account, "Library")).await?,
    };
    let added = caller.act(move |workspace| {
        let file = NewFile { name: "waltz.pdf", media_type: "application/pdf", bytes: &file };
        let document = workspace.add_document(&space, file)?.document;
        Ok(json!({"space": space.to_string(), "document": document.to_string()}))
    });
    let added = added.await?;
    caller.organisation.worker().wake();
    Ok((StatusCode::CREATED, Json(added)))
}

fn routes() -> (Router, Router) {
    let quick = Router::new()
        .route("/music/", get(async || "the program's"))
        .route("/music/api/me", get(async |caller: Caller| caller.account.name))
        .route("/music/api/files", post(add));
    // The same, for large ones.
    let transfers = Router::new().route("/music/api/scans", post(add)).layer(DefaultBodyLimit::max(8 << 20));
    (quick, transfers)
}

/// A page with a line of text, and `more` bytes of nothing.
fn pdf(more: usize) -> Vec<u8> {
    let content = "BT /F1 18 Tf 72 720 Td (Waltz) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> \
         >>"
        .to_owned(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        format!("<< /Length {more} >>\nstream\n{}\nendstream", "x".repeat(more)),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{object}\nendobj\n", i + 1).bytes());
    }
    let at = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    offsets.iter().for_each(|offset| out.extend(format!("{offset:010} 00000 n \n").bytes()));
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{at}\n%%EOF\n", objects.len() + 1).bytes());
    out
}

async fn leads_to(running: &Running, path: &str) -> (StatusCode, String) {
    let request = axum::http::Request::get(path).header("host", HOST).body(axum::body::Body::empty()).unwrap();
    let answer = running.app.clone().oneshot(request).await.unwrap();
    let location = answer.headers().get(header::LOCATION).map(|to| to.to_str().unwrap().to_owned());
    (answer.status(), location.unwrap_or_default())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_with_everything_of_its_own() {
    let Some(place) = Place::new().await else { return };
    let mut running = place.server_with(program()).await;
    let (quick, transfers) = routes();
    running.app = running.server.router_with(quick, transfers);
    let organisations = running.server.organisations().clone();
    let tenant = running.first().await;
    let bob = running.account(tenant, "bob@one.example", "Bob").await.to_string();
    let ada = running.sign_in("ada@one.example").await;
    let token = running.sign_in("bob@one.example").await;

    // Its web app is there for all, aktujo's is not; what else aktujo has is.
    let there = StatusCode::TEMPORARY_REDIRECT;
    assert_eq!(leads_to(&running, "/").await, (there, "/music/".into()));
    assert_eq!(leads_to(&running, "/aktujo/sign-in").await, (there, "/login/account?next=/music/".into()));
    assert_eq!(leads_to(&running, "/music/").await.0, StatusCode::OK);
    for gone in ["/aktujo", "/aktujo/", "/aktujo/index.html"] {
        assert_eq!(leads_to(&running, gone).await.0, StatusCode::NOT_FOUND, "{gone}");
    }
    assert_eq!(running.send("GET", "/aktujo/api/v1/spaces", &ada, Value::Null).await.0, StatusCode::OK);
    assert_eq!(leads_to(&running, "/healthz").await.0, StatusCode::OK, "kernoid's");

    // People sign in to the program, not to kernoid.
    let (status, page) = running.send_bytes("GET", "/login/", "", "", Vec::new()).await;
    let page = String::from_utf8(page).unwrap();
    assert!(status == StatusCode::OK && page.contains("Music School"), "{status} {page}");

    // Its routes know who asks, and answer nobody else.
    let me = async |token: &str| running.send_bytes("GET", "/music/api/me", token, "", Vec::new()).await;
    assert_eq!(me("").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(me(&token).await, (StatusCode::OK, b"Bob".to_vec()));
    let upload = async |path: &str, token: &str, file: Vec<u8>| {
        let (status, answer) = running.send_bytes("POST", path, token, "application/pdf", file).await;
        (status, serde_json::from_slice::<Value>(&answer).unwrap_or_default())
    };
    assert_eq!(upload("/music/api/scans", "", pdf(0)).await.0, StatusCode::UNAUTHORIZED);
    let large = pdf(3 << 20);
    assert_eq!(upload("/music/api/files", &token, large.clone()).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    let (status, added) = upload("/music/api/scans", &token, large).await;
    assert_eq!(status, StatusCode::CREATED, "{added}");

    // What it adds is Bob's, in aktujo's API as well, and read by the program's own code.
    let space = format!("/aktujo/api/v1/spaces/{}", added["space"].as_str().unwrap());
    let (status, kind) = running.send("POST", &format!("{space}/kinds"), &token, json!({"name": "Part"})).await;
    assert_eq!((status, &kind["id"]), (StatusCode::OK, &json!("part")));
    let instrument = json!([{"key": "instrument", "name": "Instrument", "type": "text"}]);
    let kind = json!({"id": "part", "name": "Part", "fields": instrument, "title": [["instrument"]]});
    let (status, kind) = running.send("PUT", &format!("{space}/kinds/part"), &token, kind).await;
    assert_eq!(status, StatusCode::OK, "{kind}");
    let document = format!("{space}/documents/{}", added["document"].as_str().unwrap());
    until("recognising", async || {
        let (status, seen) = running.send("GET", &document, &token, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{seen}");
        seen["kind_suggestion"] == "part" && seen["title_suggestion"] == "Part · Flute"
    })
    .await;
    assert_eq!(running.send("GET", &document, &ada, Value::Null).await.0, StatusCode::NOT_FOUND, "not Ada's");

    // Its jobs run in kernoid's worker, and work on the organisations.
    let job = NewJob::new("music.count", json!({"organisation": tenant.to_string()}));
    running.server.kernoid().unwrap().queue().add_now(job).await.unwrap();
    until("the job", async || noted(&organisations, "counted 1").await).await;

    // What it keeps of Bob is in his export, and goes with his account – while it is known who he was in the spaces.
    let player = Object::new().set("account", bob.as_str()).set("instrument", "second clarinet");
    organisations.db().insert(TABLES.of("music_players"), player).await.unwrap();
    let asked = json!({"kind": "export", "account": bob});
    let (status, asked) = running.send("POST", "/v1/privacy/requests", &ada, asked).await;
    assert!(status.is_success(), "{status} {asked}");
    let request = format!("/v1/privacy/requests/{}", asked["id"].as_str().unwrap());
    until("Bob's export", async || running.send("GET", &request, &ada, Value::Null).await.1["state"] == "done").await;
    let (_, archive) = running.send_bytes("GET", &format!("{request}/export"), &ada, "", Vec::new()).await;
    let holds = |name: &str| archive.windows(name.len()).any(|bytes| bytes == name.as_bytes());
    assert!(holds("music/instrument.txt") && holds("aktujo/"), "an archive of {} bytes", archive.len());
    delete(&running, &ada, &bob).await;
    until("Bob's erasure", async || {
        organisations.db().get(TABLES.of("music_players").at([bob.as_str()])).await.unwrap().is_none()
    })
    .await;
    assert!(noted(&organisations, "erased from 1").await, "asked before aktujo forgot his person");
    running.server.stop().await.unwrap();
    place.remove().await;
}
