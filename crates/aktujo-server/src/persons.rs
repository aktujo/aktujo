// SPDX-License-Identifier: AGPL-3.0-or-later
//! Accounts in spaces: which person each is, and what happens when one is added, leaves or is deleted
//! (`docs/rfc/0011-servers-and-accounts.md`, section 3).
//!
//! Everything here waits for the database and the node: on a thread that may block, never on a worker of the runtime.

use std::sync::MutexGuard;

use aktujo_service::{ADMIN, Acting, AppError, Leaving, PersonId, Persons, Sink, SpaceId, Workspace};
use kernoid_db::{Object, op::is};

use crate::{Organisation, Result, ServerError, tables};

/// The most characters of a person's name.
const NAME: usize = 100;

/// An account of an organisation, as who signs people in knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// Its id there.
    pub id: String,
    /// The name people read.
    pub name: String,
    /// What it signs in with.
    pub address: String,
}

impl Account {
    /// The name its persons get: a name of a person has a letter at least, and an end.
    fn person_name(&self) -> String {
        let of = |text: &str| -> String {
            text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(NAME).collect::<String>().trim().into()
        };
        [of(&self.name), of(&self.address)].into_iter().find(|name| !name.is_empty()).unwrap_or_else(|| "?".into())
    }
}

/// What an erasure left: spaces nobody is in any more, but whose documents are locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Left {
    /// How many such spaces.
    pub locked: usize,
}

impl Organisation {
    /// The person an account is, in each space it is in.
    pub fn persons(&self, account: &str) -> Result<Persons> {
        let rows = self.wait(self.db.find(self.of_account(account)))?;
        rows.iter().map(|row| Ok((id(row.get("space")?)?, id(row.get("person")?)?))).collect()
    }

    /// The persons an account is, each with the name the account has now.
    pub(crate) fn seen_by(&self, account: &Account) -> Result<Persons> {
        let persons = self.persons(&account.id)?;
        let mut workspace = self.lock();
        let name = account.person_name();
        for (space, person) in &persons {
            // What was asked does not wait for a name.
            if let Err(error) = workspace.keep_name(space, person, &name) {
                tracing::warn!(%space, %error, "a person's name was not brought up to date");
            }
        }
        Ok(persons)
    }

    /// The workspace as an account sees it, and writing as its persons – whose names are the account's.
    pub fn act_as(&self, account: &Account) -> Result<Acting<MutexGuard<'_, Workspace>>> {
        let persons = self.seen_by(account)?;
        Ok(Acting::new(self.lock(), Some(persons)))
    }

    /// Founds a space for an account, which becomes its first admin.
    pub fn found_for(&self, account: &Account, name: &str) -> Result<SpaceId> {
        let space = self.found_space(name)?;
        let made = self
            .lock()
            .add_person(&space, &account.person_name(), ADMIN)
            .map_err(ServerError::from)
            .and_then(|person| self.link(account, &space, &person));
        if let Err(error) = made {
            self.remove_space(&space)?;
            return Err(error);
        }
        self.syncer().wake();
        Ok(space)
    }

    /// Adds an account to a space with a role, as `asker`, who needs the rights for it there.
    pub fn add(&self, asker: &Account, space: &SpaceId, account: &Account, role: &str) -> Result<PersonId> {
        let mut workspace = self.act_as(asker)?;
        let there = workspace.members(space)?;
        if let Some(row) = self.wait(self.db.get(self.one(&account.id, space)))? {
            let person: String = row.get("person")?;
            if there.iter().any(|member| member.person == person) {
                return Err(ServerError::Already);
            }
            // Of one who left and was not taken out of here to the end.
            self.wait(self.db.remove(self.one(&account.id, space)))?;
        }
        let person = workspace.add_person(space, &account.person_name(), role)?;
        drop(workspace);
        if let Err(error) = self.link(account, space, &person) {
            self.lock().erase_person(space, &person)?;
            return Err(error);
        }
        self.syncer().wake();
        Ok(person)
    }

    /// Takes a person out of a space, as `asker`; their documents go as `leaving` says.
    pub fn remove(&self, asker: &Account, space: &SpaceId, person: &PersonId, leaving: Leaving) -> Result<()> {
        self.act_as(asker)?.remove_person(space, person, leaving)?;
        let theirs = tables::persons()
            .by("person")
            .when(is("organisation", self.name()))
            .when(is("space", space.as_str()))
            .when(is("person", person.to_string()));
        for row in self.wait(self.db.find(theirs))? {
            self.wait(self.db.remove(self.one(&row.get::<String>("account")?, space)))?;
        }
        self.syncer().wake();
        Ok(())
    }

    /// How many spaces others are in too have nobody but this account as admin.
    pub fn sole_admin_of(&self, account: &str) -> Result<usize> {
        let persons = self.persons(account)?;
        let workspace = self.lock();
        let mut found = 0;
        for (space, person) in &persons {
            let Ok(members) = workspace.members(space) else { continue };
            let own = person.to_string();
            let admin = members.iter().any(|member| member.person == own && member.role == ADMIN);
            if admin && !workspace.has_other_admin(space, person)? && workspace.others(space)?.len() > 1 {
                found += 1;
            }
        }
        Ok(found)
    }

    /// Forgets an account in every space: its persons, their names and their documents. A space nobody is in then is
    /// removed – unless documents in it are locked: with `keep_locked` it stays, and so does the note of who was in it,
    /// so that asking again finds it. Asked again after it failed halfway, it goes on.
    pub fn erase(&self, account: &str, keep_locked: bool) -> Result<Left> {
        let mut left = Left::default();
        for (space, person) in self.persons(account)? {
            let mut workspace = self.lock();
            if workspace.has_space(&space) {
                workspace.erase_person(&space, &person)?;
                if workspace.others(&space)?.is_empty() {
                    if keep_locked && workspace.has_locked(&space)? {
                        left.locked += 1;
                        continue;
                    }
                    drop(workspace);
                    self.remove_space(&space)?;
                }
            } else {
                // Forgotten by the node already, before the relay was told.
                drop(workspace);
                self.remove_space(&space)?;
            }
            self.wait(self.db.remove(self.one(account, &space)))?;
        }
        self.syncer().wake();
        Ok(left)
    }

    /// Everything the spaces hold of an account, written to `sink`: a folder for each space, named after its id.
    pub fn export(&self, account: &str, sink: &mut dyn Sink) -> Result<()> {
        for (space, person) in self.persons(account)? {
            let mut below = Below { folder: space.as_str().to_owned(), sink };
            match aktujo_service::export_person(|| self.lock(), &space, &person, &mut below) {
                Ok(exported) if exported.missing > 0 => {
                    return Err(ServerError::Node(format!("{} originals could not be read", exported.missing)));
                }
                Ok(_) | Err(AppError::NotFound(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Which of `ids` are documents an account owns.
    pub fn owned(&self, account: &str, ids: &[String]) -> Result<Vec<String>> {
        let persons = self.persons(account)?;
        let workspace = self.lock();
        let is_owned = |id: &str| {
            persons.iter().any(|(space, person)| {
                id.parse()
                    .is_ok_and(|id| workspace.document(space, &id).is_ok_and(|d| d.owner.person() == Some(person)))
            })
        };
        Ok(ids.iter().filter(|id| is_owned(id)).cloned().collect())
    }

    /// Removes a space for good, here and at the relay.
    pub(crate) fn remove_space(&self, space: &SpaceId) -> Result<()> {
        let mut workspace = self.lock();
        if workspace.has_space(space) {
            workspace.forget_space(space)?;
        }
        drop(workspace);
        self.wait(self.relay.remove_space(self.founder.tenant, space.as_str()))?;
        Ok(())
    }

    fn link(&self, account: &Account, space: &SpaceId, person: &PersonId) -> Result<()> {
        let row = Object::new()
            .set("organisation", self.name())
            .set("account", account.id.as_str())
            .set("space", space.as_str())
            .set("person", person.to_string());
        self.wait(self.db.insert(tables::persons(), row))?;
        Ok(())
    }

    fn of_account(&self, account: &str) -> kernoid_db::Find {
        tables::persons().all().when(is("organisation", self.name())).when(is("account", account))
    }

    fn one(&self, account: &str, space: &SpaceId) -> kernoid_db::One {
        tables::persons().at([self.name(), account, space.as_str()])
    }

    fn wait<T>(&self, work: impl Future<Output = std::result::Result<T, kernoid_db::Error>>) -> Result<T> {
        Ok(self.runtime.block_on(work)?)
    }
}

fn id<T: std::str::FromStr>(text: String) -> Result<T> {
    text.parse().map_err(|_| ServerError::Node(format!("{text:?} is not an id")))
}

/// What is written goes into a folder of another export.
struct Below<'a> {
    folder: String,
    sink: &'a mut dyn Sink,
}

impl Sink for Below<'_> {
    fn file(&mut self, path: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.sink.file(&format!("{}/{path}", self.folder), bytes)
    }

    fn finish(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
