// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a change and a new document cost in a space of many documents, on a server that reads and synchronises beside
//! it. Not a test of right or wrong but a measurement, run by hand, with a PostgreSQL as for the others (`common`):
//!
//! ```sh
//! AKTUJO_SIZES=100,1000 cargo test --release -p aktujo-server --test size -- --ignored --nocapture
//! ```

mod common;

use std::time::{Duration, Instant};

use aktujo_server::Organisation;
use aktujo_service::{NewFile, ReadState, SpaceId};
use axum::http::StatusCode;
use common::{Place, Running, blocking};
use serde_json::json;

const API: &str = "/aktujo/api/v1";
/// How long each thing is done again and again.
const EACH: Duration = Duration::from_secs(20);

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn a_space_that_grows() {
    let Some(place) = Place::new().await else { return };
    let running = place.server().await;
    let ada = running.sign_in("ada@one.example").await;
    let organisation = running.server.organisations().get(&running.first().await.to_string()).await.unwrap();
    let (status, space) = running.send("POST", &format!("{API}/spaces"), &ada, json!({"name": "Library"})).await;
    assert_eq!(status, StatusCode::CREATED, "{space}");
    let space: SpaceId = space["id"].as_str().unwrap().parse().unwrap();

    println!(
        "documents | filling, each | a change | a document | then synchronising: takes, others wait | nothing new: takes, others wait"
    );
    let sizes = std::env::var("AKTUJO_SIZES").unwrap_or_else(|_| "100,1000".into());
    for size in sizes.split(',').map(|size| size.trim().parse::<usize>().unwrap()) {
        let (filled, of) = (organisation.clone(), space.clone());
        let filling = blocking(move || fill(&filled, &of, size)).await;
        let one = blocking({
            let (organisation, space) = (organisation.clone(), space.clone());
            move || organisation.lock().documents(&space).unwrap()[0].id.to_string()
        })
        .await;
        let title = format!("{API}/spaces/{space}/documents/{one}/title");
        let changes = again_and_again(async |n| {
            let (status, answer) = running.send("PUT", &title, &ada, json!({"title": format!("Title {n}")})).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
        })
        .await;
        let documents = again_and_again(async |n| add(&running, &space, &ada, &format!("{size} and {n}")).await).await;
        let (still, of) = (organisation.clone(), space.clone());
        let (then, nothing) = blocking(move || {
            all_read(&still, &of);
            (synchronising(&still, &of), synchronising(&still, &of))
        })
        .await;
        println!(
            "{size} | {filling:.1?} | {changes} | {documents} | {:.1?}, {:.1?} | {:.1?}, {:.1?}",
            then.0, then.1, nothing.0, nothing.1
        );
    }
    drop(organisation);
    running.server.stop().await.unwrap();
    place.remove().await;
}

async fn add(running: &Running, space: &SpaceId, token: &str, text: &str) {
    let path = format!("{API}/spaces/{space}/documents?name=a.txt");
    let (status, _) = running.send_bytes("POST", &path, token, "text/plain", text.into()).await;
    assert_eq!(status, StatusCode::CREATED);
}

/// Documents until there are `size`, all read; how long each took.
fn fill(organisation: &Organisation, space: &SpaceId, size: usize) -> Duration {
    let (begun, there) = (Instant::now(), organisation.lock().documents(space).unwrap().len());
    for n in there..size {
        let text = format!("document {n}");
        let file = NewFile { name: "a.txt", media_type: "text/plain", bytes: text.as_bytes() };
        organisation.lock().add_document(space, file).unwrap();
    }
    all_read(organisation, space);
    begun.elapsed() / u32::try_from(size.saturating_sub(there).max(1)).unwrap()
}

fn all_read(organisation: &Organisation, space: &SpaceId) {
    organisation.worker().wake();
    let waits = || {
        let workspace = organisation.lock();
        let documents = workspace.documents(space).unwrap();
        documents
            .iter()
            .any(|d| matches!(workspace.read_state(space, &d.id).unwrap(), ReadState::Waiting | ReadState::Reading))
    };
    while waits() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The middle and the longest of the times, and how many there were.
async fn again_and_again(mut work: impl AsyncFnMut(usize)) -> String {
    let (begun, mut times) = (Instant::now(), Vec::new());
    while begun.elapsed() < EACH {
        let one = Instant::now();
        work(times.len()).await;
        times.push(one.elapsed());
    }
    times.sort();
    format!("{:.1?}, at most {:.1?} ({}×)", times[times.len() / 2], times[times.len() - 1], times.len())
}

/// How long a synchronisation takes – the first also takes in again what was written here –, and how long somebody waits for
/// the workspace meanwhile.
fn synchronising(organisation: &Organisation, space: &SpaceId) -> (Duration, Duration) {
    let synced = || {
        let spaces = organisation.lock().spaces().unwrap();
        spaces.into_iter().find(|s| s.id == *space).unwrap().synced.map(|synced| synced.at)
    };
    // What the last change asked for is over.
    std::thread::sleep(Duration::from_secs(2));
    let before = synced();
    let (begun, mut longest) = (Instant::now(), Duration::ZERO);
    organisation.syncer().wake();
    loop {
        std::thread::sleep(Duration::from_millis(1));
        let waiting = Instant::now();
        let now = synced();
        longest = longest.max(waiting.elapsed());
        if now != before {
            return (begun.elapsed(), longest);
        }
    }
}
