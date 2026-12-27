// SPDX-License-Identifier: AGPL-3.0-or-later
//! The server itself: its first setup, organisations apart, a restart, one process for a database.

mod common;

use std::sync::LazyLock;

use aktujo_server::{First, Program, Server, ServerError, set_up};
use aktujo_service::NewFile;
use axum::http::StatusCode;
use common::{Place, blocking};
use kernoid_db::{Collection, Field, Isolation, Object, Part, Step};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

#[tokio::test(flavor = "multi_thread")]
async fn set_up_once_and_signed_in() {
    let Some(place) = Place::new().await else { return };
    let first = First { organisation: "One".into(), administrator: "ada@one.example".into(), name: None };
    let made = set_up(&place.settings(), first.clone()).await.unwrap();
    assert!(made.created);
    let link = made.link.unwrap();
    assert!(link.starts_with("https://docs.example.org/login/password#"), "{link}");
    let again = set_up(&place.settings(), first).await.unwrap();
    assert!(!again.created && again.link.is_none());

    let running = place.server().await;
    assert_eq!(running.send("GET", "/v1/sessions/current", "", Value::Null).await.0, StatusCode::UNAUTHORIZED);
    let identity = &running.server.kernoid().unwrap().state().identity;
    let address = kernoid_accounts::Address::parse("ada@one.example").unwrap();
    let ada = identity.account_by_address(&address).await.unwrap().unwrap().id;
    identity.set_password(ada, common::PASSWORD, "test").await.unwrap();
    running.sign_in("ada@one.example").await;
    running.server.stop().await.unwrap();
    place.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn organisations_are_apart_and_there_after_a_restart() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let (one, two) = (running.first().await, running.organisation("Two", "two.example").await);
    let first = running.server.organisations().get(&one.to_string()).await.unwrap();
    let second = running.server.organisations().get(&two.to_string()).await.unwrap();
    assert!(running.server.organisations().get(&uuid::Uuid::new_v4().to_string()).await.is_err(), "no such tenant");

    let founded = first.clone();
    let scan = vec![b'p'; 3 << 20];
    let kept = scan.clone();
    let (space, document) = blocking(move || {
        let space = founded.found_space("Library").unwrap();
        let file = NewFile { name: "waltz.txt", media_type: "text/plain", bytes: &kept };
        let document = founded.lock().add_document(&space, file).unwrap().document;
        founded.syncer().wake();
        (space, document)
    })
    .await;
    let (found, apart) = (space.clone(), second.clone());
    blocking(move || {
        assert!(apart.lock().spaces().unwrap().is_empty() && apart.lock().document(&found, &document).is_err())
    })
    .await;

    // A second process is not let in while this one works.
    let settings = place.settings();
    let other = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        Server::start_with(settings, Program::new().in_process(), CancellationToken::new()),
    );
    assert!(other.await.is_err(), "it waits");
    drop((first, second));
    running.server.stop().await.unwrap();
    drop(running);

    let running = place.start().await;
    let again = running.server.organisations().get(&one.to_string()).await.unwrap();
    blocking(move || {
        let workspace = again.lock();
        assert_eq!(workspace.spaces().unwrap()[0].name.as_deref(), Some("Library"));
        let document = &workspace.documents(&space).unwrap()[0];
        assert_eq!(workspace.original(&document.current().original.hash).unwrap(), scan);
    })
    .await;
    running.server.stop().await.unwrap();

    // Without the server's key nothing opens; no new one is made in its place.
    std::fs::rename(place.folder.join("key"), place.folder.join("lost")).unwrap();
    assert!(matches!(
        Server::start_with(place.settings(), Program::new().in_process(), CancellationToken::new()).await,
        Err(ServerError::Key(_))
    ));
    place.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_was_replaced_writes_nothing_more() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let organisation = running.server.organisations().get(&running.first().await.to_string()).await.unwrap();
    let founding = organisation.clone();
    let space = blocking(move || founding.found_space("Library").unwrap()).await;

    replace(&place).await;
    let (late, there) = (organisation.clone(), space.clone());
    blocking(move || {
        let file = NewFile { name: "late.txt", media_type: "text/plain", bytes: b"late" };
        assert!(late.lock().add_document(&there, file).is_err());
        assert!(late.found_space("Late").is_err());
    })
    .await;
    drop(organisation);
    running.server.stop().await.unwrap();
    drop(running);
    // The other one's lease was not given back.
    assert_eq!(place.execute("DELETE FROM aktujo.aktujo_process").await, 2);

    let running = place.start().await;
    let organisation = running.server.organisations().get(&running.first().await.to_string()).await.unwrap();
    blocking(move || {
        let workspace = organisation.lock();
        assert_eq!(workspace.spaces().unwrap().len(), 1);
        assert!(workspace.documents(&space).unwrap().is_empty());
    })
    .await;
    running.server.stop().await.unwrap();
    place.remove().await;
}

static NOTES: LazyLock<Part> = LazyLock::new(|| {
    let notes = Collection::new("music_notes").field(Field::text("note").max(100)).key(&["note"]);
    Part::declare("music", vec![vec![Step::Create(notes)]]).unwrap()
});

/// Another process takes the database, as if this one had slept while its lease ended.
async fn replace(place: &Place) {
    let taken = format!("UPDATE aktujo.aktujo_process SET holder = '{}'", uuid::Uuid::new_v4());
    // The lease, and who may write.
    assert_eq!(place.execute(&taken).await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transaction_begun_before_the_server_was_replaced_is_not_committed() {
    let Some(place) = Place::new().await else { return };
    let running = place.server_with(Program::new().tables(&NOTES)).await;
    let db = running.server.organisations().db().clone();
    let notes = NOTES.of("music_notes");
    let note = |note: &str| Object::new().set("note", note);
    let mut kept = db.begin(Isolation::Locked).await.unwrap();
    kept.insert(notes, note("kept")).await.unwrap();
    kept.commit().await.unwrap();

    let mut locked = db.begin(Isolation::Locked).await.unwrap();
    locked.insert(notes, note("locked")).await.unwrap();
    let mut serializable = db.begin(Isolation::Serializable).await.unwrap();
    serializable.insert(notes, note("serializable")).await.unwrap();
    replace(&place).await;
    assert!(serializable.commit().await.is_err());
    assert!(locked.commit().await.is_err());
    let there = db.find(notes.all()).await.unwrap();
    assert_eq!(there.iter().map(|row| row.get::<String>("note").unwrap()).collect::<Vec<_>>(), ["kept"]);
    running.server.stop().await.unwrap();
    place.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_committed_after_a_server_was_replaced_while_many_write() {
    let Some(place) = Place::new().await else { return };
    let running = place.server_with(Program::new().tables(&NOTES)).await;
    let db = running.server.organisations().db().clone();
    let writers: Vec<_> = (0..8)
        .map(|writer| {
            let db = db.clone();
            tokio::spawn(async move {
                for n in 0..100_000 {
                    let note = Object::new().set("note", format!("{writer} {n}"));
                    if db.insert(NOTES.of("music_notes"), note).await.is_err() {
                        return n;
                    }
                }
                panic!("never refused");
            })
        })
        .collect();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    replace(&place).await;
    // What the next process would see the moment it has the database …
    let seen = db.count(NOTES.of("music_notes").all(), u32::MAX).await.unwrap();
    let mut written = 0;
    for writer in writers {
        written += writer.await.unwrap();
    }
    // … is all there ever is.
    assert!(seen > 0);
    assert_eq!((seen, db.count(NOTES.of("music_notes").all(), u32::MAX).await.unwrap()), (written, written));
    running.server.stop().await.unwrap();
    place.remove().await;
}
