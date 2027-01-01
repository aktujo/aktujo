// SPDX-License-Identifier: AGPL-3.0-or-later
//! Accounts in spaces: which person each is, and what happens when one is added, leaves or is deleted
//! (`docs/rfc/0011-servers-and-accounts.md`, section 3).
//!
//! Everything here waits for the database and the node: on a thread that may block, never on a worker of the runtime.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::MutexGuard,
};

use aktujo_service::{
    ADMIN, Acting, AppError, HeldBack, Leaving, Member, NewPerson, NotAdded, PersonId, Persons, Sink, SpaceId,
    Workspace,
};
use kernoid_db::{Isolation, Object, op::is};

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

/// What an erasure left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Left {
    /// Spaces nobody is in any more, but whose documents are locked.
    pub locked: usize,
    /// Spaces in which something of theirs is not purged yet, or which are not removed yet, as changes of it are not shown
    /// yet ([`aktujo_service::HeldBack`]): [`Organisation::erasures_waiting`] says which.
    pub waiting: usize,
    /// When the last of these shows everything at the latest, in milliseconds since 1970.
    pub until: u64,
}

/// What is left of an erasure in a space, as changes of it are not shown yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    /// The account that is erased.
    pub account: String,
    pub space: SpaceId,
    /// What is not shown yet.
    pub held_back: HeldBack,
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
        // Told to everyone in the space, whether they may add someone or not.
        let there = self.act_as(asker)?.members(space)?;
        if let Some(row) = self.wait(self.db.get(self.one(&account.id, space)))? {
            let person: String = row.get("person")?;
            if there.iter().any(|member| member.person == person) {
                return Err(ServerError::Already);
            }
        }
        match self.add_all(asker, space, &[(account.clone(), role.to_owned())]) {
            Ok(added) => Ok(added.into_iter().next().expect("one was asked for")),
            Err(ServerError::NotAdded(refused)) => Err(refused.into_iter().next().expect("one was refused").1),
            Err(error) => Err(error),
        }
    }

    /// Adds many accounts to a space at once, each with a role, as `asker`, who needs the rights for it there: all of
    /// them, or none – then [`ServerError::NotAdded`] names every one that was refused. The space is folded once
    /// ([`Workspace::add_persons`]). Returns the person each is there, in the order given.
    pub fn add_all(&self, asker: &Account, space: &SpaceId, accounts: &[(Account, String)]) -> Result<Vec<PersonId>> {
        let mut workspace = self.act_as(asker)?;
        let new: Vec<_> =
            accounts.iter().map(|(of, role)| NewPerson { name: of.person_name(), role: role.clone() }).collect();
        // First: whoever may add nobody does not learn who is there.
        let mut refused: BTreeMap<usize, ServerError> = match workspace.may_add_all(space, &new) {
            Ok(()) => BTreeMap::new(),
            Err(NotAdded::Persons(refused)) => refused.into_iter().map(|(at, error)| (at, error.into())).collect(),
            Err(NotAdded::Space(error)) => return Err(error.into()),
        };
        let there: BTreeSet<String> = workspace.members(space)?.into_iter().map(|member| member.person).collect();
        let known: BTreeMap<String, String> =
            self.accounts_of(space)?.into_iter().map(|(person, account)| (account, person)).collect();
        // Of those who left and were not taken out of here to the end.
        let mut left = Vec::new();
        let mut asked = BTreeSet::new();
        for (at, (account, _)) in accounts.iter().enumerate() {
            let person = known.get(&account.id);
            if !asked.insert(account.id.as_str()) || person.is_some_and(|person| there.contains(person)) {
                refused.insert(at, ServerError::Already);
            } else if person.is_some() {
                left.push(account.id.as_str());
            }
        }
        if !refused.is_empty() {
            return Err(ServerError::NotAdded(refused.into_iter().collect()));
        }
        let added = workspace.add_persons(space, &new)?;
        drop(workspace);
        if let Err(error) = self.link_all(accounts.iter().map(|(account, _)| account).zip(&added), space, &left) {
            let mut workspace = self.lock();
            for person in &added {
                match workspace.erase_person(space, person) {
                    // They have no documents yet: nothing is left of them but who they were.
                    Ok(()) | Err(AppError::HeldBack(_)) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            return Err(error);
        }
        self.syncer().wake();
        Ok(added)
    }

    /// Everyone in a space besides the server, each with the account they are – as the server itself sees it: whether
    /// someone may know is for who calls this to decide. Without an account is who came in by an invitation.
    pub fn members(&self, space: &SpaceId) -> Result<Vec<(Option<String>, Member)>> {
        let members = self.lock().members(space)?;
        let mut accounts = self.accounts_of(space)?;
        // The server is who asks here.
        Ok(members.into_iter().filter(|m| !m.you).map(|m| (accounts.remove(&m.person), m)).collect())
    }

    /// The accounts in a space, by the person each is there.
    fn accounts_of(&self, space: &SpaceId) -> Result<BTreeMap<String, String>> {
        let there =
            tables::persons().by("person").when(is("organisation", self.name())).when(is("space", space.as_str()));
        self.wait(self.db.find(there))?.iter().map(|row| Ok((row.get("person")?, row.get("account")?))).collect()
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
    /// so that asking again finds it. So it is where changes are not shown yet: the person is out of the space, and the
    /// documents of theirs such changes are about are purged – or the space nobody is in removed – when this is asked again after
    /// that, or once somebody confirmed it ([`Organisation::erase_confirmed`]). Asked again after it failed halfway, it goes on.
    pub fn erase(&self, account: &str, keep_locked: bool) -> Result<Left> {
        let mut left = Left::default();
        for (space, person) in self.persons(account)? {
            let mut workspace = self.lock();
            if workspace.has_space(&space) {
                let held = match workspace.erase_person(&space, &person) {
                    Ok(()) => None,
                    Err(AppError::HeldBack(held)) => Some(held),
                    Err(error) => return Err(error.into()),
                };
                // A lock may be among what is not shown yet. A deleted organisation waits for none.
                if let Some(held) = held.filter(|_| keep_locked) {
                    left.waiting += 1;
                    left.until = left.until.max(held.until);
                    continue;
                }
                if workspace.others(&space)?.is_empty() {
                    if let Some(held) = workspace.held_back(&space)?.filter(|_| keep_locked) {
                        left.waiting += 1;
                        left.until = left.until.max(held.until);
                        continue;
                    }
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

    /// What erasures wait for, as changes are not shown yet – for an administrator, who may confirm one with
    /// [`Organisation::erase_confirmed`].
    pub fn erasures_waiting(&self) -> Result<Vec<Waiting>> {
        let rows = self.wait(self.db.find(tables::persons().all().when(is("organisation", self.name()))))?;
        let workspace = self.lock();
        let mut waiting = Vec::new();
        for row in rows {
            let (space, person): (SpaceId, PersonId) = (id(row.get("space")?)?, id(row.get("person")?)?);
            if !workspace.has_space(&space) || workspace.others(&space)?.contains(&person) {
                continue;
            }
            if let Some(held_back) = workspace.erasure_held_back(&space, &person)? {
                waiting.push(Waiting { account: row.get("account")?, space, held_back });
            }
        }
        Ok(waiting)
    }

    /// Goes on with the erasure of an account in a space although changes are not shown yet: an administrator was shown them
    /// and confirmed it with their code ([`aktujo_service::HeldBack::code`]). They are lost with what is deleted. Documents
    /// locked already stay, and with them a space nobody is in.
    pub fn erase_confirmed(&self, account: &str, space: &SpaceId, code: &str) -> Result<()> {
        let none = || AppError::NotFound("no erasure waits there".into());
        let person = self.persons(account)?.remove(space).ok_or_else(none)?;
        let mut workspace = self.lock();
        if !workspace.has_space(space) || workspace.others(space)?.contains(&person) {
            return Err(none().into());
        }
        workspace.erase_person_confirmed(space, &person, code)?;
        let empty = workspace.others(space)?.is_empty();
        if empty && workspace.has_locked(space)? {
            return Ok(());
        }
        drop(workspace);
        if empty {
            self.remove_space(space)?;
        }
        self.wait(self.db.remove(self.one(account, space)))?;
        self.syncer().wake();
        Ok(())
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
        self.link_all([(account, person)], space, &[])
    }

    /// Notes which person each account is in a space, all or none, and forgets who the accounts of `left` were there.
    fn link_all<'a>(
        &self,
        persons: impl IntoIterator<Item = (&'a Account, &'a PersonId)>,
        space: &SpaceId,
        left: &[&str],
    ) -> Result<()> {
        self.wait(async {
            // What is written is decided already; the keys keep two of an account from being there.
            let mut tx = self.db.begin(Isolation::Locked).await?;
            for account in left {
                tx.remove(self.one(account, space)).await?;
            }
            for (account, person) in persons {
                let row = Object::new()
                    .set("organisation", self.name())
                    .set("account", account.id.as_str())
                    .set("space", space.as_str())
                    .set("person", person.to_string());
                tx.insert(tables::persons(), row).await?;
            }
            tx.commit().await
        })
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
