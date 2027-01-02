// SPDX-License-Identifier: AGPL-3.0-or-later
//! How the program of a server ends: with an error when it lost its database, so that systemd and the like start it again –
//! and it goes on –, and without one when it was told to.
#![cfg(feature = "server")]

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use kernoid_db::{
    Changes, Collection, Db, Field, Part, Step,
    op::{from_now, is},
    sqlite::SqliteDb,
};
use uuid::Uuid;

struct Place {
    folder: PathBuf,
    port: u16,
}

impl Place {
    fn new() -> Self {
        let folder = std::env::temp_dir().join(format!("aktujo-ending-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let settings = format!(
            r#"
            public_url = "https://docs.example.org"
            key_file = '{folder}/key'
            data = '{folder}/data'
            [http]
            listen = "127.0.0.1:{port}"
            [provider]
            issuer = "https://id.example.org"
            client_id = "aktujo"
            client_secret = "secret"
            everyone = true
            "#,
            folder = folder.display()
        );
        std::fs::write(folder.join("server.toml"), settings).unwrap();
        Self { folder, port }
    }

    fn start(&self) -> Running {
        let log = std::fs::File::create(self.folder.join("log")).unwrap();
        let program = Command::new(env!("CARGO_BIN_EXE_aktujo"))
            .arg("serve")
            .arg("--config")
            .arg(self.folder.join("server.toml"))
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut running = Running(program);
        let begun = Instant::now();
        while !answers(self.port) {
            let ended = running.0.try_wait().unwrap();
            assert!(ended.is_none() && begun.elapsed() < Duration::from_secs(90), "{ended:?}: {}", self.said());
            std::thread::sleep(Duration::from_millis(100));
        }
        running
    }

    fn said(&self) -> String {
        std::fs::read_to_string(self.folder.join("log")).unwrap()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

struct Running(Child);

impl Running {
    fn ended(&mut self, place: &Place) -> ExitStatus {
        let begun = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(begun.elapsed() < Duration::from_secs(90), "it goes on: {}", place.said());
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn answers(port: u16) -> bool {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else { return false };
    let asked = stream.write_all(b"GET /healthz HTTP/1.1\r\nhost: docs.example.org\r\nconnection: close\r\n\r\n");
    let mut answer = String::new();
    asked.is_ok() && stream.read_to_string(&mut answer).is_ok() && answer.starts_with("HTTP/1.1 200")
}

/// Another process takes the database for `lasts`, as if this one had slept while its lease ended.
fn replace(folder: &Path, lasts: Duration) {
    let process = Collection::new("aktujo_process")
        .field(Field::text("name").max(20))
        .field(Field::id("holder"))
        .field(Field::time("until"))
        .key(&["name"]);
    let part = Part::declare("aktujo", vec![vec![Step::Create(process)]]).unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let db = Db::from(SqliteDb::open(folder.join("data/aktujo.db")).await.unwrap());
        let other = Uuid::new_v4();
        for name in ["server", "writer"] {
            let taken = Changes::new().set("holder", other).set("until", from_now(lasts));
            db.change(part.of("aktujo_process").at([name]), taken).await.unwrap().expect("a server works on it");
        }
        let there = part.of("aktujo_process").all().when(is("holder", other));
        assert_eq!(db.count(there, 9).await.unwrap(), 2);
    });
}

#[test]
fn a_server_that_lost_its_database_ends_with_an_error_and_goes_on_when_it_is_started_again() {
    let place = Place::new();
    let mut running = place.start();
    let begun = Instant::now();
    replace(&place.folder, Duration::from_secs(25));
    let status = running.ended(&place);
    let said = place.said();
    assert!(!status.success(), "systemd takes that for a wanted end: {said}");
    assert!(said.contains("another process took this database"), "{said}");
    assert!(said.contains("the database was lost to another process"), "{said}");

    // Whoever starts it again at once: it waits until the lease of the other one is over.
    let _running = place.start();
    assert!(begun.elapsed() >= Duration::from_secs(25), "the other one still had it");
    assert!(place.said().contains("waiting for it"), "{}", place.said());
}

#[cfg(unix)]
#[test]
fn a_server_that_is_told_to_stop_ends_without_an_error() {
    let place = Place::new();
    let mut running = place.start();
    assert!(Command::new("kill").arg(running.0.id().to_string()).status().unwrap().success());
    let status = running.ended(&place);
    assert!(status.success(), "{status}: {}", place.said());
}
