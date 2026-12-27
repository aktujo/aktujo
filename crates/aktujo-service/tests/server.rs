// SPDX-License-Identifier: MIT
//! A workspace over another store than a device's own, as a server has it – here a database of kernoid's in a file.

use std::path::Path;

use aktujo_service::{ADMIN, Acting, CRYPT_DOMAIN, GUEST, Leaving, NewFile, Persons, Search, USER, Workspace};
use kernoid_spaces::{store::Store, transport::default_transport};

fn server(database: &Path) -> Workspace {
    let spaces = Box::new(Store::open(database).unwrap());
    Workspace::on_server(spaces, default_transport(), "server").unwrap()
}

#[test]
fn spaces_in_a_servers_store_are_there_after_a_restart() {
    let relay = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let folder = std::env::temp_dir().join(format!("aktujo-service-server-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let database = folder.join("node.sqlite");

    let mut first = server(&database);
    let space = first.found_space("School").unwrap();
    first.start_sync(&space, &relay, None).unwrap();
    let file = NewFile { name: "Waltz.pdf", media_type: "application/pdf", bytes: b"%PDF waltz" };
    let waltz = first.add_document(&space, file).unwrap().document;
    first.set_title(&space, &waltz, "A slow waltz").unwrap();
    let old = first.add_document(&space, NewFile { bytes: b"%PDF old", ..file }).unwrap().document;
    first.trash(&space, &old).unwrap();
    first.purge(&space, &old).unwrap();
    assert!(first.members(&space).unwrap()[0].devices.iter().any(|device| device.this && device.server));
    drop(first);

    let again = server(&database);
    let document = again.document(&space, &waltz).unwrap();
    assert_eq!(document.title, "A slow waltz");
    assert_eq!(again.original(&document.current().original.hash).unwrap(), b"%PDF waltz", "from the relay");
    assert!(again.document(&space, &old).is_err(), "purged");
    let found = again.search(&Search { words: "waltz".into(), ..Search::default() }).unwrap();
    assert_eq!(found.len(), 1, "the index is made anew");
    // Windows removes no file that is still open.
    drop(again);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// Only one process is to work on a database, and a server sees to that with a lease. Should there be two for a moment,
/// what the second takes from a person reaches the first with its next synchronisations, not after a restart only: the
/// first of them notices that the store has other records than are held here, the next reads everything anew.
#[test]
fn what_another_process_takes_from_a_person_is_seen_here() {
    let relay = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let folder = std::env::temp_dir().join(format!("aktujo-service-two-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let database = folder.join("node.sqlite");

    let mut first = server(&database);
    let space = first.found_at("School", &relay).unwrap();
    first.add_person(&space, "Ada", ADMIN).unwrap();
    let bob = first.add_person(&space, "Bob", USER).unwrap();
    let as_bob = || Some(Persons::from([(space.clone(), bob.clone())]));
    let file = |bytes| NewFile { name: "note.txt", media_type: "text/plain", bytes };
    Acting::new(&mut first, as_bob()).add_document(&space, file(b"by bob")).unwrap();

    let mut second = server(&database);
    second.give_role(&space, &bob, GUEST).unwrap();
    let _ = first.sync(&space);
    first.sync(&space).unwrap();
    let role = |w: &Workspace| {
        let members = w.members(&space).unwrap().into_iter();
        members.filter(|m| m.person == bob.to_string()).map(|m| m.role).next()
    };
    assert_eq!(role(&first).as_deref(), Some(GUEST));
    assert!(Acting::new(&mut first, as_bob()).add_document(&space, file(b"more")).is_err(), "a guest writes nothing");

    second.remove_person(&space, &bob, Leaving::ToSpace).unwrap();
    let _ = first.sync(&space);
    first.sync(&space).unwrap();
    assert_eq!(role(&first), None);
    assert!(Acting::new(&mut first, as_bob()).documents(&space).is_err(), "who was removed reads nothing");

    drop((first, second));
    std::fs::remove_dir_all(&folder).unwrap();
}
