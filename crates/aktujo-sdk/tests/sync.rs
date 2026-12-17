// SPDX-License-Identifier: MIT
//! The archive on several devices, end to end: a person's laptop and phone and someone invited, through a kernoid
//! relay – documents written offline arrive, a removed person gets nothing after, and the space comes back with its
//! recovery code.
//!
//! These tests need a running kernoid that keeps relays (`[services] relay = true`, `aktujo` in `relay.domains`, no
//! founder token asked): its address in `AKTUJO_TEST_RELAY`. Without it they pass without doing anything.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use aktujo_sdk::{AppError, NewFile, Permission, Syncer, Workspace};

/// The relay to test against, if one is given.
fn relay() -> Option<String> {
    let url = std::env::var("AKTUJO_TEST_RELAY").ok().filter(|url| !url.is_empty());
    if url.is_none() {
        eprintln!("AKTUJO_TEST_RELAY is not set: nothing tested");
    }
    url
}

fn pdf<'a>(name: &'a str, bytes: &'a [u8]) -> NewFile<'a> {
    NewFile { name, media_type: "application/pdf", bytes }
}

fn titles(workspace: &Workspace, space: &aktujo_sdk::SpaceId) -> Vec<String> {
    let mut titles: Vec<String> = workspace.documents(space).unwrap().iter().map(|d| d.title.clone()).collect();
    titles.sort();
    titles
}

#[test]
fn devices_and_people_share_a_space() {
    let Some(url) = relay() else { return };
    let mut laptop = Workspace::in_memory("laptop").unwrap();
    laptop.set_device_name("Laptop").unwrap();
    let mut phone = Workspace::in_memory("phone").unwrap();
    let mut adviser = Workspace::in_memory("adviser").unwrap();

    // The laptop archives on its own, then brings the space to the relay.
    let space = laptop.found_space("Home").unwrap();
    let lease = laptop.add_document(&space, pdf("Lease.pdf", b"%PDF-1.7 lease")).unwrap().document;
    assert!(laptop.spaces().unwrap()[0].queued > 0);
    let code = laptop.start_sync(&space, &url).unwrap();
    let info = &laptop.spaces().unwrap()[0];
    assert_eq!(info.queued, 0);
    assert!(info.permissions.as_ref().unwrap().contains(&Permission::Members));
    assert!(laptop.start_sync(&space, &url).is_err(), "the code is shown once");

    // The person's phone joins as another device of the person and writes; an adviser joins as another person and
    // reads.
    let for_phone = laptop.invite(&space, false, &[Permission::Write]).unwrap();
    let for_adviser = laptop.invite(&space, true, &[]).unwrap();
    assert_eq!(phone.join(&for_phone, Some("Phone")).unwrap(), space);
    assert_eq!(adviser.join(&for_adviser, Some("Tax adviser")).unwrap(), space);
    assert!(phone.spaces().unwrap()[0].waiting);
    assert!(matches!(phone.add_document(&space, pdf("x.pdf", b"x")), Err(AppError::NotAllowed(_))));
    assert!(phone.sync(&space).unwrap().waiting);
    assert_eq!(laptop.sync(&space).unwrap().added.len(), 2);

    // Everything arrives: the name of the space, the document, its original.
    phone.sync(&space).unwrap();
    adviser.sync(&space).unwrap();
    for other in [&phone, &adviser] {
        let info = &other.spaces().unwrap()[0];
        assert_eq!(info.name.as_deref(), Some("Home"));
        assert!(!info.waiting);
        let document = other.document(&space, &lease).unwrap();
        assert_eq!(other.original(&document.current().original.hash).unwrap(), b"%PDF-1.7 lease");
    }

    // The phone writes, the adviser only reads – and gives no more than it may.
    assert_eq!(phone.spaces().unwrap()[0].permissions, Some([Permission::Write].into()));
    assert_eq!(adviser.spaces().unwrap()[0].permissions, Some(Default::default()));
    phone.add_document(&space, pdf("Receipt.pdf", b"%PDF-1.7 receipt")).unwrap();
    phone.add_label(&space, &lease, "Flat").unwrap();
    assert!(matches!(adviser.add_label(&space, &lease, "Tax"), Err(AppError::NotAllowed(_))));
    assert!(adviser.invite(&space, false, &[Permission::Write]).is_err());
    assert!(phone.invite(&space, false, &[Permission::Members]).is_err());
    phone.sync(&space).unwrap();
    adviser.sync(&space).unwrap();
    laptop.sync(&space).unwrap();
    assert_eq!(titles(&laptop, &space), ["Lease", "Receipt"]);
    assert_eq!(titles(&adviser, &space), ["Lease", "Receipt"]);
    let labels = &laptop.document(&space, &lease).unwrap().labels;
    assert!(labels.contains("Flat") && !labels.contains("Tax"));
    let members = laptop.members(&space).unwrap();
    assert_eq!(members.len(), 2, "the person of the laptop and phone, and the adviser");
    assert!(members[0].you && members[0].devices.iter().any(|d| d.name.as_deref() == Some("Phone")));

    // The adviser is removed and gets nothing written after.
    assert_eq!(laptop.remove_member(&space, "Tax adviser").unwrap(), "Tax adviser");
    laptop.add_document(&space, pdf("Notice.pdf", b"%PDF-1.7 notice")).unwrap();
    laptop.sync(&space).unwrap();
    let _ = adviser.sync(&space);
    assert_eq!(titles(&adviser, &space), ["Lease", "Receipt"]);

    // Every device lost: the recovery code brings the space back.
    drop((laptop, phone));
    let mut new_laptop = Workspace::in_memory("new-laptop").unwrap();
    new_laptop.recover(&url, &space, &code, Some("New laptop")).unwrap();
    assert_eq!(titles(&new_laptop, &space), ["Lease", "Notice", "Receipt"]);
    assert_eq!(new_laptop.spaces().unwrap()[0].name.as_deref(), Some("Home"));
}

#[test]
fn offline_writes_wait_and_devices_synchronise_in_the_background() {
    let Some(url) = relay() else { return };
    let mut laptop = Workspace::in_memory("laptop").unwrap();
    laptop.set_device_name(" Laptop ").unwrap();
    assert_eq!(laptop.device_name().unwrap().as_deref(), Some("Laptop"));
    assert!(laptop.set_device_name("  ").is_err());
    let space = laptop.found_space("Home").unwrap();
    assert_eq!(laptop.spaces().unwrap()[0].synced, None);
    laptop.start_sync(&space, &url).unwrap();
    let invitation = laptop.invite(&space, false, &[Permission::Write]).unwrap();

    let phone = Arc::new(Mutex::new(Workspace::in_memory("phone").unwrap()));
    phone.lock().unwrap().set_device_name("Phone").unwrap();
    phone.lock().unwrap().join(&invitation, None).unwrap();
    phone.lock().unwrap().sync(&space).unwrap();
    laptop.sync(&space).unwrap();
    let devices: Vec<Option<String>> =
        laptop.members(&space).unwrap()[0].devices.iter().map(|d| d.name.clone()).collect();
    assert!(devices.contains(&Some("Laptop".into())) && devices.contains(&Some("Phone".into())), "{devices:?}");
    laptop.add_document(&space, pdf("Lease.pdf", b"%PDF-1.7 lease")).unwrap();
    laptop.sync(&space).unwrap();
    let synced = laptop.spaces().unwrap()[0].synced.clone().unwrap();
    assert!(synced.problem.is_none() && synced.at > 0);

    // The syncer brings the document to the phone on its own.
    let syncer = Syncer::start(phone.clone(), None, Duration::from_secs(3600));
    let deadline = Instant::now() + Duration::from_secs(20);
    while titles(&phone.lock().unwrap(), &space).is_empty() {
        assert!(Instant::now() < deadline, "nothing arrived");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(syncer);

    // A space founded here, at a relay that cannot be reached: it stays on this device, with its code.
    let lost = laptop.found_space("Elsewhere").unwrap();
    assert!(laptop.start_sync(&lost, "http://127.0.0.1:9").is_err());
    assert!(laptop.spaces().unwrap().iter().any(|s| s.id == lost && s.relay.is_none()));
    let reports = laptop.sync_all().unwrap();
    assert!(reports[&space].is_ok());
    assert!(!reports.contains_key(&lost));
}
