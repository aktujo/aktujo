// SPDX-License-Identifier: MIT
//! Measures how long persons take to come into a space:
//! `cargo test --release -p aktujo-service --test people -- --ignored --nocapture`, with `PERSONS` for how many (100).

use std::time::Instant;

use aktujo_service::{ADMIN, Acting, CRYPT_DOMAIN, NewPerson, Persons, SpaceId, USER, Workspace};
use kernoid_spaces::{store::Store, transport::default_transport};

fn school() -> (Workspace, SpaceId, Persons) {
    let relay = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let store = Box::new(Store::in_memory().unwrap());
    let mut server = Workspace::on_server(store, default_transport(), "server").unwrap();
    let space = server.found_at("School", &relay).unwrap();
    let ada = server.add_person(&space, "Ada", ADMIN).unwrap();
    let persons = Persons::from([(space.clone(), ada)]);
    (server, space, persons)
}

fn wanted() -> usize {
    std::env::var("PERSONS").ok().and_then(|n| n.parse().ok()).unwrap_or(100)
}

#[test]
#[ignore = "measures"]
fn one_by_one() {
    let (mut server, space, ada) = school();
    let mut as_ada = Acting::new(&mut server, Some(ada));
    let start = Instant::now();
    for n in 1..=wanted() {
        as_ada.add_person(&space, &format!("Person {n}"), if n % 5 == 0 { "guest" } else { USER }).unwrap();
        if n % 50 == 0 {
            println!("{n} persons one by one: {:.1} s", start.elapsed().as_secs_f64());
        }
    }
}

#[test]
#[ignore = "measures"]
fn at_once() {
    let (mut server, space, ada) = school();
    let mut as_ada = Acting::new(&mut server, Some(ada));
    let role = |n| if n % 5 == 0 { "guest" } else { USER }.to_owned();
    let new: Vec<_> = (1..=wanted()).map(|n| NewPerson { name: format!("Person {n}"), role: role(n) }).collect();
    let start = Instant::now();
    as_ada.add_persons(&space, &new).unwrap();
    println!("{} persons at once: {:.1} s", new.len(), start.elapsed().as_secs_f64());
}
