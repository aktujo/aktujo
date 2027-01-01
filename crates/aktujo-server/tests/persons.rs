// SPDX-License-Identifier: AGPL-3.0-or-later
//! Accounts in spaces: two in one, one deleted, one that takes along what is kept of it, and a deleted organisation.

mod common;

use aktujo_server::{Account, Left, Organisation, ServerError};
use aktujo_service::{ADMIN, Adding, AppError, Audience, Leaving, NewFile, Owner, USER};
use axum::http::StatusCode;
use common::{Place, blocking, delete, until};
use serde_json::{Value, json};

fn account(id: impl ToString, name: &str) -> Account {
    Account { id: id.to_string(), name: name.into(), address: format!("{}@one.example", name.to_lowercase()) }
}

fn file(bytes: &'static [u8]) -> NewFile<'static> {
    NewFile { name: "note.txt", media_type: "text/plain", bytes }
}

fn names(organisation: &Organisation, asker: &Account, space: &aktujo_service::SpaceId) -> Vec<String> {
    let members = organisation.act_as(asker).unwrap().members(space).unwrap();
    members.into_iter().filter_map(|member| member.name).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn two_accounts_in_one_space_and_one_is_deleted() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let tenant = running.first().await;
    let token = running.sign_in("ada@one.example").await;
    let (_, me) = running.send("GET", "/v1/sessions/current", &token, Value::Null).await;
    let ada =
        account(me["account"]["id"].as_str().or(me["account_id"].as_str()).unwrap_or_else(|| panic!("{me}")), "Ada");
    let bob = account(running.account(tenant, "bob@one.example", "Bob").await, "Bob");
    let organisation = running.server.organisations().get(&tenant.to_string()).await.unwrap();

    let (at, a, b) = (organisation.clone(), ada.clone(), bob.clone());
    let (library, alone) = blocking(move || {
        let library = at.found_for(&a, "Library").unwrap();
        assert!(at.act_as(&b).unwrap().spaces().unwrap().is_empty(), "not Bob's");
        assert!(matches!(at.add(&b, &library, &b, ADMIN), Err(ServerError::Workspace(AppError::NotFound(_)))));
        at.add(&a, &library, &b, USER).unwrap();
        assert!(matches!(at.add(&a, &library, &b, USER), Err(ServerError::Already)));
        assert!(matches!(at.add(&b, &library, &a, USER), Err(ServerError::Already)));

        let private = |owner| Adding {
            owner: Some(Owner::Person(owner)),
            audience: Some(Audience::private()),
            folder: None,
            skip_reading: false,
        };
        let person = at.persons(&b.id).unwrap()[&library].clone();
        let mut as_bob = at.act_as(&b).unwrap();
        as_bob.add_document_as(&library, file(b"Bob's diary"), private(person)).unwrap();
        let shared = Adding { owner: Some(Owner::Space), ..Adding::default() };
        as_bob.add_document_as(&library, file(b"minutes"), shared).unwrap();
        drop(as_bob);
        assert_eq!(at.act_as(&a).unwrap().documents(&library).unwrap().len(), 1);
        assert_eq!(at.act_as(&b).unwrap().documents(&library).unwrap().len(), 2);

        // Bob's name is the account's, now and later.
        let renamed = Account { name: "Robert".into(), ..b.clone() };
        drop(at.act_as(&renamed).unwrap());
        assert!(names(&at, &a, &library).contains(&"Robert".to_owned()));

        // A space Ada is in alone, and one of Bob's in which Ada is.
        let alone = at.found_for(&b, "Bob alone").unwrap();
        at.act_as(&b).unwrap().add_document(&alone, file(b"nobody else's")).unwrap();
        assert_eq!((at.sole_admin_of(&a.id).unwrap(), at.sole_admin_of(&b.id).unwrap()), (1, 0));
        (library, alone)
    })
    .await;
    // The thread that synchronises reaches the relay too.
    let (at, space) = (organisation.clone(), library.clone());
    until("synchronising in the background", async || {
        let (at, space) = (at.clone(), space.clone());
        at.syncer().wake();
        blocking(move || {
            let spaces = at.lock().spaces().unwrap();
            spaces.iter().any(|s| s.id == space && s.synced.as_ref().is_some_and(|synced| synced.problem.is_none()))
        })
        .await
    })
    .await;

    // What is kept of Bob, for him to have.
    let asked = json!({"kind": "export", "account": bob.id});
    let (status, asked) = running.send("POST", "/v1/privacy/requests", &token, asked).await;
    assert!(status.is_success(), "{status} {asked}");
    let request = format!("/v1/privacy/requests/{}", asked["id"].as_str().unwrap());
    until("Bob's export", async || running.send("GET", &request, &token, Value::Null).await.1["state"] == "done").await;
    let (status, archive) = running.send_bytes("GET", &format!("{request}/export"), &token, "", Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    let entries: Vec<_> = [&library, &alone].map(|space| format!("aktujo/{space}/space.json")).into();
    let holds = |name: &str| archive.windows(name.len()).any(|bytes| bytes == name.as_bytes());
    assert!(entries.iter().all(|name| holds(name)), "{entries:?} in an archive of {} bytes", archive.len());

    // Ada is the only admin of a space Bob is in: she cannot be forgotten before someone else is.
    let refused = json!({"kind": "erase", "account": ada.id});
    let (status, answer) = running.send("POST", "/v1/privacy/requests", &token, refused).await;
    assert!(status.is_client_error(), "{status} {answer}");

    delete(&running, &token, &bob.id).await;
    let (at, b) = (organisation.clone(), bob.id.clone());
    until("Bob's erasure", async || {
        let (at, b) = (at.clone(), b.clone());
        blocking(move || at.persons(&b).unwrap().is_empty()).await
    })
    .await;
    let (at, a) = (organisation.clone(), ada.clone());
    blocking(move || {
        assert_eq!(names(&at, &a, &library).len(), 2, "Ada and the server");
        assert!(!at.lock().has_space(&alone), "nobody is left in it");
        assert_eq!(at.lock().documents(&library).unwrap().len(), 1, "the diary is gone, the minutes stay");
        assert_eq!(at.lock().conflicts(&library).unwrap(), Vec::<String>::new());
    })
    .await;
    running.server.stop().await.unwrap();
    place.remove().await;
}

/// An erasure that waits for changes nobody sees yet is an administrator's to confirm.
#[tokio::test(flavor = "multi_thread")]
async fn an_administrator_confirms_an_erasure_that_waits() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let token = running.sign_in("ada@one.example").await;
    let tenant = running.first().await;
    let organisation = running.server.organisations().get(&tenant.to_string()).await.unwrap();
    let bob = account(running.account(tenant, "bob@one.example", "Bob").await, "Bob");
    running.account(tenant, "cleo@one.example", "Cleo").await;
    let cleo = running.sign_in("cleo@one.example").await;
    let (at, b) = (organisation.clone(), bob.clone());
    let space = blocking(move || {
        let space = at.found_for(&b, "Bob alone").unwrap();
        at.lock().arrives_ahead(&space, None, 365 * 24 * 60 * 60 * 1000).unwrap();
        space
    })
    .await;
    let erasures = "/aktujo/api/v1/erasures";
    assert_eq!(running.send("GET", erasures, &token, Value::Null).await, (StatusCode::OK, json!([])));

    delete(&running, &token, &bob.id).await;
    let mut waiting = Value::Null;
    until("Bob's erasure waiting", async || {
        waiting = running.send("GET", erasures, &token, Value::Null).await.1;
        waiting.as_array().is_some_and(|all| !all.is_empty())
    })
    .await;
    assert_eq!((&waiting[0]["account"], &waiting[0]["space"]), (&json!(bob.id), &json!(space.to_string())));
    assert_eq!(waiting[0]["held_back"]["changes"], 1);

    let path = format!("{erasures}/{}/{space}", bob.id);
    let code = waiting[0]["held_back"]["code"].as_str().unwrap();
    let confirm = format!("{path}?confirmed={code}");
    for (method, path) in [("GET", erasures), ("POST", &confirm)] {
        assert_eq!(running.send(method, path, &cleo, Value::Null).await.0, StatusCode::FORBIDDEN, "{method}");
    }
    let (status, problem) = running.send("POST", &path, &token, Value::Null).await;
    assert_eq!((status, &problem["held_back"]), (StatusCode::CONFLICT, &waiting[0]["held_back"]), "{problem}");
    assert_eq!(running.send("POST", &confirm, &token, Value::Null).await.0, StatusCode::NO_CONTENT);
    assert_eq!(running.send("POST", &confirm, &token, Value::Null).await.0, StatusCode::NOT_FOUND, "it is done");
    assert_eq!(running.send("GET", erasures, &token, Value::Null).await.1, json!([]));
    let (at, gone) = (organisation.clone(), space.clone());
    assert!(!blocking(move || at.lock().has_space(&gone)).await);

    // What kernoid looks at again with its next run finds nothing left to do.
    let b = bob.id.clone();
    let left = blocking(move || organisation.erase(&b, true).unwrap()).await;
    assert_eq!(left, Left::default());
    running.server.stop().await.unwrap();
    place.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn many_accounts_at_once_or_none() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let tenant = running.first().await;
    let mut accounts = Vec::new();
    for name in ["Ada", "Bob", "Cleo", "Dan"] {
        let address = format!("{}2@one.example", name.to_lowercase());
        accounts.push(account(running.account(tenant, &address, name).await, name));
    }
    let organisation = running.server.organisations().get(&tenant.to_string()).await.unwrap();
    blocking(move || {
        let [ada, bob, cleo, dan] = accounts.try_into().unwrap();
        let space = organisation.found_for(&ada, "Library").unwrap();
        let of = |account: &Account, role: &str| (account.clone(), role.to_owned());
        let there = || -> Vec<_> {
            let members = organisation.members(&space).unwrap();
            let mut there: Vec<_> = members.into_iter().map(|(of, m)| (of, m.name.unwrap(), m.role)).collect();
            there.sort();
            there
        };
        let person = organisation.add(&ada, &space, &bob, USER).unwrap();
        let before = there();
        assert_eq!(before.len(), 2, "not the server");

        // One is there already, one is named twice, one gets a role there is not.
        let wrong = [of(&cleo, USER), of(&bob, USER), of(&cleo, ADMIN), of(&dan, "boss")];
        let Err(ServerError::NotAdded(refused)) = organisation.add_all(&ada, &space, &wrong) else { panic!() };
        assert_eq!(refused.iter().map(|(place, _)| *place).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(matches!(refused[0].1, ServerError::Already) && matches!(refused[1].1, ServerError::Already));
        assert!(matches!(refused[2].1, ServerError::Workspace(AppError::NotFound(_))), "{:?}", refused[2].1);
        let new = [of(&cleo, USER), of(&dan, ADMIN)];
        let not_allowed = organisation.add_all(&bob, &space, &new);
        assert!(matches!(not_allowed, Err(ServerError::Workspace(AppError::NotAllowed(_)))), "a user adds nobody");
        let nosy = organisation.add_all(&bob, &space, &[of(&ada, USER)]);
        assert!(matches!(nosy, Err(ServerError::Workspace(AppError::NotAllowed(_)))), "nor learns who is there");
        assert_eq!(there(), before);

        // Bob left, but is still noted here.
        organisation.lock().erase_person(&space, &person).unwrap();
        let added = organisation.add_all(&ada, &space, &[of(&dan, ADMIN), of(&bob, USER), of(&cleo, USER)]).unwrap();
        for (account, person) in [&dan, &bob, &cleo].into_iter().zip(&added) {
            assert_eq!(organisation.persons(&account.id).unwrap()[&space], *person, "{}", account.name);
        }
        let mut expected = [(&ada, ADMIN), (&bob, USER), (&cleo, USER), (&dan, ADMIN)]
            .map(|(account, role)| (Some(account.id.clone()), account.name.clone(), role.to_owned()));
        expected.sort();
        assert_eq!(there(), expected);
    })
    .await;
    running.server.stop().await.unwrap();
    place.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_a_space_and_locked_documents() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let tenant = running.first().await;
    let ada = account(running.account(tenant, "ada2@one.example", "Ada").await, "Ada");
    let bob = account(running.account(tenant, "bob@one.example", "Bob").await, "Bob");
    let organisation = running.server.organisations().get(&tenant.to_string()).await.unwrap();
    blocking(move || {
        let space = organisation.found_for(&ada, "Library").unwrap();
        let person = organisation.add(&ada, &space, &bob, USER).unwrap();
        let own = organisation.persons(&ada.id).unwrap()[&space].clone();
        assert!(organisation.remove(&bob, &space, &own, Leaving::ToSpace).is_err(), "a user removes nobody");
        assert!(organisation.remove(&ada, &space, &own, Leaving::ToSpace).is_err(), "nor an admin themselves");
        organisation.remove(&ada, &space, &person, Leaving::ToSpace).unwrap();
        assert!(organisation.act_as(&bob).unwrap().spaces().unwrap().is_empty());
        let again = organisation.add(&ada, &space, &bob, USER).unwrap();
        assert_ne!(again, person, "a new pseudonym");
        organisation.remove(&ada, &space, &again, Leaving::Erase).unwrap();

        // What is locked keeps the space, and the note of who was in it.
        let mut as_ada = organisation.act_as(&ada).unwrap();
        let document = as_ada.add_document(&space, file(b"a receipt")).unwrap().document;
        as_ada.lock(&space, &document, "kept ten years", None).unwrap();
        drop(as_ada);
        for _ in 0..2 {
            assert_eq!(organisation.erase(&ada.id, true).unwrap().locked, 1);
        }
        assert!(organisation.lock().has_space(&space));

        // So does a space with changes that are not shown yet, and a document of theirs such changes are about: until then, or
        // until somebody confirms it. Who is erased is out of the space all the same.
        let year = 365 * 24 * 60 * 60 * 1000;
        let other = organisation.found_for(&ada, "Archive").unwrap();
        organisation.add(&ada, &other, &bob, USER).unwrap();
        organisation.lock().arrives_ahead(&other, None, year).unwrap();
        let theirs = |title: &str| {
            let person = organisation.persons(&bob.id).unwrap()[&other].clone();
            let mut workspace = organisation.act_as(&bob).unwrap();
            let file = NewFile { name: title, media_type: "text/plain", bytes: title.as_bytes() };
            let document = workspace.add_document(&other, file).unwrap().document;
            workspace.set_owner(&other, &document, Owner::Person(person)).unwrap();
            document
        };
        let (note, letter) = (theirs("Note"), theirs("Letter"));
        organisation.lock().arrives_ahead(&other, Some(&note), year).unwrap();
        assert!(organisation.erasures_waiting().unwrap().is_empty());
        for _ in 0..2 {
            let left = organisation.erase(&bob.id, true).unwrap();
            assert_eq!((left.locked, left.waiting, left.until > 0), (0, 1, true));
            assert!(organisation.persons(&bob.id).unwrap().contains_key(&other), "asking again finds it");
            assert!(organisation.lock().document(&other, &letter).is_err());
            assert!(organisation.lock().document(&other, &note).is_ok());
        }
        let waiting = organisation.erasures_waiting().unwrap();
        assert_eq!((waiting.len(), &waiting[0].account, waiting[0].held_back.changes), (1, &bob.id, 1));
        assert!(organisation.erase_confirmed(&bob.id, &other, "wrong").is_err());
        assert!(
            organisation.erase_confirmed(&ada.id, &other, &waiting[0].held_back.code).is_err(),
            "nobody erases Ada"
        );
        organisation.erase_confirmed(&bob.id, &other, &waiting[0].held_back.code).unwrap();
        assert!(organisation.lock().document(&other, &note).is_err());
        assert_eq!(organisation.erase(&bob.id, true).unwrap(), Left::default(), "nothing is left to do");

        // The last one of a space: it is removed when everything in it is shown, or that is confirmed.
        let left = organisation.erase(&ada.id, true).unwrap();
        assert_eq!((left.locked, left.waiting), (1, 1));
        let waiting = organisation.erasures_waiting().unwrap();
        assert_eq!((waiting.len(), &waiting[0].space, waiting[0].held_back.changes), (1, &other, 1));
        assert!(organisation.lock().has_space(&other));
        organisation.erase_confirmed(&ada.id, &other, &waiting[0].held_back.code).unwrap();
        assert!(!organisation.lock().has_space(&other));

        assert_eq!(organisation.erase(&ada.id, false).unwrap().locked, 0);
        assert!(!organisation.lock().has_space(&space) && organisation.persons(&ada.id).unwrap().is_empty());
    })
    .await;
    running.server.stop().await.unwrap();
    place.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_organisation_leaves_nothing() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let token = running.sign_in("ada@one.example").await;
    let tenant = running.organisation("Two", "two.example").await;
    let cleo = account(running.account(tenant, "cleo@two.example", "Cleo").await, "Cleo");
    let organisations = running.server.organisations().clone();
    let organisation = organisations.get(&tenant.to_string()).await.unwrap();
    let asker = cleo.clone();
    blocking(move || {
        let space = organisation.found_for(&asker, "Library").unwrap();
        let document = organisation.act_as(&asker).unwrap().add_document(&space, file(b"a receipt")).unwrap().document;
        organisation.act_as(&asker).unwrap().lock(&space, &document, "kept ten years", None).unwrap();
    })
    .await;

    let path = format!("/v1/instance/tenants/{tenant}");
    let (status, answer) = running.send("PATCH", &path, &token, json!({"active": false})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    // Whoever asks for it meanwhile finds it or does not; nobody makes it again, and nobody gets an error.
    let asking = {
        let (organisations, name) = (organisations.clone(), tenant.to_string());
        tokio::spawn(async move { while organisations.known(&name).await.unwrap().is_some() {} })
    };
    let (status, answer) = running.send("DELETE", &format!("{path}?with_content=true"), &token, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    tokio::time::timeout(std::time::Duration::from_secs(30), asking).await.expect("it is gone in time").unwrap();
    let pool = running.server.kernoid().unwrap().state().db.clone();
    until("the organisation's erasure", async || organisations.known(&tenant.to_string()).await.unwrap().is_none())
        .await;
    for table in ["aktujo_persons", "relay_spaces", "node_spaces"] {
        let count = sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}"));
        assert_eq!(sqlx::query_scalar::<_, i64>(count).fetch_one(&pool).await.unwrap(), 0, "{table}");
    }
    assert!(organisations.get(&tenant.to_string()).await.is_err(), "not made again");
    running.server.stop().await.unwrap();
    place.remove().await;
}
