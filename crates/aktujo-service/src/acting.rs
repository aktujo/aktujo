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
    fmt,
    ops::{Deref, DerefMut},
};

use aktujo_core::{ADMIN, Audience, Owner, PersonEvent, Right, SpaceEvent, To, day_of, server_role, space_name};
use kernoid_crypt::stream::{Permission, PersonId};
use kernoid_spaces::{now_ms, store::streams::Parent};

use crate::{
    AppError, GroupView, SERVER, SpaceId, StreamId, View, Workspace, access::suggested, changes::Parts, permissions_of,
};

/// The person someone is in each space they are in.
pub type Persons = BTreeMap<SpaceId, PersonId>;

/// A person to add ([`Workspace::add_persons`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPerson {
    /// The name people read.
    pub name: String,
    /// The role, by its identity.
    pub role: String,
}

/// Why persons were not added: none of them was.
#[derive(Debug)]
pub enum NotAdded {
    /// These were refused, by their place in the list, each with why.
    Persons(Vec<(usize, AppError)>),
    /// It is about none of them.
    Space(AppError),
}

impl fmt::Display for NotAdded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NotAdded::Persons(refused) => {
                for (n, (place, error)) in refused.iter().enumerate() {
                    let before = if n == 0 { "" } else { "; " };
                    write!(f, "{before}person {}: {error}", place + 1)?;
                }
                Ok(())
            }
            NotAdded::Space(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for NotAdded {}

impl From<AppError> for NotAdded {
    fn from(error: AppError) -> Self {
        NotAdded::Space(error)
    }
}

/// The first of what is wrong.
impl From<NotAdded> for AppError {
    fn from(refused: NotAdded) -> Self {
        match refused {
            NotAdded::Persons(refused) => refused.into_iter().next().expect("one at least was refused").1,
            NotAdded::Space(error) => error,
        }
    }
}

/// A person that can be added.
struct Checked {
    name: String,
    role: String,
    permissions: BTreeSet<Permission>,
}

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
        let told = |event: &kernoid_core::log::EventHash| {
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
        let new = NewPerson { name: name.into(), role: role.into() };
        let added = self.add_persons(space, &[new]).map_err(AppError::from)?;
        Ok(added.into_iter().next().expect("one was asked for"))
    }

    /// Adds persons to a space, many at once, each as [`Workspace::add_person`] does: all of them are checked before
    /// anything is written – if one is refused, none is added, and every one refused is named. The space is folded once.
    /// Returns who they are, in the order given.
    ///
    /// If the store or the relay fails while writing, those added so far are taken out again; what cannot be taken out
    /// either – the relay is still away – stays in the space, as persons without a device.
    pub fn add_persons(&mut self, space: &SpaceId, persons: &[NewPerson]) -> Result<Vec<PersonId>, NotAdded> {
        self.may_add_persons(space)?;
        self.may_write(space)?;
        let checked = self.check_new(space, persons)?;
        if checked.is_empty() {
            return Ok(Vec::new());
        }
        let above = self.streams.space_stream(space).map_err(AppError::from)?;
        let mut added = Vec::with_capacity(persons.len());
        let written = checked.into_iter().try_for_each(|new| self.write_new(space, &above, new, &mut added));
        // What was written before an error counts too.
        let folded = self.refresh(space);
        if let Err(error) = written.and(folded) {
            let acting = self.acting.take();
            for person in &added {
                // The first error is the one to tell; there is nothing left to try for this one.
                let _ = self.erase_person(space, person);
            }
            self.acting = acting;
            self.look_as_acting();
            return Err(error.into());
        }
        Ok(added)
    }

    /// Whether [`Workspace::add_persons`] would add them.
    pub fn may_add_all(&self, space: &SpaceId, persons: &[NewPerson]) -> Result<(), NotAdded> {
        self.may_add_persons(space)?;
        self.may_write(space)?;
        self.check_new(space, persons).map(drop)
    }

    /// Checks persons to be added, each by itself.
    fn check_new(&self, space: &SpaceId, persons: &[NewPerson]) -> Result<Vec<Checked>, NotAdded> {
        let view = self.view(space)?;
        let roles = view.access.roles();
        let author = self.author(space)?;
        let mine = self.permissions(space)?.unwrap_or_default();
        let check = |new: &NewPerson| {
            let name = aktujo_core::access::name(&new.name)?;
            let Some(role) = roles.get(&new.role) else {
                return Err(AppError::NotFound(format!("no role {:?}", new.role)));
            };
            // Whoever is not in the space yet had no role before: anyone stands for them.
            let given = SpaceEvent::RoleGiven { person: PersonId::generate(), role: new.role.clone() };
            view.access.check_space(&author, &given).map_err(AppError::NotAllowed)?;
            let permissions = permissions_of(&role.rights);
            if let Some(more) = permissions.iter().find(|p| !mine.contains(p)) {
                return Err(AppError::NotAllowed(format!("this device may not give {more:?}: it has not got it")));
            }
            Ok(Checked { name, role: new.role.clone(), permissions })
        };
        let mut checked = Vec::with_capacity(persons.len());
        let mut refused = Vec::new();
        for (place, new) in persons.iter().enumerate() {
            match check(new) {
                Ok(new) => checked.push(new),
                Err(error) => refused.push((place, error)),
            }
        }
        if refused.is_empty() { Ok(checked) } else { Err(NotAdded::Persons(refused)) }
    }

    /// Writes a new person, without folding the space: the person, their role and their name.
    fn write_new(
        &mut self,
        space: &SpaceId,
        above: &StreamId,
        new: Checked,
        added: &mut Vec<PersonId>,
    ) -> Result<(), AppError> {
        let permissions: Vec<_> = new.permissions.iter().copied().collect();
        let (person, _) = self.streams.add_person(space, None, &permissions)?;
        added.push(person.clone());
        // Said only if it is another than they have by what their devices may do.
        if suggested(&new.permissions) != new.role {
            self.put(space, above, &SpaceEvent::RoleGiven { person: person.clone(), role: new.role })?;
        }
        let stream = self.streams.new_stream(space, &Parent::Stream(above.clone()))?;
        self.put(space, &stream, &PersonEvent::PersonNamed { person: person.clone(), name: new.name })?;
        self.put(space, above, &SpaceEvent::PersonNameKept { person, stream })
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

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use aktujo_core::{GUEST, Role, USER};
    use kernoid_spaces::{
        store::Store,
        transport::{Transport, default_transport},
    };

    use super::*;
    use crate::changes::tests::{acting, server};

    fn new(name: &str, role: &str) -> NewPerson {
        NewPerson { name: name.into(), role: role.into() }
    }

    /// What the space stream says, with who said it for whom – the persons by their names.
    fn told(w: &Workspace, space: &SpaceId) -> Vec<String> {
        let view = w.whole(space).unwrap();
        // The server has no name.
        let server = w.streams.person(space).unwrap().to_string();
        let named = |text: String| {
            let text = text.replace(&server, "the server");
            let text = view.names.iter().fold(text, |text, (id, name)| text.replace(&id.to_string(), name));
            view.access.name_streams.iter().fold(text, |text, (person, stream)| {
                text.replace(&stream.to_string(), &format!("name of {}", view.names[person]))
            })
        };
        let log = w.streams.log(space, &w.streams.space_stream(space).unwrap()).unwrap();
        log.ordered().into_iter().map(|(_, event)| named(format!("{} {:?}", event.kind, event.members))).collect()
    }

    /// Each person, with what they may do.
    fn there(w: &Workspace, space: &SpaceId) -> Vec<String> {
        let members = w.members(space).unwrap().into_iter();
        let mut there: Vec<_> = members
            .map(|m| {
                let may: Vec<_> = m.devices.iter().map(|device| &device.permissions).collect();
                format!("{:?} {} {:?} {may:?}", m.name, m.role, m.rights)
            })
            .collect();
        there.sort();
        there
    }

    #[test]
    fn many_persons_at_once_are_added_as_one_by_one() {
        let persons = [
            new("Cleo", USER),
            new("  Dan \t Doe ", GUEST),
            new("Eve", ADMIN),
            new("Finn", "keeper"),
            new("Gil", "looker"),
        ];
        let spaces = [true, false].map(|at_once| {
            let (mut w, space, ada, _) = server();
            for (id, rights) in
                [("keeper", vec![Right::Read, Right::Write, Right::Purge]), ("looker", vec![Right::Read])]
            {
                let role = Role { id: id.into(), name: id.into(), rights: rights.into_iter().collect() };
                w.define_role(&space, role).unwrap();
            }
            let mut as_ada = acting(&mut w, &space, &ada);
            let added = if at_once {
                as_ada.add_persons(&space, &persons).unwrap()
            } else {
                persons.iter().map(|p| as_ada.add_person(&space, &p.name, &p.role).unwrap()).collect()
            };
            let members = as_ada.members(&space).unwrap();
            let names =
                added.iter().map(|id| members.iter().find(|m| m.person == id.to_string()).unwrap().name.clone());
            let names: Vec<_> = names.map(Option::unwrap).collect();
            assert_eq!(names, ["Cleo", "Dan Doe", "Eve", "Finn", "Gil"], "in the order given");
            drop(as_ada);
            assert_eq!(w.conflicts(&space).unwrap(), Vec::<String>::new());
            (told(&w, &space), there(&w, &space))
        });
        assert_eq!(spaces[0], spaces[1]);
        assert_eq!(spaces[0].1.len(), 8);
    }

    #[test]
    fn if_one_is_refused_none_is_added_and_each_is_named() {
        let (mut w, space, ada, bob) = server();
        let before = (told(&w, &space), there(&w, &space));
        let long = "x".repeat(101);
        let persons = [new("Cleo", USER), new(" ", USER), new("Dan", "boss"), new(&long, GUEST), new("Eve", SERVER)];
        let error = acting(&mut w, &space, &ada).add_persons(&space, &persons).unwrap_err();
        assert!(error.to_string().starts_with("person 2: "), "{error}");
        let NotAdded::Persons(refused) = error else { panic!("{error}") };
        assert_eq!(refused.iter().map(|(place, _)| *place).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert!(matches!(refused[1].1, AppError::NotFound(_)) && matches!(refused[3].1, AppError::NotAllowed(_)));

        // Who may add nobody is told that, whatever is wrong with the persons.
        let error = acting(&mut w, &space, &bob).add_persons(&space, &persons).unwrap_err();
        assert!(matches!(error, NotAdded::Space(AppError::NotAllowed(_))), "{error}");
        assert_eq!(acting(&mut w, &space, &ada).add_persons(&space, &[]).unwrap(), []);
        assert_eq!((told(&w, &space), there(&w, &space)), before);
    }

    /// A way to the relay on which the third new record of the roster is refused once.
    struct Refusing(Arc<dyn Transport>, AtomicUsize);

    impl Transport for Refusing {
        fn send(
            &self,
            method: &str,
            url: &str,
            headers: &[(&str, &str)],
            body: Option<Vec<u8>>,
        ) -> Result<(u16, Vec<u8>), String> {
            if method == "POST" && url.ends_with("/roster") && self.1.fetch_sub(1, Ordering::SeqCst) == 1 {
                return Ok((500, br#"{"error":"not now"}"#.to_vec()));
            }
            self.0.send(method, url, headers, body)
        }
    }

    #[test]
    fn who_was_added_before_the_relay_failed_is_taken_out_again() {
        let way = Arc::new(Refusing(default_transport(), AtomicUsize::new(usize::MAX)));
        let store = Box::new(Store::in_memory().unwrap());
        let mut w = Workspace::on_server(store, way.clone(), "server").unwrap();
        let space = w.found_at("School", &kernoid_relay::testing::start(crate::CRYPT_DOMAIN.scheme)).unwrap();
        let ada = w.add_person(&space, "Ada", ADMIN).unwrap();
        let before = there(&w, &space);
        way.1.store(3, Ordering::SeqCst);
        let persons = ["Cleo", "Dan", "Eve", "Finn"].map(|name| new(name, USER));
        let mut as_ada = acting(&mut w, &space, &ada);
        let error = as_ada.add_persons(&space, &persons).unwrap_err();
        assert!(matches!(error, NotAdded::Space(_)), "{error}");
        assert_eq!(as_ada.me(&space).unwrap(), ada, "still answering for her");
        assert_eq!(there(&as_ada, &space).len(), before.len());
        assert_eq!(as_ada.add_persons(&space, &persons).unwrap().len(), 4);
        drop(as_ada);
        assert_eq!(there(&w, &space).len(), before.len() + 4);
        assert_eq!(w.conflicts(&space).unwrap(), Vec::<String>::new());
    }
}
