// SPDX-License-Identifier: MIT
//! The archive on several devices, end to end: a person's laptop and phone and someone invited, through a kernoid
//! relay – documents written offline arrive, a removed person gets nothing after, and the space comes back with its
//! recovery code.
//!
//! The relay is kernoid's, started by the test itself (`kernoid_relay::testing`) – or one that runs elsewhere, its
//! address in `KERNOID_TEST_RELAY`.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use aktujo_service::{
    Adding, AppError, Audience, CRYPT_DOMAIN, Grant, Leaving, LinkTerms, NewFile, Owner, Permission, Right, SpaceRules,
    Syncer, Target, To, Workspace,
};

fn pdf<'a>(name: &'a str, bytes: &'a [u8]) -> NewFile<'a> {
    NewFile { name, media_type: "application/pdf", bytes }
}

fn titles(workspace: &Workspace, space: &aktujo_service::SpaceId) -> Vec<String> {
    let mut titles: Vec<String> = workspace.documents(space).unwrap().iter().map(|d| d.title.clone()).collect();
    titles.sort();
    titles
}

#[test]
fn devices_and_people_share_a_space() {
    let url = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let mut laptop = Workspace::in_memory("laptop").unwrap();
    laptop.set_device_name("Laptop").unwrap();
    let mut phone = Workspace::in_memory("phone").unwrap();
    let mut adviser = Workspace::in_memory("adviser").unwrap();

    // The laptop archives on its own, then brings the space to the relay.
    let space = laptop.found_space("Home").unwrap();
    let lease = laptop.add_document(&space, pdf("Lease.pdf", b"%PDF-1.7 lease")).unwrap().document;
    assert!(laptop.spaces().unwrap()[0].queued > 0);
    let code = laptop.start_sync(&space, &url, None).unwrap();
    let info = &laptop.spaces().unwrap()[0];
    assert_eq!(info.queued, 0);
    assert!(info.permissions.as_ref().unwrap().contains(&Permission::Members));
    assert!(laptop.start_sync(&space, &url, None).is_err(), "the code is shown once");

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
    let flat = phone.make_folder(&space, "Flat", Owner::Space, None).unwrap();
    phone.file(&space, &lease, &flat).unwrap();
    assert!(matches!(adviser.make_folder(&space, "Tax", Owner::Space, None), Err(AppError::NotAllowed(_))));
    assert!(adviser.invite(&space, false, &[Permission::Write]).is_err());
    assert!(phone.invite(&space, false, &[Permission::Members]).is_err());
    phone.sync(&space).unwrap();
    adviser.sync(&space).unwrap();
    laptop.sync(&space).unwrap();
    assert_eq!(titles(&laptop, &space), ["Lease", "Receipt"]);
    assert_eq!(titles(&adviser, &space), ["Lease", "Receipt"]);
    let folders: Vec<String> = laptop.folders_of(&space, &lease).unwrap().iter().map(|f| f.name.clone()).collect();
    assert_eq!(folders, ["Flat"]);
    let members = laptop.members(&space).unwrap();
    assert_eq!(members.len(), 2, "the person of the laptop and phone, and the adviser");
    assert!(members[0].you && members[0].devices.iter().any(|d| d.name.as_deref() == Some("Phone")));

    // The adviser is removed and gets nothing written after.
    assert_eq!(laptop.remove_member(&space, "Tax adviser", Leaving::ToSpace).unwrap(), "Tax adviser");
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
    let url = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let mut laptop = Workspace::in_memory("laptop").unwrap();
    laptop.set_device_name(" Laptop ").unwrap();
    assert_eq!(laptop.device_name().unwrap().as_deref(), Some("Laptop"));
    assert!(laptop.set_device_name("  ").is_err());
    let space = laptop.found_space("Home").unwrap();
    assert_eq!(laptop.spaces().unwrap()[0].synced, None);
    laptop.start_sync(&space, &url, None).unwrap();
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
    assert!(laptop.start_sync(&lost, "http://127.0.0.1:9", None).is_err());
    assert!(laptop.spaces().unwrap().iter().any(|s| s.id == lost && s.relay.is_none()));
    let reports = laptop.sync_all().unwrap();
    assert!(reports[&space].is_ok());
    assert!(!reports.contains_key(&lost));
}

#[test]
fn audiences_groups_locks_and_purges_reach_every_device() {
    let url = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let mut laptop = Workspace::in_memory("laptop").unwrap();
    let mut pupil = Workspace::in_memory("pupil").unwrap();
    let mut teacher = Workspace::in_memory("teacher").unwrap();
    let space = laptop.found_space("School").unwrap();
    laptop.start_sync(&space, &url, None).unwrap();
    let for_pupil = laptop.invite(&space, true, &[Permission::Write]).unwrap();
    let for_teacher = laptop.invite(&space, true, &[Permission::Write]).unwrap();
    pupil.join(&for_pupil, Some("Pupil")).unwrap();
    teacher.join(&for_teacher, Some("Teacher")).unwrap();
    laptop.sync(&space).unwrap();
    pupil.sync(&space).unwrap();
    teacher.sync(&space).unwrap();
    let person = |w: &Workspace| w.members(&space).unwrap().into_iter().find(|m| m.you).unwrap().person;
    let pupil_id: aktujo_service::PersonId = person(&pupil).parse().unwrap();
    let teacher_id: aktujo_service::PersonId = person(&teacher).parse().unwrap();

    // A document of the space shown to the teacher alone: the pupil learns nothing of it.
    let only_teacher = Audience { grants: [Grant::to(To::Person { person: teacher_id.clone() })].into() };
    let adding = Adding { owner: Some(Owner::Space), audience: Some(only_teacher), folder: None, skip_reading: false };
    let marks = laptop.add_document_as(&space, pdf("Marks.pdf", b"%PDF-1.7 marks"), adding).unwrap().document;
    // A part shown to a group the pupil is in.
    let class = laptop.make_group(&space, "Class 3", std::slice::from_ref(&pupil_id), true).unwrap();
    let to_class = Audience { grants: [Grant::to(To::Group { group: class.clone() })].into() };
    let adding = Adding { owner: Some(Owner::Space), audience: Some(to_class), folder: None, skip_reading: false };
    let part = laptop.add_document_as(&space, pdf("Part.pdf", b"%PDF-1.7 part"), adding).unwrap().document;
    // Shown to the space first, then narrowed: what was written before stays readable to the space (kernoid renews
    // a stream's key lazily), what is written after is not.
    let notice = laptop.add_document(&space, pdf("Notice.pdf", b"%PDF-1.7 notice")).unwrap().document;
    laptop.set_owner(&space, &notice, Owner::Space).unwrap();
    laptop.sync(&space).unwrap();
    teacher.sync(&space).unwrap();
    let only_me = Audience { grants: [Grant::to(To::Person { person: person(&laptop).parse().unwrap() })].into() };
    laptop.set_audience(&space, &notice, only_me).unwrap();
    laptop.set_title(&space, &notice, "Notice, private now").unwrap();
    laptop.sync(&space).unwrap();
    pupil.sync(&space).unwrap();
    teacher.sync(&space).unwrap();
    pupil.sync(&space).unwrap();
    teacher.sync(&space).unwrap();
    assert_eq!(titles(&teacher, &space), ["Marks", "Notice"], "the new title is not shown to the teacher");
    assert_eq!(titles(&pupil, &space), ["Notice", "Part"]);
    assert!(pupil.groups(&space).unwrap().iter().any(|g| g.id == class && g.open));
    assert!(teacher.groups(&space).unwrap().iter().any(|g| g.id == class && g.listed && !g.open));

    // Roles: a pupil is a user; the space's admin makes the teacher one who may lock.
    assert!(!pupil.my_rights(&space).unwrap().unwrap().contains(&Right::Lock));
    let mut locker = aktujo_service::Role { id: "teacher".into(), name: "Teacher".into(), rights: Default::default() };
    locker.rights.extend([Right::Read, Right::Write, Right::Lock]);
    laptop.define_role(&space, locker).unwrap();
    laptop.give_role(&space, &teacher_id, "teacher").unwrap();
    laptop.sync(&space).unwrap();
    teacher.sync(&space).unwrap();
    let lock = teacher.lock(&space, &marks, "Final", Some(false)).unwrap();
    teacher.sync(&space).unwrap();
    laptop.sync(&space).unwrap();
    assert!(laptop.document(&space, &marks).unwrap().locks.contains_key(&lock.id));
    assert!(matches!(laptop.trash(&space, &marks), Err(AppError::NotAllowed(_))));
    // The pupil may not lock what it sees: refused here, and refused on every device if written anyway.
    assert!(matches!(pupil.lock(&space, &part, "mine", None), Err(AppError::NotAllowed(_))));

    // A guest link to the part, and a purge that reaches every device.
    let link =
        laptop.make_link(&space, &Target::Document(part.clone()), LinkTerms::default(), &SpaceRules::none()).unwrap();
    assert!(laptop.guest(&link.link.id, &link.link.secret, aktujo_service::Pass::None, &SpaceRules::none()).is_ok());
    laptop.trash(&space, &part).unwrap();
    laptop.purge(&space, &part).unwrap();
    laptop.sync(&space).unwrap();
    pupil.sync(&space).unwrap();
    assert_eq!(titles(&pupil, &space), ["Notice"], "the part is purged there too");
    assert!(laptop.guest(&link.link.id, &link.link.secret, aktujo_service::Pass::None, &SpaceRules::none()).is_err());
}

/// A role given later is what the relay lets the person's devices do, too – and what was written before keeps the
/// rights it was written with.
#[test]
fn a_role_given_later_reaches_the_relay() {
    let url = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let mut laptop = Workspace::in_memory("laptop").unwrap();
    let mut other = Workspace::in_memory("other").unwrap();
    let space = laptop.found_space("Office").unwrap();
    laptop.start_sync(&space, &url, None).unwrap();
    let invitation = laptop.invite(&space, true, &[]).unwrap();
    other.join(&invitation, Some("Other")).unwrap();
    laptop.sync(&space).unwrap();
    other.sync(&space).unwrap();
    let id: aktujo_service::PersonId =
        other.members(&space).unwrap().into_iter().find(|m| m.you).unwrap().person.parse().unwrap();
    assert!(matches!(other.add_document(&space, pdf("x.pdf", b"x")), Err(AppError::NotAllowed(_))));

    // A guest becomes an admin: writes, defines a role.
    laptop.give_role(&space, &id, "admin").unwrap();
    laptop.sync(&space).unwrap();
    other.sync(&space).unwrap();
    let info = &other.spaces().unwrap()[0];
    assert_eq!(info.permissions, Some([Permission::Write, Permission::Members, Permission::Purge].into()));
    other.add_document(&space, pdf("Offer.pdf", b"%PDF-1.7 offer")).unwrap();
    let role = aktujo_service::Role { id: "clerk".into(), name: "Clerk".into(), rights: [Right::Read].into() };
    other.define_role(&space, role).unwrap();
    other.sync(&space).unwrap();
    laptop.sync(&space).unwrap();
    assert_eq!(titles(&laptop, &space), ["Offer"]);

    // … and a guest again: it writes no more, what it wrote stays.
    laptop.give_role(&space, &id, "guest").unwrap();
    laptop.sync(&space).unwrap();
    other.sync(&space).unwrap();
    assert_eq!(other.spaces().unwrap()[0].permissions, Some(Default::default()));
    assert!(matches!(other.add_document(&space, pdf("y.pdf", b"y")), Err(AppError::NotAllowed(_))));
    for workspace in [&laptop, &other] {
        assert_eq!(titles(workspace, &space), ["Offer"]);
        assert!(workspace.roles(&space).unwrap().iter().any(|r| r.id == "clerk"));
    }
}

/// Who joined with the right to manage members is an admin without being given the role; made a user later, what they
/// did as an admin still holds.
#[test]
fn what_an_admin_by_invitation_did_outlives_the_role() {
    let url = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let mut laptop = Workspace::in_memory("laptop").unwrap();
    let mut other = Workspace::in_memory("other").unwrap();
    let space = laptop.found_space("Office").unwrap();
    laptop.start_sync(&space, &url, None).unwrap();
    let invitation = laptop.invite(&space, true, &[Permission::Write, Permission::Members]).unwrap();
    other.join(&invitation, Some("Other")).unwrap();
    laptop.sync(&space).unwrap();
    other.sync(&space).unwrap();
    let role = aktujo_service::Role { id: "clerk".into(), name: "Clerk".into(), rights: [Right::Read].into() };
    other.define_role(&space, role).unwrap();
    other.sync(&space).unwrap();
    laptop.sync(&space).unwrap();
    let id: aktujo_service::PersonId =
        other.members(&space).unwrap().into_iter().find(|m| m.you).unwrap().person.parse().unwrap();
    laptop.give_role(&space, &id, "user").unwrap();
    laptop.sync(&space).unwrap();
    other.sync(&space).unwrap();
    assert_eq!(other.spaces().unwrap()[0].permissions, Some([Permission::Write].into()));
    for workspace in [&laptop, &other] {
        assert!(workspace.roles(&space).unwrap().iter().any(|r| r.id == "clerk"), "defined while an admin");
    }
}

#[test]
fn a_request_to_join_waits_for_the_relay_and_over_a_restart() {
    let url = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let mut laptop = Workspace::in_memory("laptop").unwrap();
    let space = laptop.found_space("Home").unwrap();
    laptop.start_sync(&space, &url, None).unwrap();
    let invitation = laptop.invite(&space, false, &[Permission::Write]).unwrap();

    let folder = std::env::temp_dir().join(format!("aktujo-joining-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let keys = aktujo_service::MemoryKeys::default();
    // Let in after a restart in between.
    Workspace::open(&folder, &keys).unwrap().join(&invitation, Some("Phone")).unwrap();
    let mut phone = Workspace::open(&folder, &keys).unwrap();
    assert!(phone.spaces().unwrap()[0].waiting);
    laptop.sync(&space).unwrap();
    phone.sync(&space).unwrap();
    assert!(!phone.spaces().unwrap()[0].waiting);
    assert_eq!(phone.spaces().unwrap()[0].name.as_deref(), Some("Home"));
    drop(phone);
    std::fs::remove_dir_all(&folder).unwrap();

    // Where nothing answers the request is kept, and the space says why it waits.
    let port = url.split(':').nth(2).unwrap().split('/').next().unwrap();
    let nowhere = invitation.replace(&format!(":{port}/"), ":1/");
    assert_ne!(nowhere, invitation);
    let mut tablet = Workspace::in_memory("tablet").unwrap();
    assert_eq!(tablet.join(&nowhere, None).unwrap(), space);
    let info = &tablet.spaces().unwrap()[0];
    assert!(info.waiting && info.synced.as_ref().unwrap().problem.is_some());
}

#[test]
fn a_relay_may_ask_for_a_founding_key() {
    let url = kernoid_relay::testing::start_with_key(CRYPT_DOMAIN.scheme, "krf1.example");
    let mut laptop = Workspace::in_memory("laptop").unwrap();
    let space = laptop.found_space("Home").unwrap();
    for wrong in [None, Some("  "), Some("krf1.other")] {
        assert!(laptop.start_sync(&space, &url, wrong).is_err(), "{wrong:?}");
        let info = &laptop.spaces().unwrap()[0];
        assert!(info.relay.is_none() && info.synced.as_ref().unwrap().problem.is_some());
    }
    // The recovery code is still there to be shown, and who joins needs no key.
    laptop.start_sync(&space, &url, Some(" krf1.example\n")).unwrap();
    let invitation = laptop.invite(&space, false, &[Permission::Write]).unwrap();
    let mut phone = Workspace::in_memory("phone").unwrap();
    phone.join(&invitation, None).unwrap();
    laptop.sync(&space).unwrap();
    phone.sync(&space).unwrap();
    assert_eq!(phone.spaces().unwrap()[0].name.as_deref(), Some("Home"));
}
