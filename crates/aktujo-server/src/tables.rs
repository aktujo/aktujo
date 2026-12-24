// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the server keeps beside kernoid's tables and the spaces: which person an account is in which space – nowhere
//! else, so that no space tells who its persons are elsewhere –, the organisations, and which process works here.

use std::sync::{Arc, LazyLock};

use kernoid_db::{Collection, Field, Index, Part, Step};

/// The most characters of an account's id: as OpenID Connect allows.
pub(crate) const ACCOUNT: usize = 255;

static PART: LazyLock<Part> = LazyLock::new(|| {
    let organisations = Collection::new("aktujo_organisations")
        // As who signs people in calls it: a tenant's id, or [`crate::signing_in::ALL`] where a provider has none.
        .field(Field::text("organisation").max(200))
        // At the relay: whose its spaces are, and who founded them.
        .field(Field::id("tenant"))
        .field(Field::id("founder"))
        .key(&["organisation"])
        .index(Index::unique("tenant").up("tenant"));
    let persons = Collection::new("aktujo_persons")
        .field(Field::text("organisation").max(200))
        .field(Field::text("account").max(ACCOUNT))
        .field(Field::text("space").max(100))
        .field(Field::text("person").max(100))
        .key(&["organisation", "account", "space"])
        .index(Index::unique("person").up("organisation").up("space").up("person"))
        .belongs_to("aktujo_organisations", &["organisation"]);
    let process = Collection::new("aktujo_process")
        .field(Field::text("name").max(20))
        .field(Field::id("holder"))
        .field(Field::time("until"))
        .key(&["name"]);
    // Of a provider: who has been here, since it lists nobody. Kernoid's accounts are not kept twice.
    let accounts = Collection::new("aktujo_accounts")
        .field(Field::text("organisation").max(200))
        .field(Field::text("account").max(ACCOUNT))
        .field(Field::text("name").max(1000).optional())
        // One the provider has checked, in lower case.
        .field(Field::text("address").max(1000).optional())
        .key(&["organisation", "account"])
        .index(Index::new("address").up("organisation").up("address"));
    let first = [organisations, persons, process, accounts].map(Step::Create).to_vec();
    Part::declare("aktujo", vec![first]).expect("the declaration is sound")
});

pub(crate) fn part() -> &'static Part {
    &PART
}

pub(crate) fn organisations() -> &'static Arc<Collection> {
    PART.of("aktujo_organisations")
}

pub(crate) fn persons() -> &'static Arc<Collection> {
    PART.of("aktujo_persons")
}

pub(crate) fn accounts() -> &'static Arc<Collection> {
    PART.of("aktujo_accounts")
}

pub(crate) fn process() -> &'static Arc<Collection> {
    PART.of("aktujo_process")
}
