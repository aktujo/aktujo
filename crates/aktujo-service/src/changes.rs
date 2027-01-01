// SPDX-License-Identifier: MIT
//! Folding only what changed in a space. Its state is folded from all its streams when it is opened; after a change
//! that would take the longer the more documents there are. The store notes which streams were written
//! ([`crate::kept::Changes`]), and what a stream says of a document, a folder or a group is folded from that stream
//! again, with what depends on it: folders on the owners and audiences of the documents filed in them, links and the
//! search index on both, what persons see on all of it.
//!
//! All of the space is folded again ([`Workspace::fold`]) when what every event is checked against changes – the
//! roster and the space stream: rights, roles, settings, kinds –, when a person's name does, and once a day, since
//! audiences may end. Both ways lead to the same state.

use std::collections::{BTreeMap, BTreeSet};

use aktujo_core::doc::{DocumentEvent, Documents, Skipped};
use aktujo_core::{GROUP_KINDS, LINK_KINDS, ORIGINAL_KINDS, OriginalEvent, Right, day_of};
use kernoid_core::log::{Event, EventHash, Log};
use kernoid_crypt::stream::PersonId;
use kernoid_spaces::{now_ms, store::streams::StreamBackend as _, streams::AUDIENCE};

use crate::{
    AppError, DocumentId, FolderView, Sha256Hash, SpaceId, StreamId, View, Workspace,
    access::Access,
    folders::{self, Around},
    held::Held,
    sharing,
};

/// The streams each original is kept in, with its parts there.
type Originals = BTreeMap<Sha256Hash, Vec<(StreamId, Vec<Sha256Hash>)>>;

/// Events that were not allowed, with why.
type Refused = Vec<(EventHash, String)>;

/// What a stream is about, told by its first event of a kind that says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sort {
    Document,
    Folder,
    Person,
    Group,
    /// Nothing yet.
    None,
}

impl Sort {
    pub(crate) fn of(log: &Log) -> Sort {
        log.ordered()
            .into_iter()
            .find_map(|(_, event)| match event.kind.as_str() {
                "document_added" => Some(Sort::Document),
                "folder_made" => Some(Sort::Folder),
                "person_named" => Some(Sort::Person),
                kind if kind == AUDIENCE || GROUP_KINDS.contains(&kind) => Some(Sort::Group),
                _ => None,
            })
            .unwrap_or(Sort::None)
    }
}

/// What the state of a space was folded from, as far as it takes to fold a part of it again.
#[derive(Debug, Clone, Default)]
pub(crate) struct Parts {
    /// The day it was folded on: audiences may end with a day.
    pub(crate) day: String,
    /// The space stream, once the space has a roster here.
    pub(crate) space_stream: Option<StreamId>,
    /// What each stream is about.
    pub(crate) sorts: BTreeMap<StreamId, Sort>,
    /// Whether two streams say they are of the same document.
    pub(crate) shared: bool,
    /// The originals kept in each stream.
    pub(crate) kept: BTreeMap<StreamId, BTreeSet<Sha256Hash>>,
    /// Each folder as its stream says, circles and all.
    pub(crate) folders: BTreeMap<StreamId, FolderView>,
    /// Every document that was ever filed in a folder, or taken out of one, by its stream.
    pub(crate) filed: BTreeSet<StreamId>,
    /// The streams with events about guest links.
    pub(crate) linked: BTreeSet<StreamId>,
    /// Events that were not allowed in each folder's stream, but for those about links.
    pub(crate) folders_refused: BTreeMap<StreamId, Refused>,
    /// Events about links that were not allowed.
    pub(crate) links_refused: Refused,
    /// What each stream holds back.
    pub(crate) held: BTreeMap<StreamId, Held>,
}

impl Parts {
    /// Notes what a stream holds back.
    pub(crate) fn hold(&mut self, stream: &StreamId, held_back: &Log) {
        match Held::of(held_back) {
            Some(held) => self.held.insert(stream.clone(), held),
            None => self.held.remove(stream),
        };
    }

    /// Takes the originals kept in a stream as its log says.
    pub(crate) fn keep(&mut self, originals: &mut Originals, stream: &StreamId, log: &Log) {
        for hash in self.kept.remove(stream).unwrap_or_default() {
            if let Some(places) = originals.get_mut(&hash) {
                places.retain(|(of, _)| of != stream);
                if places.is_empty() {
                    originals.remove(&hash);
                }
            }
        }
        for (_, event) in log.ordered() {
            if ORIGINAL_KINDS.contains(&event.kind.as_str())
                && let Ok(OriginalEvent::OriginalKept { hash, parts }) = event.payload::<OriginalEvent>()
            {
                let places = originals.entry(hash).or_default();
                let at = places.partition_point(|(of, _)| of <= stream);
                places.insert(at, (stream.clone(), parts));
                self.kept.entry(stream.clone()).or_default().insert(hash);
            }
        }
    }

    /// Folds a folder from its stream.
    pub(crate) fn fold_folder(&mut self, around: &Around<'_>, stream: &StreamId, log: &Log) {
        let mut refused = Vec::new();
        match folders::fold(around, stream, log, &mut self.filed, &mut refused) {
            Some(folder) => self.folders.insert(stream.clone(), folder),
            None => self.folders.remove(stream),
        };
        if refused.is_empty() {
            self.folders_refused.remove(stream);
        } else {
            self.folders_refused.insert(stream.clone(), refused);
        }
    }

    /// Every event that was not allowed, but for those about documents.
    pub(crate) fn refused(&self, access: &Access) -> Refused {
        let folders = self.folders_refused.values().flatten();
        access.refused.iter().chain(folders).chain(&self.links_refused).cloned().collect()
    }
}

/// The document a stream is of, and the events about it there; one about another document is skipped.
pub(crate) fn own_events(log: &Log, skipped: &mut Vec<Skipped>) -> (Option<DocumentId>, Vec<(EventHash, Event)>) {
    let mut own: Option<DocumentId> = None;
    let mut events = Vec::new();
    for (hash, event) in log.ordered() {
        let kind = event.kind.as_str();
        if ORIGINAL_KINDS.contains(&kind) || LINK_KINDS.contains(&kind) {
            continue;
        }
        let Ok(payload) = event.payload::<DocumentEvent>() else { continue };
        let document = payload.document();
        if own.is_none() && matches!(payload, DocumentEvent::DocumentAdded { .. }) {
            own = Some(document.clone());
        }
        if own.as_ref() == Some(document) {
            events.push((hash, event.clone()));
        } else {
            skipped.push(Skipped::Unreadable {
                event: hash,
                reason: format!("an event about {document} in the stream of another document"),
            });
        }
    }
    (own, events)
}

/// Whether there are events about guest links in a log.
pub(crate) fn has_links(log: &Log) -> bool {
    log.ordered().iter().any(|(_, event)| LINK_KINDS.contains(&event.kind.as_str()))
}

/// What is another than before after a part of a space was folded again.
#[derive(Debug, Default)]
struct Touched {
    /// Streams of documents: what they say, or the folders they are in.
    documents: BTreeSet<StreamId>,
    /// Streams of documents in a folder with another name.
    named: BTreeSet<StreamId>,
    /// Folders: what they say, or the folders they are in.
    folders: BTreeSet<StreamId>,
    /// Whether what persons see may be another beyond these: groups, or who sees a folder.
    persons: bool,
}

impl Touched {
    /// Notes how the folders differ.
    fn compare(&mut self, before: &BTreeMap<StreamId, FolderView>, after: &BTreeMap<StreamId, FolderView>) {
        let ids: BTreeSet<&StreamId> = before.keys().chain(after.keys()).collect();
        for id in ids {
            let (old, new) = (before.get(id), after.get(id));
            if old == new {
                continue;
            }
            self.folders.insert(id.clone());
            let documents = |folder: Option<&FolderView>| folder.map(|f| f.documents.clone()).unwrap_or_default();
            let (had, has) = (documents(old), documents(new));
            self.documents.extend(had.symmetric_difference(&has).cloned());
            if old.map(|f| &f.name) != new.map(|f| &f.name) {
                self.named.extend(has);
            }
            let inside = |folder: Option<&FolderView>| folder.map(|f| f.folders.clone()).unwrap_or_default();
            self.folders.extend(inside(old).symmetric_difference(&inside(new)).cloned());
            let shown = |folder: Option<&FolderView>| folder.map(|f| (f.owner.clone(), f.settings.clone()));
            self.persons |= shown(old) != shown(new) || inside(old) != inside(new);
        }
    }
}

impl View {
    /// Folds what changed from the streams it changed in; `read` reads another stream. `None` if all of the space is
    /// to be folded again; the state is not to be used then.
    fn fold_again(
        &mut self,
        changed: &BTreeMap<StreamId, Log>,
        read: impl Fn(&StreamId) -> Result<Log, AppError>,
    ) -> Result<Option<Touched>, AppError> {
        let mut touched = Touched::default();
        let mut every_folder = false;
        let mut some_folders = false;
        let mut links = false;
        for (stream, log) in changed {
            let sort = Sort::of(log);
            let before = self.parts.sorts.insert(stream.clone(), sort).unwrap_or(Sort::None);
            if before != Sort::None && before != sort {
                return Ok(None);
            }
            self.parts.keep(&mut self.originals, stream, log);
            match sort {
                Sort::Person => return Ok(None),
                Sort::Group => {
                    let alone = BTreeMap::from([(stream.clone(), log.clone())]);
                    match sharing::fold_groups(&self.access, &alone).remove(stream) {
                        Some(group) => self.groups.insert(stream.clone(), group),
                        None => self.groups.remove(stream),
                    };
                    touched.persons = true;
                }
                Sort::Folder => {
                    some_folders = true;
                    touched.folders.insert(stream.clone());
                }
                Sort::Document | Sort::None => {
                    let Some(refiled) = self.fold_document(stream, log) else { return Ok(None) };
                    every_folder |= refiled;
                    touched.documents.insert(stream.clone());
                }
            }
            if sort != Sort::Group && (has_links(log) || self.parts.linked.contains(stream)) {
                self.parts.linked.insert(stream.clone());
                links = true;
            }
        }
        if some_folders || every_folder {
            let day = self.parts.day.clone();
            let around =
                Around { access: &self.access, documents: &self.documents, by_stream: &self.by_stream, today: &day };
            let all: Vec<StreamId> =
                self.parts.sorts.iter().filter(|(_, s)| **s == Sort::Folder).map(|(id, _)| id.clone()).collect();
            for stream in all {
                match changed.get(&stream) {
                    Some(log) => self.parts.fold_folder(&around, &stream, log),
                    None if every_folder => self.parts.fold_folder(&around, &stream, &read(&stream)?),
                    None => {}
                }
            }
            let folders = folders::untangle(self.parts.folders.clone());
            touched.compare(&self.folders, &folders);
            self.folders = folders;
        }
        if links {
            let mut logs = Vec::new();
            for stream in &self.parts.linked {
                let log = match changed.get(stream) {
                    Some(log) => log.clone(),
                    None => read(stream)?,
                };
                logs.push((stream.clone(), log));
            }
            let mut refused = Vec::new();
            self.links =
                sharing::fold_links(&self.access, &self.documents, &self.by_stream, &self.folders, &logs, &mut refused);
            for (hash, _) in &refused {
                if let Some((stream, _)) = logs.iter().find(|(_, log)| log.get(hash).is_some()) {
                    self.refused_in.insert(*hash, stream.clone());
                }
            }
            self.parts.links_refused = refused;
        }
        for (stream, refused) in &self.parts.folders_refused {
            self.refused_in.extend(refused.iter().map(|(hash, _)| (*hash, stream.clone())));
        }
        self.refused = self.parts.refused(&self.access);
        let not_applied: BTreeSet<EventHash> =
            self.skipped.iter().map(|s| *s.event()).chain(self.refused.iter().map(|(hash, _)| *hash)).collect();
        self.refused_in.retain(|hash, _| not_applied.contains(hash));
        Ok(Some(touched))
    }

    /// Folds a document from its stream; whether folders depend on what is another now. `None` if that is not for one
    /// stream alone to say.
    fn fold_document(&mut self, stream: &StreamId, log: &Log) -> Option<bool> {
        let mut skipped = Vec::new();
        let (own, events) = own_events(log, &mut skipped);
        if self.by_stream.get(stream).is_some_and(|before| own.as_ref() != Some(before)) {
            return None;
        }
        let mut refiled = false;
        if let Some(id) = own {
            if self.streams.get(&id).is_some_and(|other| other != stream) {
                return None;
            }
            let mut log = Log::new();
            for (hash, event) in events {
                if let Err(error) = log.insert(event) {
                    skipped.push(Skipped::Unreadable { event: hash, reason: error.to_string() });
                }
            }
            let owners = sharing::owner_history(&self.access, &log);
            let (documents, more) = Documents::from_log_checked(&log, |_, event, payload| {
                sharing::check_document(&self.access, &owners, event, payload)
            });
            skipped.extend(more);
            let belongs = |documents: &Documents| documents.get(&id).map(|d| (d.owner.clone(), d.audience.clone()));
            refiled = self.parts.filed.contains(stream)
                && (belongs(&self.documents) != belongs(&documents) || !self.by_stream.contains_key(stream));
            self.documents.replace(&id, documents);
            self.streams.insert(id.clone(), stream.clone());
            self.by_stream.insert(stream.clone(), id);
        }
        self.skipped.retain(|s| self.refused_in.get(s.event()) != Some(stream));
        self.refused_in.extend(skipped.iter().map(|s| (*s.event(), stream.clone())));
        self.skipped.extend(skipped);
        Some(refiled)
    }

    /// Brings what a person sees up to date with `whole`, of which only `touched` is another – and not who sees a
    /// folder.
    fn see_again(&mut self, whole: &View, person: &PersonId, touched: &Touched) {
        let today = &whole.parts.day;
        let reads = whole.access.rights_of(person, None).contains(&Right::Read);
        for id in &touched.folders {
            if let (Some(folder), Some(now)) = (self.folders.get_mut(id), whole.folders.get(id)) {
                folder.clone_from(now);
            }
        }
        for stream in &touched.documents {
            let Some(id) = whole.by_stream.get(stream) else { continue };
            let document = whole.documents.get(id);
            let shown = document.is_some_and(|d| whole.shows(person, &d.owner, &d.audience, today))
                || self.folders.values().any(|folder| folder.documents.contains(stream));
            if reads && shown {
                self.documents.replace(id, whole.documents.one(id));
                self.streams.insert(id.clone(), stream.clone());
                self.by_stream.insert(stream.clone(), id.clone());
            } else {
                self.documents.replace(id, Documents::default());
                self.streams.remove(id);
                self.by_stream.remove(stream);
            }
        }
        let sees = |stream: &StreamId| self.by_stream.contains_key(stream) || self.folders.contains_key(stream);
        let streams = touched.documents.iter().chain(&touched.folders);
        for hash in streams.filter_map(|stream| whole.parts.kept.get(stream)).flatten() {
            let places = whole.originals.get(hash).into_iter().flatten();
            let places: Vec<_> = places.filter(|(stream, _)| sees(stream)).cloned().collect();
            if places.is_empty() {
                self.originals.remove(hash);
            } else {
                self.originals.insert(*hash, places);
            }
        }
        self.links = whole.links.iter().filter(|(_, l)| sees(&l.stream)).map(|(i, l)| (i.clone(), l.clone())).collect();
        let told = |event: &EventHash| {
            whole
                .refused_in
                .get(event)
                .is_none_or(|stream| sees(stream) || self.groups.get(stream).is_some_and(|group| group.open))
        };
        self.skipped = whole.skipped.iter().filter(|s| told(s.event())).cloned().collect();
        self.refused = whole.refused.iter().filter(|(hash, _)| told(hash)).cloned().collect();
        self.refused_in.clone_from(&whole.refused_in);
    }
}

impl Workspace {
    /// [`Workspace::refresh`], for the person of this device.
    pub(crate) fn fold_changes(&mut self, space: &SpaceId) -> Result<(), AppError> {
        if let Some(touched) = self.fold_touched(space)? {
            let streams = touched.documents.iter().chain(&touched.folders).cloned().collect();
            self.reconcile(space, Some(&streams))?;
            let view = self.whole(space)?;
            let documents = touched.documents.iter().chain(&touched.named);
            let documents = documents.filter_map(|stream| view.by_stream.get(stream)).cloned().collect();
            self.index_only(space, documents)?;
            let whole = &self.views[space];
            self.seen.retain(|(of, _), (day, _)| of != space || (!touched.persons && *day == whole.parts.day));
            for ((_, person), (_, seen)) in self.seen.iter_mut().filter(|((of, _), _)| of == space) {
                seen.see_again(whole, person, &touched);
            }
            #[cfg(test)]
            tests::same_as_all_again(self, space);
            return Ok(());
        }
        self.fold(space)?;
        // What folding all of it wrote itself is in it.
        self.streams.store().take_changes(space);
        self.seen.retain(|(of, _), _| of != space);
        Ok(())
    }

    /// Folds what was written since, if that is enough.
    fn fold_touched(&mut self, space: &SpaceId) -> Result<Option<Touched>, AppError> {
        let changes = self.streams.store().take_changes(space);
        let Some(view) = self.views.get_mut(space) else { return Ok(None) };
        let Some(space_stream) = &view.parts.space_stream else { return Ok(None) };
        if changes.all
            || changes.streams.contains(space_stream)
            || view.parts.shared
            || view.parts.day != day_of(now_ms())
        {
            return Ok(None);
        }
        let mut changed = BTreeMap::new();
        for stream in changes.streams {
            match self.streams.store().stream(space, &stream)? {
                Some(state) if state.inbox => {}
                Some(state) if state.purging => return Ok(None),
                Some(_) if view.access.purged.contains_key(&stream) => return Ok(None),
                Some(_) => {
                    let log = self.streams.log(space, &stream)?;
                    view.parts.hold(&stream, &log.held_back);
                    changed.insert(stream, log.shown);
                }
                None => return Ok(None),
            }
        }
        let streams = &self.streams;
        view.fold_again(&changed, |stream| Ok(streams.log(space, stream)?.shown))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use kernoid_spaces::store::streams::Parent;

    use aktujo_core::{Audience, FolderSettings, Grant, Owner, To};
    use kernoid_crypt::stream::Permission;
    use kernoid_spaces::{store::Store, transport::default_transport};

    use super::*;
    use crate::{ADMIN, Acting, LinkTerms, NewFile, Persons, Role, Search, SpaceRules, Target, USER};

    /// All there is in a state, with what did not apply in one order: it is in the order it was found in.
    fn told(view: &View) -> String {
        let mut view = view.clone();
        view.skipped.sort_by_key(|s| *s.event());
        view.refused.sort_by_key(|(hash, _)| *hash);
        view.parts.links_refused.sort_by_key(|(hash, _)| *hash);
        // A stream nothing is said in yet is as good as none.
        view.parts.sorts.retain(|_, sort| *sort != Sort::None);
        format!("{view:#?}")
    }

    /// What each stream is linked below, and the stamp of each document in the search index.
    type Beside = (Vec<(StreamId, Vec<Parent>)>, Vec<(String, String)>);

    fn beside(w: &Workspace, space: &SpaceId) -> Beside {
        let store = w.streams.store();
        let streams = store.streams(space).unwrap().into_iter();
        let parents = streams.map(|s| (s.stream.clone(), store.parents(space, &s.stream).unwrap())).collect();
        let mut rows = store.connection().prepare("SELECT id, stamp FROM search_docs ORDER BY id").unwrap();
        let stamps = rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
        (parents, stamps)
    }

    fn assert_same(what: &str, some: &str, all: &str) {
        if some != all {
            let differ = some.lines().zip(all.lines()).enumerate().find(|(_, (a, b))| a != b);
            panic!("{what}: folding only what changed gives another state than folding all: {differ:#?}");
        }
    }

    /// Folds all of a space as well, after every change any test of this crate makes, and compares.
    pub(super) fn same_as_all_again(w: &mut Workspace, space: &SpaceId) {
        let some = (w.views[space].clone(), beside(w, space));
        w.fold(space).unwrap();
        w.streams.store().take_changes(space);
        assert_same("the space", &told(&some.0), &told(&w.views[space]));
        assert_eq!(some.1, beside(w, space));
        for ((_, person), (day, seen)) in w.seen.iter().filter(|((of, _), _)| of == space) {
            assert_same("a person", &told(seen), &told(&w.views[space].seen_by(person, day)));
        }
        // On with what was folded in parts, so that a mistake would add up.
        w.views.insert(space.clone(), some.0);
    }

    /// Numbers that look random and are the same every time.
    pub(crate) struct Dice(pub(crate) u64);

    impl Dice {
        pub(crate) fn below(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            usize::try_from((self.0 >> 33) % n as u64).unwrap()
        }

        fn one<T: Clone>(&mut self, of: &[T]) -> Option<T> {
            (!of.is_empty()).then(|| of[self.below(of.len())].clone())
        }
    }

    /// One command of whoever the workspace answers for, on anything in the space; whether it did something.
    fn something(w: &mut Workspace, space: &SpaceId, persons: &[PersonId], dice: &mut Dice) -> Option<()> {
        let documents: Vec<DocumentId> = w.documents(space).unwrap().iter().map(|d| d.id.clone()).collect();
        let folders: Vec<StreamId> = w.folders(space).unwrap().iter().map(|f| f.id.clone()).collect();
        let groups: Vec<StreamId> = w.groups(space).unwrap().iter().map(|g| g.id.clone()).collect();
        let (document, folder) = (dice.one(&documents), dice.one(&folders));
        let person = dice.one(persons).unwrap();
        let to = match (dice.below(4), dice.one(&groups)) {
            (0, _) => To::Person { person: person.clone() },
            (1, Some(group)) => To::Group { group },
            _ => To::Space,
        };
        let until = (dice.below(6) == 0).then(|| "2020-01-01".to_owned());
        let audience = Audience { grants: [Grant { to, until }].into() };
        let owner = if dice.below(3) == 0 { Owner::Person(w.me(space).unwrap()) } else { Owner::Space };
        let text = format!("words {}", dice.below(1000));
        let done = match dice.below(20) {
            0..=3 => {
                let file = NewFile { name: &text, media_type: "text/plain", bytes: text.as_bytes() };
                w.add_document(space, file).map(drop)
            }
            4 => w.make_folder(space, &text, owner, folder.as_ref()).map(drop),
            5..=7 => w.file(space, &document?, &folder?),
            8 => w.unfile(space, &document?, &folder?),
            9 => w.set_title(space, &document?, &text),
            10 => w.set_audience(space, &document?, audience),
            11 => w.set_owner(space, &document?, owner),
            12 => w.set_folder_settings(space, &folder?, FolderSettings { audience, ..FolderSettings::default() }),
            13 => w.place(space, &folder?, &dice.one(&folders)?),
            14 => match dice.below(3) {
                0 => w.remove_folder(space, &folder?),
                1 => w.rename_folder(space, &folder?, &text),
                _ => w.unplace(space, &folder?, &dice.one(&folders)?),
            },
            15 => match dice.one(&groups) {
                None => w.make_group(space, &text, &[person], true).map(drop),
                Some(group) if dice.below(2) == 0 => w.add_to_group(space, &group, &person),
                Some(group) => w.remove_from_group(space, &group, &person),
            },
            16 => {
                let target = if dice.below(2) == 0 { Target::Document(document?) } else { Target::Folder(folder?) };
                match w.links(space, &target).unwrap().first().map(|link| link.link.id.clone()) {
                    Some(link) => w.revoke_link(space, &link),
                    None => w
                        .make_link(
                            space,
                            &target,
                            LinkTerms { exactly_this: dice.below(2) == 0, download: true, ..LinkTerms::default() },
                            &SpaceRules::none(),
                        )
                        .map(drop),
                }
            }
            17 => {
                let document = document?;
                match w.document(space, &document).unwrap().locks.keys().next().cloned() {
                    Some(lock) => w.unlock(space, &document, &lock),
                    None => w.lock(space, &document, "kept", Some(false)).map(drop),
                }
            }
            18 => w.trash(space, &document?),
            _ => {
                let file = NewFile { name: &text, media_type: "text/plain", bytes: text.as_bytes() };
                w.add_version(space, &document?, file)
            }
        };
        done.ok()
    }

    /// A server with a space of an admin, Ada, and a user, Bob.
    pub(crate) fn server() -> (Workspace, SpaceId, PersonId, PersonId) {
        let relay = crate::test_relay();
        let store = Box::new(Store::in_memory().unwrap());
        let mut server = Workspace::on_server(store, default_transport(), "server").unwrap();
        let space = server.found_at("School", &relay).unwrap();
        let ada = server.add_person(&space, "Ada", ADMIN).unwrap();
        let bob = server.add_person(&space, "Bob", USER).unwrap();
        (server, space, ada, bob)
    }

    pub(crate) fn acting<'a>(w: &'a mut Workspace, space: &SpaceId, person: &PersonId) -> Acting<&'a mut Workspace> {
        Acting::new(w, Some(Persons::from([(space.clone(), person.clone())])))
    }

    /// Whether a filing was allowed depends on whose the document is, which another stream says.
    #[test]
    fn a_document_given_away_leaves_the_folder_it_could_not_be_filed_in() {
        let (mut server, space, _, bob) = server();
        let writer = Role { id: "writer".into(), name: "Writer".into(), rights: [Right::Read, Right::Write].into() };
        server.define_role(&space, writer).unwrap();
        server.give_role(&space, &bob, "writer").unwrap();
        let mut bob = acting(&mut server, &space, &bob);
        let me = Owner::Person(bob.me(&space).unwrap());
        let file = NewFile { name: "a.txt", media_type: "text/plain", bytes: b"a" };
        let document = bob.add_document(&space, file).unwrap().document;
        assert_eq!(bob.document(&space, &document).unwrap().owner, me);
        let folder = bob.make_folder(&space, "Mine", me, None).unwrap();
        bob.file(&space, &document, &folder).unwrap();
        assert_eq!(bob.folders_of(&space, &document).unwrap().len(), 1);
        bob.set_owner(&space, &document, Owner::Space).unwrap();
        assert_eq!(bob.folders_of(&space, &document).unwrap().len(), 0);
    }

    /// What a group sees is another for who comes into it, or leaves it, at once.
    #[test]
    fn a_group_shows_to_who_is_in_it_now() {
        let (mut server, space, ada, bob) = server();
        let mut as_ada = acting(&mut server, &space, &ada);
        let group = as_ada.make_group(&space, "Choir", std::slice::from_ref(&ada), false).unwrap();
        let file = NewFile { name: "a.txt", media_type: "text/plain", bytes: b"a" };
        let document = as_ada.add_document(&space, file).unwrap().document;
        let shown = Audience { grants: [Grant { to: To::Group { group: group.clone() }, until: None }].into() };
        as_ada.set_audience(&space, &document, shown).unwrap();
        drop(as_ada);
        for inside in [true, false] {
            assert_eq!(acting(&mut server, &space, &bob).document(&space, &document).is_ok(), !inside);
            let mut as_ada = acting(&mut server, &space, &ada);
            if inside {
                as_ada.add_to_group(&space, &group, &bob).unwrap();
            } else {
                as_ada.remove_from_group(&space, &group, &bob).unwrap();
            }
            drop(as_ada);
            assert_eq!(acting(&mut server, &space, &bob).document(&space, &document).is_ok(), inside);
        }
    }

    /// Persons of a server and a device of somebody else do this and that, synchronised now and then. Each change is
    /// compared by [`same_as_all_again`]; in the end both hold the same.
    fn this_and_that(seed: u64) {
        let (mut server, space, ada, bob) = server();
        let mut laptop = Workspace::in_memory("laptop").unwrap();
        let invitation = server.invite(&space, true, &[Permission::Write]).unwrap();
        laptop.join(&invitation, Some("Laptop")).unwrap();
        for _ in 0..2 {
            laptop.sync(&space).unwrap();
            server.sync(&space).unwrap();
        }
        laptop.sync(&space).unwrap();
        let eve = laptop.me(&space).unwrap();
        let persons = [ada.clone(), bob.clone(), eve];
        let mut dice = Dice(seed);
        let mut done = 0;
        for step in 0..50 {
            let worked = match dice.below(3) {
                0 => something(&mut laptop, &space, &persons, &mut dice),
                who => {
                    let mut acting = acting(&mut server, &space, &persons[who - 1]);
                    something(&mut acting, &space, &persons, &mut dice)
                }
            };
            done += usize::from(worked.is_some());
            if step % 10 == 9 {
                laptop.sync(&space).unwrap();
                server.sync(&space).unwrap();
            }
        }
        assert!(done > 20, "only {done} commands did something");
        for _ in 0..2 {
            laptop.sync(&space).unwrap();
            server.sync(&space).unwrap();
        }
        for w in [&laptop, &server] {
            let all = w.search(&Search { words: "words".into(), ..Search::default() }).unwrap().len();
            let view = w.view(&space).unwrap();
            assert_eq!(all, view.documents.active().count(), "all are found");
        }
    }

    #[test]
    fn folding_what_changed_gives_what_folding_all_gives() {
        std::thread::scope(|scope| {
            for seed in 1..=2 {
                scope.spawn(move || this_and_that(seed));
            }
        });
    }
}
