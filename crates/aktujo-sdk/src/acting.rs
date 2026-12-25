// SPDX-License-Identifier: MIT
//! Answering for people (`docs/rfc/0011-servers-and-accounts.md`, section 5): a server holds every key of its spaces and
//! acts for those who ask it. While it acts for someone, the workspace shows what that person sees – their audience,
//! nothing else – and what is written names them ([`crate::access::FOR`]): their rights count, not the server's.
//!
//! What a person sees is made in one place, [`View::seen_by`], and every query and command looks through
//! [`Workspace::view`]. It is what a device of the person could open, but that it ends at once: a device keeps what it
//! read before.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::{Deref, DerefMut},
};

use aktujo_core::{ADMIN, Audience, Owner, Right, SpaceEvent, To, day_of, server_role, space_name};
use kernoid_crypt::stream::PersonId;
use kernoid_spaces::now_ms;

use crate::{AppError, GroupView, SERVER, SpaceId, StreamId, View, Workspace, changes::Parts, permissions_of};

/// The person someone is in each space they are in.
pub type Persons = BTreeMap<SpaceId, PersonId>;

/// How many views of persons are kept to be shown again, before they are made anew.
const SEEN: usize = 64;

/// A workspace that answers for someone, until it is dropped: `W` is what gives the workspace – a lock on it, or
/// `&mut`.
#[derive(Debug)]
pub struct Acting<W: DerefMut<Target = Workspace>>(W);

impl<W: DerefMut<Target = Workspace>> Acting<W> {
    /// Lets `workspace` answer for who is `persons` – in a space they are not in, there is nothing for them. `None`:
    /// for the person of this device, as without it.
    pub fn new(mut workspace: W, persons: Option<Persons>) -> Self {
        workspace.acting = persons;
        workspace.look_as_acting();
        Acting(workspace)
    }
}

impl<W: DerefMut<Target = Workspace>> Deref for Acting<W> {
    type Target = Workspace;

    fn deref(&self) -> &Workspace {
        &self.0
    }
}

impl<W: DerefMut<Target = Workspace>> DerefMut for Acting<W> {
    fn deref_mut(&mut self) -> &mut Workspace {
        &mut self.0
    }
}

impl<W: DerefMut<Target = Workspace>> Drop for Acting<W> {
    fn drop(&mut self) {
        self.0.acting = None;
    }
}

impl View {
    /// Whether something of `owner` with `audience` is shown to a person directly – not through a folder.
    pub(crate) fn shows(&self, person: &PersonId, owner: &Owner, audience: &Audience, today: &str) -> bool {
        owner.person() == Some(person)
            || audience.holding(today).any(|to| match to {
                To::Space => true,
                To::Person { person: shown } => shown == person,
                To::Group { group } => self.groups.get(group).is_some_and(|group| group.persons.contains(person)),
            })
    }

    /// The streams of the documents and folders a person sees: what is shown to them, and all that is in a folder shown
    /// to them, down to the bottom. None without the right to read.
    pub(crate) fn streams_seen_by(&self, person: &PersonId, today: &str) -> BTreeSet<StreamId> {
        if !self.access.rights_of(person, None).contains(&Right::Read) {
            return BTreeSet::new();
        }
        let documents = self
            .by_stream
            .iter()
            .filter(|(_, id)| self.documents.get(id).is_some_and(|d| self.shows(person, &d.owner, &d.audience, today)));
        let mut seen: BTreeSet<StreamId> = documents.map(|(stream, _)| stream.clone()).collect();
        let shown = self.folders.values().filter(|f| self.shows(person, &f.owner, &f.settings.audience, today));
        let mut next: Vec<StreamId> = shown.map(|folder| folder.id.clone()).collect();
        while let Some(id) = next.pop() {
            if seen.insert(id.clone())
                && let Some(folder) = self.folders.get(&id)
            {
                seen.extend(folder.documents.iter().cloned());
                next.extend(folder.folders.iter().cloned());
            }
        }
        seen
    }

    /// The state of the space as a person sees it.
    pub(crate) fn seen_by(&self, person: &PersonId, today: &str) -> View {
        let seen = self.streams_seen_by(person, today);
        let groups = self.groups.iter().filter_map(|(id, group)| {
            if group.persons.contains(person) || group.made_by.as_ref() == Some(person) {
                return Some((id.clone(), group.clone()));
            }
            let closed = GroupView { persons: BTreeSet::new(), open: false, made_by: None, ..group.clone() };
            group.listed.then(|| (id.clone(), closed))
        });
        let groups: BTreeMap<StreamId, GroupView> = groups.collect();
        // What did not apply is told to those who see where it was written.
        let told = |event: &kernoid_base::log::EventHash| {
            self.refused_in
                .get(event)
                .is_none_or(|stream| seen.contains(stream) || groups.get(stream).is_some_and(|group| group.open))
        };
        let of_seen = |stream: &StreamId| seen.contains(stream);
        View {
            name: self.name.clone(),
            documents: self.documents.only(|id| self.streams.get(id).is_some_and(of_seen)),
            kinds: self.kinds.clone(),
            skipped: self.skipped.iter().filter(|s| told(s.event())).cloned().collect(),
            kind_skipped: self.kind_skipped.clone(),
            streams: self.streams.iter().filter(|(_, s)| of_seen(s)).map(|(d, s)| (d.clone(), s.clone())).collect(),
            by_stream: self.by_stream.iter().filter(|(s, _)| of_seen(s)).map(|(s, d)| (s.clone(), d.clone())).collect(),
            originals: self
                .originals
                .iter()
                .filter_map(|(hash, kept)| {
                    let kept: Vec<_> = kept.iter().filter(|(stream, _)| of_seen(stream)).cloned().collect();
                    (!kept.is_empty()).then_some((*hash, kept))
                })
                .collect(),
            access: self.access.clone(),
            folders: self.folders.iter().filter(|(s, _)| of_seen(s)).map(|(s, f)| (s.clone(), f.clone())).collect(),
            names: self.names.clone(),
            links: self.links.iter().filter(|(_, l)| of_seen(&l.stream)).map(|(i, l)| (i.clone(), l.clone())).collect(),
            refused: self.refused.iter().filter(|(hash, _)| told(hash)).cloned().collect(),
            refused_in: self.refused_in.clone(),
            groups,
            parts: Parts::default(),
        }
    }
}

impl Workspace {
    /// Makes the state of each space as whoever the workspace answers for sees it, unless it is there from today.
    pub(crate) fn look_as_acting(&mut self) {
        let Some(persons) = &self.acting else { return };
        let today = day_of(now_ms());
        if self.seen.len() > SEEN {
            self.seen.clear();
        }
        for (space, person) in persons {
            let at = (space.clone(), person.clone());
            if self.seen.get(&at).is_some_and(|(day, _)| *day == today) {
                continue;
            }
            self.seen.remove(&at);
            let Some(whole) = self.views.get(space) else { continue };
            if self.streams.roster(space).is_ok_and(|roster| roster.person(person).is_some()) {
                self.seen.insert(at, (today.clone(), whole.seen_by(person, &today)));
            }
        }
    }

    /// Refuses what is about this device, not about the person the workspace answers for.
    pub(crate) fn not_acting(&self) -> Result<(), AppError> {
        match &self.acting {
            None => Ok(()),
            Some(_) => Err(AppError::NotAllowed("this is not done through a server".into())),
        }
    }

    /// Refuses to take from a space at a server its last admin: there is no device that founded it, whose person could
    /// give the role again.
    pub(crate) fn keeps_an_admin(&self, space: &SpaceId, person: &PersonId) -> Result<(), AppError> {
        let last = self.acting.is_some()
            && self.whole(space)?.access.role_of(person, None) == ADMIN
            && !self.has_other_admin(space, person)?;
        if last {
            Err(AppError::NotAllowed("the last admin of the space: name another one first".into()))
        } else {
            Ok(())
        }
    }

    // For servers

    /// Founds a space with a name at a relay, for a server ([`Workspace::on_server`]): it gives itself the role
    /// [`SERVER`], so that it can act for the persons it adds ([`Workspace::add_person`]).
    pub fn found_at(&mut self, name: &str, relay: &str) -> Result<SpaceId, AppError> {
        self.not_acting()?;
        let name = space_name(name)?;
        // The code that would bring the server's person back opens nothing the server's own key does not.
        let (space, _) = self.streams.found(relay, None, Some("Server"), Some("Server"))?;
        self.refresh(&space)?;
        self.write_space(&space, &SpaceEvent::SpaceNamed { name })?;
        self.write_space(&space, &SpaceEvent::RoleDefined { role: server_role() })?;
        let person = self.me(&space)?;
        self.write_space(&space, &SpaceEvent::RoleGiven { person, role: SERVER.into() })?;
        Ok(space)
    }

    /// Whether who asks may add persons to a space.
    pub fn may_add_persons(&self, space: &SpaceId) -> Result<(), AppError> {
        self.may(space, Right::Members)?;
        self.may(space, Right::Roles)
    }

    /// Adds a person to a space without asking them, with a name – erasable, in a stream of its own – and a role. For
    /// the accounts of a server: the person has no device yet; a recovery code for the first one is kept with the space.
    /// Needs `members` and `roles`.
    pub fn add_person(&mut self, space: &SpaceId, name: &str, role: &str) -> Result<PersonId, AppError> {
        aktujo_core::access::name(name)?;
        self.may_add_persons(space)?;
        let Some(rights) = self.view(space)?.access.roles().get(role).map(|role| role.rights.clone()) else {
            return Err(AppError::NotFound(format!("no role {role:?}")));
        };
        let permissions: Vec<_> = permissions_of(&rights).into_iter().collect();
        let (person, _) = self.streams.add_person(space, None, &permissions)?;
        self.refresh(space)?;
        self.give_role(space, &person, role)?;
        self.name_person(space, person.clone(), name)?;
        Ok(person)
    }

    /// Keeps the name of a person as the server's account of them has it, whatever the person may write themselves. Too
    /// long a name is cut; without one, the name stays as it is.
    pub fn keep_name(&mut self, space: &SpaceId, person: &PersonId, name: &str) -> Result<(), AppError> {
        self.not_acting()?;
        let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect();
        if name.trim().is_empty() || self.streams.roster(space)?.person(person).is_none() {
            return Ok(());
        }
        self.name_person(space, person.clone(), &name)
    }

    /// The persons of a space besides the server.
    pub fn others(&self, space: &SpaceId) -> Result<Vec<PersonId>, AppError> {
        let own = self.streams.person(space)?;
        Ok(self.streams.roster(space)?.persons().map(|p| p.id.clone()).filter(|p| *p != own).collect())
    }

    /// Whether the space is here.
    pub fn has_space(&self, space: &SpaceId) -> bool {
        self.views.contains_key(space)
    }

    /// Whether a document of a space is locked, whoever sees it.
    pub fn has_locked(&self, space: &SpaceId) -> Result<bool, AppError> {
        let documents = &self.whole(space)?.documents;
        Ok(documents.active().chain(documents.trashed()).any(|document| document.is_locked()))
    }

    /// Forgets a space with all that is kept of it here; its relay is told by the server.
    pub fn forget_space(&mut self, space: &SpaceId) -> Result<(), AppError> {
        self.not_acting()?;
        let view = self.views.get_mut(space).ok_or_else(|| crate::no_space(space))?;
        // Out of the search index first.
        *view = View { name: view.name.take(), ..View::default() };
        self.index(space)?;
        self.streams.forget(space)?;
        self.views.remove(space);
        self.synced.remove(space);
        self.waiting.remove(space);
        self.seen.retain(|(of, _), _| of != space);
        Ok(())
    }

    /// Whether a space has a person with the role [`ADMIN`] besides `person` – and besides the server.
    pub fn has_other_admin(&self, space: &SpaceId, person: &PersonId) -> Result<bool, AppError> {
        let access = &self.whole(space)?.access;
        Ok(self.streams.roster(space)?.persons().any(|p| p.id != *person && access.role_of(&p.id, None) == ADMIN))
    }
}
