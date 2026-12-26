// SPDX-License-Identifier: MIT
//! A workspace over another store than a device's own, as a server has it – here a database of kernoid's in a file.

use std::path::Path;

use aktujo_service::{CRYPT_DOMAIN, NewFile, Search, Workspace};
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
