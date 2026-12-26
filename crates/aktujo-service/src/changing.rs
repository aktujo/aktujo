// SPDX-License-Identifier: MIT
//! Changes of documents, one or many at once: all of them are checked first, then written, and only then the space is
//! folded again, once – with a hundred documents as with one. The commands for one document
//! ([`Workspace::set_title`] …) are changes of one.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use aktujo_core::doc::{Document, DocumentEvent, Field, Origin, Source, Value};
use aktujo_core::{Audience, FolderEvent, Owner, day_of, title};
use kernoid_crypt::stream::PersonId;
use kernoid_spaces::now_ms;

use crate::{
    AppError, DocumentId, SpaceId, StreamId, Workspace,
    access::Author,
    folders::widens,
    sharing::{check_audience, may_give},
};

/// A change of a document, for [`Workspace::change`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A new title.
    Title(String),
    /// Confirms its kind – or that it has none.
    Kind(Option<String>),
    /// Confirms the value of a field; it must fit the field of the document's kind, if it has one.
    Field {
        /// The key of the field.
        key: String,
        /// Its value.
        value: Value,
    },
    /// Empties a field: its confirmed value and its suggestion.
    ClearField(String),
    /// Shows it to others, besides its owner ([`Workspace::set_audience`]).
    Audience(Audience),
    /// Gives it a new owner ([`Workspace::set_owner`]).
    Owner(Owner),
    /// Files it into a folder ([`Workspace::file`]).
    File(StreamId),
    /// Takes it out of a folder ([`Workspace::unfile`]).
    Unfile(StreamId),
    /// Puts it in the bin.
    Trash,
    /// Takes it out of the bin.
    Restore,
}

/// Why changes were not made.
#[derive(Debug)]
pub struct Refused {
    /// The document whose change was refused: none of the changes was written. `None` if it is about none of them.
    pub document: Option<DocumentId>,
    /// What is wrong.
    pub error: AppError,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.document {
            Some(document) => write!(f, "document {document}: {}", self.error),
            None => self.error.fmt(f),
        }
    }
}

impl std::error::Error for Refused {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

impl From<AppError> for Refused {
    fn from(error: AppError) -> Self {
        Refused { document: None, error }
    }
}

/// What is to be written.
enum Event {
    Document(StreamId, DocumentEvent),
    Folder(StreamId, FolderEvent),
}

/// A document as the changes before the next one leave it.
struct Draft {
    stream: StreamId,
    document: Document,
    /// Folders it was filed into, or taken out of.
    filed: BTreeMap<StreamId, bool>,
    /// Whether it belongs to, or is shown to, somebody else than before: which of its filings hold depends on that
    /// ([`crate::folders`]) and is known only once the space is folded again.
    passed_on: bool,
}

/// Checks changes in their order, each as the ones before leave its document, and collects what is to be written.
struct Planning<'a> {
    workspace: &'a Workspace,
    space: &'a SpaceId,
    /// Whether a new revision a lock allows none of is refused here. A single command writes it: it is refused when
    /// folded, on every device alike, and shown as a conflict.
    heeds_locks: bool,
    today: String,
    drafts: BTreeMap<DocumentId, Draft>,
    events: Vec<Event>,
    /// Streams to be linked elsewhere than before.
    moved: BTreeSet<StreamId>,
    /// What was found to be allowed, so that the rights are not looked up for each document again.
    may_write: bool,
    may_share: bool,
    folders: BTreeSet<StreamId>,
    author: Option<Author>,
    me: Option<PersonId>,
}

impl<'a> Planning<'a> {
    fn new(workspace: &'a Workspace, space: &'a SpaceId, heeds_locks: bool) -> Self {
        Planning {
            workspace,
            space,
            heeds_locks,
            today: day_of(now_ms()),
            drafts: BTreeMap::new(),
            events: Vec::new(),
            moved: BTreeSet::new(),
            may_write: false,
            may_share: false,
            folders: BTreeSet::new(),
            author: None,
            me: None,
        }
    }

    fn may_write(&mut self) -> Result<(), AppError> {
        if !self.may_write {
            self.workspace.may_write(self.space)?;
            self.may_write = true;
        }
        Ok(())
    }

    /// Whether who asks may show a document of `owner` to others.
    fn may_show(&mut self, owner: &Owner) -> Result<(), AppError> {
        if *owner == Owner::Space && self.may_share {
            return Ok(());
        }
        if let (Owner::Person(person), Some(me)) = (owner, &self.me)
            && person == me
        {
            return Ok(());
        }
        self.workspace.may_show(self.space, owner)?;
        match owner {
            Owner::Space => self.may_share = true,
            // Only one's own.
            Owner::Person(person) => self.me = Some(person.clone()),
        }
        Ok(())
    }

    fn may_change_folder(&mut self, folder: &StreamId) -> Result<(), AppError> {
        if !self.folders.contains(folder) {
            self.workspace.may_change_folder(self.space, folder)?;
            self.folders.insert(folder.clone());
        }
        Ok(())
    }

    /// Writes an event about a document, later.
    fn write(&mut self, draft: &Draft, event: DocumentEvent) -> Result<(), AppError> {
        self.may_write()?;
        if self.heeds_locks && event.revises() && !draft.document.may_revise() {
            return Err(AppError::NotAllowed("a lock allows no new revisions of the document".into()));
        }
        self.events.push(Event::Document(draft.stream.clone(), event));
        Ok(())
    }

    fn add(&mut self, id: &DocumentId, change: &Change) -> Result<(), AppError> {
        let mut draft = match self.drafts.remove(id) {
            Some(draft) => draft,
            None => Draft {
                stream: self.workspace.stream_of(self.space, id)?,
                document: self.workspace.document(self.space, id)?.clone(),
                filed: BTreeMap::new(),
                passed_on: false,
            },
        };
        self.change(&mut draft, change)?;
        self.drafts.insert(id.clone(), draft);
        Ok(())
    }

    fn change(&mut self, draft: &mut Draft, change: &Change) -> Result<(), AppError> {
        let id = draft.document.id.clone();
        match change {
            Change::Title(text) => {
                let title = title(text)?;
                if draft.document.title != title {
                    self.write(draft, DocumentEvent::DocumentTitle { document: id, title: title.clone() })?;
                    draft.document.title = title;
                }
            }
            Change::Kind(kind) => {
                if let Some(kind) = kind {
                    self.workspace.kind(self.space, kind)?;
                }
                let origin = Origin::Confirmed;
                self.write(draft, DocumentEvent::DocumentKind { document: id, kind: kind.clone(), origin })?;
                draft.document.kind.clone_from(kind);
                draft.document.kind_suggestion = None;
            }
            Change::Field { key, value } => {
                let key = key.trim();
                if key.is_empty() {
                    return Err(AppError::NotFound("a field needs a key".into()));
                }
                let kind = draft.document.kind.as_ref();
                let kind = kind.or(draft.document.kind_suggestion.as_ref().map(|suggestion| &suggestion.kind));
                match kind.and_then(|kind| self.workspace.kind(self.space, kind).ok()) {
                    Some(kind) => kind.check_value(key, value)?,
                    None => value.check()?,
                }
                let (key, value, origin) = (key.to_owned(), value.clone(), Origin::Confirmed);
                let field = Field::default();
                self.write(draft, DocumentEvent::DocumentField { document: id, key: key.clone(), value, origin })?;
                // Only that it is there is looked at.
                draft.document.fields.entry(key).or_insert(field);
            }
            Change::ClearField(key) => {
                if draft.document.fields.contains_key(key) {
                    self.write(draft, DocumentEvent::DocumentFieldCleared { document: id, key: key.clone() })?;
                    draft.document.fields.remove(key);
                }
            }
            Change::Audience(audience) => self.show(draft, audience)?,
            Change::Owner(owner) => self.give(draft, owner)?,
            Change::File(folder) => self.file(draft, folder)?,
            Change::Unfile(folder) => self.unfile(draft, folder)?,
            Change::Trash => {
                if draft.document.trashed {
                    return Ok(());
                }
                if draft.document.is_locked() {
                    return Err(AppError::NotAllowed("a locked document does not go into the bin".into()));
                }
                self.write(draft, DocumentEvent::DocumentTrashed { document: id })?;
                draft.document.trashed = true;
            }
            Change::Restore => {
                if draft.document.trashed {
                    self.write(draft, DocumentEvent::DocumentRestored { document: id })?;
                    draft.document.trashed = false;
                }
            }
        }
        Ok(())
    }

    fn show(&mut self, draft: &mut Draft, audience: &Audience) -> Result<(), AppError> {
        audience.check()?;
        if draft.document.audience == *audience {
            return Ok(());
        }
        self.may_write()?;
        self.may_show(&draft.document.owner)?;
        check_audience(&self.workspace.settings(self.space)?, &draft.document.owner, audience)?;
        let (document, audience) = (draft.document.id.clone(), audience.clone());
        self.write(draft, DocumentEvent::DocumentAudience { document, audience: audience.clone() })?;
        draft.document.audience = audience;
        draft.passed_on = true;
        self.moved.insert(draft.stream.clone());
        Ok(())
    }

    fn give(&mut self, draft: &mut Draft, owner: &Owner) -> Result<(), AppError> {
        if draft.document.owner == *owner {
            return Ok(());
        }
        let view = self.workspace.view(self.space)?;
        if self.author.is_none() {
            self.author = Some(self.workspace.author(self.space)?);
        }
        let author = self.author.as_ref().expect("looked up just now");
        may_give(&view.access, &draft.document.owner, owner, author).map_err(AppError::NotAllowed)?;
        check_audience(&view.access.settings(), owner, &draft.document.audience)?;
        let (document, owner) = (draft.document.id.clone(), owner.clone());
        self.write(draft, DocumentEvent::DocumentOwner { document, owner: owner.clone() })?;
        draft.document.owner = owner;
        draft.passed_on = true;
        self.moved.insert(draft.stream.clone());
        Ok(())
    }

    /// Whether a document is in a folder already – `None` if that is not known before the space is folded again.
    fn is_in(&self, draft: &Draft, folder: &StreamId) -> Result<Option<bool>, AppError> {
        let there = self.workspace.folder(self.space, folder)?.documents.contains(&draft.stream);
        Ok((!draft.passed_on).then(|| draft.filed.get(folder).copied().unwrap_or(there)))
    }

    fn file(&mut self, draft: &mut Draft, folder: &StreamId) -> Result<(), AppError> {
        if self.is_in(draft, folder)? == Some(true) {
            return Ok(());
        }
        self.may_write()?;
        let target = self.workspace.folder(self.space, folder)?;
        if widens(target, Some(&draft.document.audience), &self.today) {
            self.may_change_folder(folder)?;
            self.may_show(&draft.document.owner)?;
        }
        self.events.push(Event::Folder(folder.clone(), FolderEvent::DocumentFiled { document: draft.stream.clone() }));
        draft.filed.insert(folder.clone(), true);
        self.moved.insert(draft.stream.clone());
        if let Some(kind) = &target.settings.default_kind
            && draft.document.kind.is_none()
            && draft.document.kind_suggestion.is_none()
            && self.workspace.kind(self.space, kind).is_ok()
        {
            let source = Source::Rule { name: format!("folder {}", target.name) };
            let at = draft.document.changed.clone();
            let event = DocumentEvent::DocumentKind {
                document: draft.document.id.clone(),
                kind: Some(kind.clone()),
                origin: Origin::Suggested { source: source.clone() },
            };
            self.write(draft, event)?;
            draft.document.kind_suggestion = Some(aktujo_core::doc::KindSuggestion { kind: kind.clone(), source, at });
        }
        Ok(())
    }

    fn unfile(&mut self, draft: &mut Draft, folder: &StreamId) -> Result<(), AppError> {
        if self.is_in(draft, folder)? == Some(false) {
            return Ok(());
        }
        self.may_write()?;
        let target = self.workspace.folder(self.space, folder)?;
        if widens(target, Some(&draft.document.audience), &self.today) && self.may_change_folder(folder).is_err() {
            self.may_show(&draft.document.owner)?;
        }
        let event = FolderEvent::DocumentUnfiled { document: draft.stream.clone() };
        self.events.push(Event::Folder(folder.clone(), event));
        draft.filed.insert(folder.clone(), false);
        self.moved.insert(draft.stream.clone());
        Ok(())
    }
}

impl Workspace {
    /// Changes documents of a space, many at once: every change is checked, in the order given and each as the ones
    /// before leave its document, before anything is written – if one is refused, none is made. The space is folded once;
    /// what remains for each is its event, brought to the relay on its own (kernoid takes one at a time). Returns the
    /// documents that were changed; one that is as it should be already is not.
    ///
    /// Whoever hides a document from themselves can still make the changes of it that follow in the same go.
    ///
    /// Only an error of the store or of the relay while writing leaves a part of the changes made.
    pub fn change(
        &mut self,
        space: &SpaceId,
        changes: &[(DocumentId, Change)],
    ) -> Result<BTreeSet<DocumentId>, Refused> {
        self.change_all(space, changes, true)
    }

    fn change_all(
        &mut self,
        space: &SpaceId,
        changes: &[(DocumentId, Change)],
        heeds_locks: bool,
    ) -> Result<BTreeSet<DocumentId>, Refused> {
        self.view(space)?;
        let mut planning = Planning::new(self, space, heeds_locks);
        let mut changed = BTreeSet::new();
        for (document, change) in changes {
            let before = planning.events.len();
            planning.add(document, change).map_err(|error| Refused { document: Some(document.clone()), error })?;
            if planning.events.len() > before {
                changed.insert(document.clone());
            }
        }
        let Planning { events, moved, .. } = planning;
        if events.is_empty() {
            return Ok(changed);
        }
        let written = events.iter().try_for_each(|event| match event {
            Event::Document(stream, event) => self.put(space, stream, event),
            Event::Folder(stream, event) => self.put(space, stream, event),
        });
        // What was written before an error counts too.
        self.refresh(space)?;
        self.relink_all(space, &moved)?;
        written?;
        Ok(changed)
    }

    /// One change of one document.
    pub(crate) fn change_one(
        &mut self,
        space: &SpaceId,
        document: &DocumentId,
        change: Change,
    ) -> Result<(), AppError> {
        self.change_all(space, &[(document.clone(), change)], false).map(drop).map_err(|refused| refused.error)
    }
}

#[cfg(test)]
mod tests {
    use aktujo_core::{Grant, Right, To};
    use kernoid_spaces::store::streams::StreamBackend as _;

    use super::*;
    use crate::{
        FieldDef, FieldType, FolderSettings, NewFile, Role,
        changes::tests::{Dice, acting, server},
    };

    /// A space with six documents and three folders, where Ada is the admin and Bob writes.
    struct School {
        server: Workspace,
        space: SpaceId,
        ada: PersonId,
        bob: PersonId,
        choir: StreamId,
        documents: Vec<DocumentId>,
        folders: Vec<StreamId>,
    }

    fn school() -> School {
        let (mut server, space, ada, bob) = server();
        let writer = Role { id: "writer".into(), name: "Writer".into(), rights: [Right::Read, Right::Write].into() };
        server.define_role(&space, writer).unwrap();
        server.give_role(&space, &bob, "writer").unwrap();
        let part = server.add_kind(&space, "Part").unwrap();
        let mut kind = server.kind(&space, &part).unwrap().clone();
        kind.fields.push(FieldDef::new("copies", "Copies", FieldType::Number));
        server.define_kind(&space, kind).unwrap();
        server.add_kind(&space, "Score").unwrap();
        let mut documents = Vec::new();
        for (n, person) in [&ada, &bob, &ada, &bob, &ada, &bob].into_iter().enumerate() {
            let name = format!("{n}.txt");
            let file = NewFile { name: &name, media_type: "text/plain", bytes: name.as_bytes() };
            let mut as_them = acting(&mut server, &space, person);
            let id = as_them.add_document(&space, file).unwrap().document;
            if n < 4 {
                as_them.set_owner(&space, &id, Owner::Space).unwrap();
            }
            documents.push(id);
        }
        let mut as_ada = acting(&mut server, &space, &ada);
        let choir = as_ada.make_group(&space, "Choir", &[ada.clone(), bob.clone()], true).unwrap();
        let open = as_ada.make_folder(&space, "Open", Owner::Space, None).unwrap();
        let closed = as_ada.make_folder(&space, "Closed", Owner::Space, None).unwrap();
        let audience = shown(To::Group { group: choir.clone() });
        let settings = FolderSettings { audience, default_kind: Some(part), ..FolderSettings::default() };
        as_ada.set_folder_settings(&space, &closed, settings).unwrap();
        drop(as_ada);
        let me = Owner::Person(bob.clone());
        let mine = acting(&mut server, &space, &bob).make_folder(&space, "Mine", me, None).unwrap();
        School { server, space, ada, bob, choir, documents, folders: vec![open, closed, mine] }
    }

    fn shown(to: To) -> Audience {
        Audience { grants: [Grant { to, until: None }].into() }
    }

    impl School {
        /// All the documents are now, in words that are the same in another school.
        fn told(&self) -> String {
            let view = self.server.whole(&self.space).unwrap();
            let mut told = String::new();
            for id in &self.documents {
                let d = view.documents.get(id).unwrap();
                let suggested = d.kind_suggestion.as_ref().map(|s| &s.kind);
                let fields: Vec<_> =
                    d.fields.iter().map(|(key, f)| (key, f.confirmed.as_ref().map(|c| &c.value))).collect();
                let mut parents: Vec<_> = self.server.streams.store().parents(&self.space, &view.streams[id]).unwrap();
                parents.sort_by_key(|parent| self.named(&format!("{parent:?}")));
                told += &format!("{} {:?} {suggested:?} {fields:?} {:?} ", d.title, d.kind, d.owner);
                told += &format!("{:?} {} {parents:?}\n", d.audience, d.trashed);
            }
            for folder in &self.folders {
                let held = &view.folders[folder].documents;
                let held = self.documents.iter().map(|id| u8::from(held.contains(&view.streams[id])));
                told += &format!("{:?}\n", held.collect::<Vec<_>>());
            }
            told += &format!("{} not allowed", view.refused.len() + view.skipped.len());
            self.named(&told)
        }

        fn named(&self, text: &str) -> String {
            let space = self.server.streams.space_stream(&self.space).unwrap();
            let persons = [(self.ada.to_string(), "ada"), (self.bob.to_string(), "bob")];
            let streams = [&space, &self.choir, &self.folders[0], &self.folders[1], &self.folders[2]];
            let streams =
                streams.map(ToString::to_string).into_iter().zip(["space", "choir", "open", "closed", "mine"]);
            persons.into_iter().chain(streams).fold(text.to_owned(), |text, (id, name)| text.replace(&id, name))
        }

        /// The changes `picked` stand for here: the number of a document, and what to do.
        fn changes(&self, picked: &[(usize, usize, usize)]) -> Vec<(DocumentId, Change)> {
            let change = |what: usize, n: usize| match what {
                0 => Change::Title(format!("Title {n}")),
                1 => {
                    Change::Kind([None, Some("part".into()), Some("score".into()), Some("none".into())][n % 4].clone())
                }
                2 => {
                    let value =
                        if n.is_multiple_of(4) { Value::Text("many".into()) } else { Value::Number(n.to_string()) };
                    Change::Field { key: "copies".into(), value }
                }
                3 => Change::ClearField("copies".into()),
                4 => Change::Trash,
                5 => Change::Restore,
                6 | 7 => Change::File(self.folders[n % 3].clone()),
                8 => Change::Unfile(self.folders[n % 3].clone()),
                9 | 10 => Change::Audience(match n % 5 {
                    0 => Audience::private(),
                    1 => shown(To::Person { person: self.bob.clone() }),
                    2 => shown(To::Group { group: self.choir.clone() }),
                    _ => Audience::space(),
                }),
                _ => Change::Owner(match n % 4 {
                    0 => Owner::Person(self.ada.clone()),
                    1 => Owner::Person(self.bob.clone()),
                    _ => Owner::Space,
                }),
            };
            picked.iter().map(|(document, what, n)| (self.documents[*document].clone(), change(*what, *n))).collect()
        }

        fn change_as(&mut self, who: usize, changes: &[(DocumentId, Change)]) -> Result<usize, Refused> {
            let person = [&self.ada, &self.bob][who];
            acting(&mut self.server, &self.space, person).change(&self.space, changes).map(|changed| changed.len())
        }
    }

    /// Many changes at once are what the same changes are one after the other – or none, if one of them is refused.
    fn at_once_as_one_by_one(seed: u64) -> (usize, usize) {
        let (mut single, mut many) = (school(), school());
        assert_eq!(single.told(), many.told());
        let mut dice = Dice(seed);
        let (mut made, mut refused) = (0, 0);
        for _ in 0..40 {
            let who = dice.below(2);
            let before = many.told();
            // Two of the documents, so that changes meet.
            let pair = [dice.below(6), dice.below(6)];
            let mut passed_on = BTreeSet::new();
            let mut picked = Vec::new();
            for _ in 0..=dice.below(6) {
                let (document, what, n) = (pair[dice.below(2)], dice.below(12), dice.below(100));
                // Whether it is in a folder then only folding tells: `a_document_shown_again_is_taken_out`.
                if (6..=8).contains(&what) && passed_on.contains(&document) {
                    continue;
                }
                if what > 8 {
                    passed_on.insert(document);
                }
                picked.push((document, what, n));
            }
            let mut done = 0;
            let mut error = None;
            for change in single.changes(&picked) {
                match single.change_as(who, &[change]) {
                    Ok(_) => done += 1,
                    Err(refused) => {
                        error = Some(refused.error);
                        break;
                    }
                }
            }
            let mut changes = many.changes(&picked);
            if let Some(AppError::NotFound(what)) = &error
                && what.starts_with("no document")
            {
                // Hidden from who hid it, maybe: they can go on only in the same go.
                assert!(many.change_as(who, &changes[..done]).is_ok());
                assert!(many.change_as(who, &changes[done..=done]).is_err());
                changes.clear();
                error = None;
            }
            match (error, many.change_as(who, &changes)) {
                (None, Ok(_)) => made += 1,
                (Some(error), Err(refusal)) => {
                    assert_eq!(refusal.document.as_ref(), Some(&changes[done].0), "{refusal}");
                    assert_eq!(std::mem::discriminant(&refusal.error), std::mem::discriminant(&error), "{refusal}");
                    assert_eq!(many.told(), before, "nothing is written");
                    refused += 1;
                    many.change_as(who, &changes[..done]).unwrap();
                }
                (one_by_one, at_once) => panic!("{one_by_one:?}, but {at_once:?}: {picked:?}"),
            }
            assert_eq!(single.told(), many.told(), "{picked:?}");
        }
        (made, refused)
    }

    #[test]
    fn many_changes_at_once_are_the_same_as_one_by_one() {
        let done: Vec<(usize, usize)> = std::thread::scope(|scope| {
            let runs: Vec<_> = (1..=4).map(|seed| scope.spawn(move || at_once_as_one_by_one(seed))).collect();
            runs.into_iter().map(|run| run.join().unwrap()).collect()
        });
        let (made, refused) = done.iter().fold((0, 0), |sum, run| (sum.0 + run.0, sum.1 + run.1));
        assert!(made > 20 && refused > 20, "{done:?}");
    }

    /// Each change is checked against what those before it leave.
    #[test]
    fn a_change_counts_for_the_next() {
        let mut school = school();
        let (of_ada, of_bob) = (school.documents[4].clone(), school.documents[5].clone());
        let copies = |value| Change::Field { key: "copies".into(), value };
        let part = Change::Kind(Some("part".into()));
        let one = |change: &Change| (of_ada.clone(), change.clone());
        let words = copies(Value::Text("many".into()));
        assert!(matches!(school.change_as(0, &[one(&part), one(&words)]).unwrap_err().error, AppError::Value(_)));
        school.change_as(0, &[one(&words), one(&part), one(&copies(Value::Number("3".into())))]).unwrap();
        // The same title as before, by way of another.
        let title = |text: &str| one(&Change::Title(text.into()));
        school.change_as(0, &[title("A"), title("B")]).unwrap();
        school.change_as(0, &[title("A"), title("B")]).unwrap();
        assert_eq!(school.server.document(&school.space, &of_ada).unwrap().title, "B");
        // What Bob gave to the space, he may not show to others: that needs `share`.
        let before = school.told();
        let shown = (of_bob.clone(), Change::Audience(shown(To::Group { group: school.choir.clone() })));
        let given = (of_bob.clone(), Change::Owner(Owner::Space));
        let refused = school.change_as(1, &[given.clone(), shown.clone()]).unwrap_err();
        assert!(matches!(refused.error, AppError::NotAllowed(_)), "{refused}");
        assert_eq!(school.told(), before);
        assert_eq!(school.change_as(1, &[shown, given]).unwrap(), 1);
        let view = school.server.whole(&school.space).unwrap();
        let above = school.server.streams.store().parents(&school.space, &view.streams[&of_bob]).unwrap();
        assert_eq!(school.named(&format!("{above:?}")), r#"[Stream(StreamId("choir"))]"#);
    }

    /// Whether a document is in a folder may hang on whom it is shown to: hidden, Bob's filing does not hold; shown
    /// again, it does – and is taken back in the same go.
    #[test]
    fn a_document_shown_again_is_taken_out() {
        let mut school = school();
        let (document, open) = (school.documents[5].clone(), school.folders[0].clone());
        let settings = FolderSettings { audience: Audience::space(), ..FolderSettings::default() };
        acting(&mut school.server, &school.space, &school.ada)
            .set_folder_settings(&school.space, &open, settings)
            .unwrap();
        let one = |change| (document.clone(), change);
        let (show, hide) = (one(Change::Audience(Audience::space())), one(Change::Audience(Audience::private())));
        let is_in = |school: &School| school.server.folders_of(&school.space, &document).unwrap().len();
        school.change_as(1, &[show.clone(), one(Change::File(open.clone()))]).unwrap();
        assert_eq!(is_in(&school), 1);
        school.change_as(1, &[hide]).unwrap();
        assert_eq!(is_in(&school), 0);
        school.change_as(1, &[show, one(Change::Unfile(open))]).unwrap();
        assert_eq!(is_in(&school), 0);
    }

    #[test]
    fn a_lock_refuses_all_of_it() {
        let mut school = school();
        let (first, locked) = (school.documents[0].clone(), school.documents[2].clone());
        acting(&mut school.server, &school.space, &school.ada)
            .lock(&school.space, &locked, "kept", Some(false))
            .unwrap();
        let before = school.told();
        for refused in [Change::Title("New".into()), Change::Trash, Change::Kind(Some("part".into()))] {
            let changes = [(first.clone(), Change::Title("New".into())), (locked.clone(), refused)];
            let refused = school.change_as(0, &changes).unwrap_err();
            assert_eq!(refused.document.as_ref(), Some(&locked));
            assert!(
                matches!(refused.error, AppError::NotAllowed(_)) && refused.to_string().contains(&locked.to_string())
            );
        }
        assert_eq!(school.told(), before);
        // Whom it is shown to is not of its revision.
        let shown = Change::Audience(shown(To::Group { group: school.choir.clone() }));
        assert_eq!(school.change_as(0, &[(first, shown.clone()), (locked, shown)]).unwrap(), 2);
        assert_eq!(school.change_as(0, &[]).unwrap(), 0);
    }
}
