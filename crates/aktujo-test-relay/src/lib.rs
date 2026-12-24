// SPDX-License-Identifier: AGPL-3.0-or-later
//! A relay for tests: kernoid's, without a kernoid around it, in memory, where anyone may found a space of aktujo's.

use std::{sync::Arc, sync::mpsc, thread};

use axum::http::{Extensions, HeaderMap};
use kernoid_db::{Db, sqlite::SqliteDb};
use kernoid_relay::{BoxFuture, FOUNDER_HEADER, Founder, Founders, Relay};

/// No accounts: spaces are founded by anyone.
#[derive(Debug)]
struct Nobody;

impl Founders for Nobody {
    fn founder<'a>(&'a self, _: &'a Extensions, _: &'a HeaderMap) -> BoxFuture<'a, Option<Founder>> {
        Box::pin(async { None })
    }
}

/// Spaces are founded with this key alone.
#[derive(Debug)]
struct Key(&'static str);

impl Founders for Key {
    fn founder<'a>(&'a self, _: &'a Extensions, headers: &'a HeaderMap) -> BoxFuture<'a, Option<Founder>> {
        let given = headers.get(FOUNDER_HEADER).is_some_and(|key| key == self.0);
        Box::pin(async move { given.then_some(Founder { tenant: uuid::Uuid::nil(), account: uuid::Uuid::nil() }) })
    }
}

/// Starts a relay on a free port of this machine and gives the address spaces are synchronised through. It runs on a
/// thread of its own until the process ends. The address in `AKTUJO_TEST_RELAY`, if there is one, is given instead: a
/// relay that runs elsewhere – a whole kernoid.
pub fn start() -> String {
    if let Some(url) = std::env::var("AKTUJO_TEST_RELAY").ok().filter(|url| !url.is_empty()) {
        return url;
    }
    run(Some(uuid::Uuid::nil()), Arc::new(Nobody))
}

/// Like [`start`], always in this process, but spaces are founded with `key` alone.
pub fn start_with_key(key: &'static str) -> String {
    run(None, Arc::new(Key(key)))
}

fn run(open_for: Option<uuid::Uuid>, founders: Arc<dyn Founders>) -> String {
    let (ready, address) = mpsc::channel();
    thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        runtime.block_on(async move {
            let db: Db = SqliteDb::in_memory().await.expect("a database in memory").into();
            kernoid_relay::migrate(&db).await.expect("the relay's tables");
            let domains = [aktujo_core::CRYPT_DOMAIN.scheme.to_owned()];
            let relay = Relay::alone(db, &domains, open_for, founders);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
            ready.send(listener.local_addr().expect("its address")).expect("the test waits");
            axum::serve(listener, kernoid_relay::router(relay)).await.expect("the relay runs");
        });
    });
    let address = address.recv().expect("the relay started");
    format!("http://{address}/relay/{}", aktujo_core::CRYPT_DOMAIN.scheme)
}
