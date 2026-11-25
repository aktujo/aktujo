// SPDX-License-Identifier: MIT
//! Two devices and a relay, end to end: found a space, write offline, invite and add a device, sync both ways,
//! remove a member, and bring the space back with the recovery code when every device is lost.

use std::{net::SocketAddr, sync::Arc};

use aktujo_relay::{Relay, serve_listener};
use aktujo_store::Store;
use aktujo_sync::{Replica, SyncError};
use kernoid_blob::MemoryBlobs;
use kernoid_crypt::{Domain, Rights};
use serde_json::json;

const D: Domain = Domain { label: "aktujo/crypt", scheme: "aktujo" };

/// A relay on a free port of this machine, in a folder of its own; stops with the test.
fn relay(name: &str) -> String {
    let folder = std::env::temp_dir().join(format!("aktujo-sync-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let relay = Relay::open(D, &folder).unwrap();
    let (ready, address) = std::sync::mpsc::channel::<SocketAddr>();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            ready.send(listener.local_addr().unwrap()).unwrap();
            serve_listener(relay, listener).await.unwrap();
        });
    });
    format!("http://{}", address.recv().unwrap())
}

fn replica(device: &str) -> Replica {
    Replica::open(D, device.parse().unwrap(), Store::in_memory().unwrap(), Arc::new(MemoryBlobs::new())).unwrap()
}

fn titles<S: aktujo_store::Backend>(replica: &Replica<S>, space: &kernoid_base::SpaceId) -> Vec<String> {
    let log = replica.log(space).unwrap();
    log.ordered().iter().filter_map(|(_, e)| e.members.get("title")?.as_str().map(str::to_owned)).collect()
}

#[test]
fn two_devices_a_relay_a_removal_and_a_recovery() {
    let url = relay("e2e");
    let (mut laptop, mut phone) = (replica("laptop"), replica("phone"));

    // The laptop writes offline, then starts to synchronise.
    let space = laptop.new_space();
    laptop.write(&space, &json!({"kind": "document_added", "title": "Lease"})).unwrap();
    let scan = laptop.put_original(&space, b"%PDF-1.7 lease").unwrap();
    let code = laptop.start_sync(&space, &url, Some("Laptop")).unwrap();

    // The phone joins with an invitation; it waits until the laptop adds it.
    let invitation = laptop.invite(&space, Rights::Manage).unwrap();
    assert_eq!(phone.join(&invitation, Some("Phone")).unwrap(), space);
    assert!(phone.sync(&space).unwrap().waiting);
    assert_eq!(laptop.sync(&space).unwrap().added, vec!["Phone".to_owned()]);
    let report = phone.sync(&space).unwrap();
    assert_eq!(report.received, 2, "the event and the original");
    assert_eq!(titles(&phone, &space), ["Lease"]);
    assert_eq!(phone.original(&scan).unwrap().as_deref(), Some(&b"%PDF-1.7 lease"[..]));

    // Both write; both see both.
    phone.write(&space, &json!({"kind": "document_added", "title": "Receipt"})).unwrap();
    laptop.write(&space, &json!({"kind": "document_added", "title": "Notice"})).unwrap();
    phone.sync(&space).unwrap();
    laptop.sync(&space).unwrap();
    phone.sync(&space).unwrap();
    assert_eq!(laptop.log(&space).unwrap().state(), phone.log(&space).unwrap().state());
    assert_eq!(titles(&laptop, &space).len(), 3);
    assert!(laptop.log(&space).unwrap().verify().is_empty());

    // The laptop removes the phone: the phone learns it, and the laptop goes on with a new key.
    assert_eq!(laptop.remove_member(&space, "phone").unwrap(), "Phone");
    assert!(matches!(phone.sync(&space), Err(SyncError::State(_))));
    laptop.write(&space, &json!({"kind": "document_added", "title": "After"})).unwrap();
    laptop.sync(&space).unwrap();

    // Every device is lost: a new one comes back with the recovery code and receives everything.
    let mut tablet = replica("tablet");
    let report = tablet.recover(&url, &space, &code, Some("Tablet")).unwrap();
    assert_eq!(report.received, 5, "four events and the original");
    assert_eq!(tablet.log(&space).unwrap().state(), laptop.log(&space).unwrap().state());
    assert_eq!(tablet.original(&scan).unwrap().as_deref(), Some(&b"%PDF-1.7 lease"[..]));
    let mut members: Vec<_> = tablet.members(&space).unwrap().into_iter().filter_map(|m| m.name).collect();
    members.sort();
    assert_eq!(members, ["Laptop", "Recovery code", "Tablet"]);
}

/// A server's replica keeps its spaces in PostgreSQL – named by `AKTUJO_TEST_POSTGRES` (a URL); without it, this test
/// passes without doing anything.
#[test]
fn a_server_in_postgresql_syncs_with_a_device() {
    let Ok(database) = std::env::var("AKTUJO_TEST_POSTGRES") else { return };
    let schema = format!("test_sync_{}", std::process::id());
    let url = relay("postgres");
    let mut laptop = replica("laptop");
    let space = laptop.new_space();
    laptop.write(&space, &json!({"kind": "document_added", "title": "Lease"})).unwrap();
    laptop.start_sync(&space, &url, Some("Laptop")).unwrap();
    let invitation = laptop.invite(&space, Rights::Manage).unwrap();

    let server = |name: &str| {
        let store = aktujo_store::PgStore::connect_in(&database, &schema).unwrap();
        Replica::open(D, name.parse().unwrap(), store, Arc::new(MemoryBlobs::new())).unwrap()
    };
    let mut backend = server("backend");
    assert_eq!(backend.join(&invitation, Some("Server")).unwrap(), space);
    assert!(backend.sync(&space).unwrap().waiting);
    laptop.sync(&space).unwrap();
    backend.sync(&space).unwrap();
    backend.write(&space, &json!({"kind": "document_added", "title": "Invoice"})).unwrap();
    backend.sync(&space).unwrap();
    laptop.sync(&space).unwrap();
    assert_eq!(titles(&laptop, &space).len(), 2);

    // A server started again finds everything in the database.
    drop(backend);
    let again = server("backend");
    assert_eq!(again.log(&space).unwrap().state(), laptop.log(&space).unwrap().state());

    let mut client = aktujo_store::postgres::Client::connect(&database, aktujo_store::postgres::NoTls).unwrap();
    client.batch_execute(&format!("DROP SCHEMA {schema} CASCADE")).unwrap();
}
