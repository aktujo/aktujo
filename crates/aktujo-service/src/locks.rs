// SPDX-License-Identifier: MIT
//! Locks, rules by time, purging and persons who leave (`docs/rfc/0007-erasure-and-locks.md`).
//!
//! A lock fixes one revision of a document – its snapshot kept as an original – with the frontier of what its device
//! had seen; while it holds, nothing it did not see makes a revision (if it says so) or puts the document into the
//! bin, on every device alike ([`aktujo_core::doc::Documents::from_log_checked`]). Lock rules and the retention rules of
//! folders are promises: a device with the right writes what is due when it notices ([`Workspace::apply_rules`]) –
//! by its own clock, a convenience, not a proof. Purging throws a document's stream away at the relay and here.

use std::collections::{BTreeMap, BTreeSet};

use aktujo_core::doc::{Document, DocumentEvent, Lock, Revision, Value};
use aktujo_core::{LockRule, Owner, Right, Scope, Since, SpaceEvent, days_of};
use kernoid_core::log::DeviceId;
use kernoid_crypt::stream::PersonId;
use kernoid_spaces::now_ms;

use crate::{AppError, DocumentId, Sha256Hash, SpaceId, StreamId, Workspace, held};

/// A document due under a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Due {
    /// To be locked by a lock rule.
    Lock {
        /// The document.
        document: DocumentId,
        /// The rule.
        rule: String,
    },
    /// To go into the bin by a retention rule of a folder, to be offered for purging.
    Bin {
        /// The document.
        document: DocumentId,
        /// The folder whose rule it is.
        folder: StreamId,
        /// Why.
        reason: String,
    },
}

/// What applying the rules did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleApplied {
    /// Documents locked.
    pub locked: Vec<DocumentId>,
    /// Documents put into the bin.
    pub binned: Vec<DocumentId>,
}

/// What happens to the documents a person owns when the person is removed (`docs/rfc/0007-erasure-and-locks.md`,
/// When a person leaves). Their private documents nobody else can read – they go with the person's keys. Taking
/// documents along is an export made on a device of the person, before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leaving {
    /// The person's shared documents stay, owned by the space.
    ToSpace,
    /// The person's shared documents go to another person.
    To(PersonId),
    /// The person asked to be forgotten: their documents are purged and their name erased. Locked documents stay.
    Erase,
    /// As [`Leaving::Erase`], also those documents about which something is held back: who asks was shown what
    /// ([`AppError::HeldBack`]) and gives its [`crate::HeldBack::code`].
    EraseConfirmed(String),
}

impl Leaving {
    /// Whether the person is forgotten.
    fn erases(&self) -> bool {
        matches!(self, Leaving::Erase | Leaving::EraseConfirmed(_))
    }
}

/// When a rule counts from for a document: when it was added, or the confirmed date of a field; none if it has none.
fn start(document: &Document, since: &Since) -> Option<i64> {
    match since {
        Since::Added => Some((document.added.wall_ms / 86_400_000) as i64),
        Since::Field { key } => match document.fields.get(key)?.confirmed.as_ref()?.value.clone() {
            Value::Date(day) => days_of(&day),
            _ => None,
        },
    }
}

impl Workspace {
    /// The frontier of a document's stream: for every device, the last of its events in it.
    fn frontier(&self, space: &SpaceId, stream: &StreamId) -> Result<BTreeMap<DeviceId, u64>, AppError> {
        let mut seen = BTreeMap::new();
        for (_, event) in self.streams.log(space, stream)?.shown.ordered() {
            let last = seen.entry(event.time.device.clone()).or_insert(0);
            *last = (*last).max(event.seq);
        }
        Ok(seen)
    }

    /// Locks the current revision of a document, with a reason; `new_revisions` as given, else as the space says.
    /// Needs `lock`. Returns the lock.
    pub fn lock(
        &mut self,
        space: &SpaceId,
        document: &DocumentId,
        reason: &str,
        new_revisions: Option<bool>,
    ) -> Result<Lock, AppError> {
        self.may_write(space)?;
        self.may(space, Right::Lock)?;
        let new_revisions = new_revisions.unwrap_or(self.settings(space)?.new_revisions);
        let id = kernoid_codec::base64::hex::encode(kernoid_core::random::<8>());
        self.write_lock(space, document, id, reason.trim(), new_revisions, None)
    }

    fn write_lock(
        &mut self,
        space: &SpaceId,
        document: &DocumentId,
        id: String,
        reason: &str,
        new_revisions: bool,
        rule: Option<String>,
    ) -> Result<Lock, AppError> {
        if self.document(space, document)?.trashed {
            return Err(AppError::NotAllowed("a document in the bin is not locked".into()));
        }
        let revision = self.keep_snapshot(space, document)?;
        let stream = self.stream_of(space, document)?;
        let seen = self.frontier(space, &stream)?;
        let lock = Lock { id, revision, seen, reason: reason.to_owned(), new_revisions, rule };
        self.write_document(space, &DocumentEvent::DocumentLocked { document: document.clone(), lock: lock.clone() })?;
        Ok(lock)
    }

    /// Lifts a lock. What it refused while it held stays refused. Needs `unlock`.
    pub fn unlock(&mut self, space: &SpaceId, document: &DocumentId, lock: &str) -> Result<(), AppError> {
        self.may_write(space)?;
        self.may(space, Right::Unlock)?;
        if !self.document(space, document)?.locks.contains_key(lock) {
            return Err(AppError::NotFound(format!("no lock {lock} on this document")));
        }
        let stream = self.stream_of(space, document)?;
        let seen = self.frontier(space, &stream)?;
        let event = DocumentEvent::DocumentUnlocked { document: document.clone(), lock: lock.to_owned(), seen };
        self.write_document(space, &event)
    }

    /// A revision of a document by the hash of its snapshot – the one a lock fixed, for example.
    pub fn revision(
        &self,
        space: &SpaceId,
        document: &DocumentId,
        revision: &Sha256Hash,
    ) -> Result<Revision, AppError> {
        self.stream_of(space, document)?;
        let bytes = self.original(revision)?;
        Revision::from_snapshot(&bytes)
            .filter(|r| r.document == *document)
            .ok_or_else(|| AppError::NotFound(format!("no revision {revision} of this document")))
    }

    /// Events refused by a lock or by rights – conflicts for people, never resolved silently.
    pub fn conflicts(&self, space: &SpaceId) -> Result<Vec<String>, AppError> {
        let view = self.view(space)?;
        let mut conflicts: Vec<String> = view
            .skipped
            .iter()
            .filter_map(|s| match s {
                aktujo_core::doc::Skipped::Locked { document, lock, .. } => {
                    Some(format!("a change of {document} refused by the lock {lock}"))
                }
                aktujo_core::doc::Skipped::NotAllowed { reason, .. } => Some(reason.clone()),
                _ => None,
            })
            .collect();
        conflicts.extend(view.refused.iter().map(|(_, reason)| reason.clone()));
        Ok(conflicts)
    }

    // Lock rules

    /// The lock rules of a space.
    pub fn lock_rules(&self, space: &SpaceId) -> Result<Vec<LockRule>, AppError> {
        Ok(self.view(space)?.access.lock_rules.values().cloned().collect())
    }

    /// Defines a lock rule, or defines it anew. Needs `lock`.
    pub fn define_lock_rule(&mut self, space: &SpaceId, mut rule: LockRule) -> Result<(), AppError> {
        rule.id = aktujo_core::role_id(&rule.id)?;
        if rule.days == 0 {
            return Err(aktujo_core::AccessError::NoDays.into());
        }
        match &rule.scope {
            Scope::Kind { kind } => {
                self.kind(space, kind)?;
            }
            Scope::Folder { folder } => {
                self.folder(space, folder)?;
            }
            Scope::All => {}
        }
        self.may(space, Right::Lock)?;
        self.write_space(space, &SpaceEvent::LockRuleDefined { rule })
    }

    /// Removes a lock rule; the locks it wrote stay. Needs `lock`.
    pub fn remove_lock_rule(&mut self, space: &SpaceId, rule: &str) -> Result<(), AppError> {
        self.may(space, Right::Lock)?;
        if !self.view(space)?.access.lock_rules.contains_key(rule) {
            return Err(AppError::NotFound(format!("no lock rule {rule:?}")));
        }
        self.write_space(space, &SpaceEvent::LockRuleRemoved { rule: rule.to_owned() })
    }

    /// The streams of the folders a document is in, also through folders above them.
    fn folders_above(&self, space: &SpaceId, document: &DocumentId) -> Result<BTreeSet<StreamId>, AppError> {
        let view = self.view(space)?;
        let stream = self.stream_of(space, document)?;
        let mut found: BTreeSet<StreamId> =
            view.folders.values().filter(|f| f.documents.contains(&stream)).map(|f| f.id.clone()).collect();
        let mut next: Vec<StreamId> = found.iter().cloned().collect();
        while let Some(id) = next.pop() {
            for above in view.folders.values().filter(|f| f.folders.contains(&id)) {
                if found.insert(above.id.clone()) {
                    next.push(above.id.clone());
                }
            }
        }
        Ok(found)
    }

    /// What is due in a space today: documents a lock rule is to lock, documents a folder's retention rule is to put
    /// into the bin – of what this device can read. A date field counts with its confirmed value.
    pub fn due(&self, space: &SpaceId) -> Result<Vec<Due>, AppError> {
        let view = self.view(space)?;
        let today = (now_ms() / 86_400_000) as i64;
        let mut due = Vec::new();
        for document in view.documents.active() {
            let above = self.folders_above(space, &document.id)?;
            for rule in view.access.lock_rules.values() {
                let applies = match &rule.scope {
                    Scope::All => true,
                    Scope::Kind { kind } => document.kind.as_ref() == Some(kind),
                    Scope::Folder { folder } => above.contains(folder),
                };
                let made = document.locks.values().any(|held| held.lock.rule.as_ref() == Some(&rule.id));
                if applies
                    && !made
                    && start(document, &rule.from).is_some_and(|from| from + i64::from(rule.days) <= today)
                {
                    due.push(Due::Lock { document: document.id.clone(), rule: rule.id.clone() });
                }
            }
            if document.is_locked() {
                continue;
            }
            // In several folders, the latest date holds – deleting cannot be undone.
            let mut latest: Option<(i64, StreamId, String)> = None;
            for folder in above.iter().filter_map(|f| view.folders.get(f)) {
                for rule in &folder.settings.retention {
                    if let Some(from) = start(document, &rule.from) {
                        let at = from + i64::from(rule.days);
                        if latest.as_ref().is_none_or(|(l, _, _)| at > *l) {
                            latest = Some((at, folder.id.clone(), rule.reason.clone()));
                        }
                    }
                }
            }
            if let Some((at, folder, reason)) = latest
                && at <= today
            {
                due.push(Due::Bin { document: document.id.clone(), folder, reason });
            }
        }
        Ok(due)
    }

    /// Writes what is due and this device may write: locks with `lock` – one per rule and document, the same identity
    /// on every device –, documents into the bin with `write`. What it may not, it leaves for another device.
    pub fn apply_rules(&mut self, space: &SpaceId) -> Result<RuleApplied, AppError> {
        let mut applied = RuleApplied::default();
        if self.may_write(space).is_err() {
            return Ok(applied);
        }
        let may_lock = self.may(space, Right::Lock).is_ok();
        for due in self.due(space)? {
            match due {
                Due::Lock { document, rule } if may_lock => {
                    let Some(rule) = self.view(space)?.access.lock_rules.get(&rule).cloned() else { continue };
                    let id = Sha256Hash::of(format!("lock rule {} {document}", rule.id).as_bytes()).to_string()[..16]
                        .to_owned();
                    if self.document(space, &document)?.locks.contains_key(&id) {
                        continue;
                    }
                    self.write_lock(space, &document, id, &rule.reason, rule.new_revisions, Some(rule.id))?;
                    applied.locked.push(document);
                }
                Due::Lock { .. } => {}
                Due::Bin { document, folder, .. } => {
                    // A lock may be held back, that the document was taken out of the folder, or that the rule was.
                    if self.stream_held_back(space, &folder)? || self.document_held_back(space, &document)?.is_some() {
                        continue;
                    }
                    if self.trash(space, &document).is_ok() {
                        applied.binned.push(document);
                    }
                }
            }
        }
        Ok(applied)
    }

    /// Applies the rules of every space here ([`Workspace::apply_rules`]); a space that fails is left for next time.
    pub fn apply_all_rules(&mut self) -> Result<BTreeMap<SpaceId, RuleApplied>, AppError> {
        let mut applied = BTreeMap::new();
        for space in self.spaces()?.into_iter().map(|info| info.id) {
            if let Ok(done) = self.apply_rules(&space) {
                applied.insert(space, done);
            }
        }
        Ok(applied)
    }

    // Purging

    /// Purges a document from the bin, for good: its stream – events, originals, links – removed at the relay and on
    /// every device that synchronises; what stays is that it was purged, by whom and when. Not while it is locked.
    /// Its own person's documents need no right but kernoid's `purge` of the device; those of the space `purge`.
    /// Refused while something about it is held back ([`AppError::HeldBack`]): a lock may be among it.
    pub fn purge(&mut self, space: &SpaceId, document: &DocumentId) -> Result<(), AppError> {
        self.purge_if(space, document, None)
    }

    /// As [`Workspace::purge`], although something about the document is held back: somebody was shown it and confirmed it
    /// with its [`crate::HeldBack::code`]. What is held back is lost with the document; that it was is in the record.
    pub fn purge_confirmed(&mut self, space: &SpaceId, document: &DocumentId, code: &str) -> Result<(), AppError> {
        self.purge_if(space, document, Some(code))
    }

    fn purge_if(&mut self, space: &SpaceId, document: &DocumentId, code: Option<&str>) -> Result<(), AppError> {
        self.view(space)?;
        self.look_again(space)?;
        let doc = self.document(space, document)?;
        if !doc.trashed {
            return Err(AppError::NotAllowed("only a document in the bin is purged".into()));
        }
        if doc.is_locked() {
            return Err(AppError::NotAllowed("a locked document is not purged".into()));
        }
        match doc.owner.clone() {
            Owner::Person(person) if person == self.me(space)? => {}
            Owner::Person(_) => {
                return Err(AppError::NotAllowed("a person's document is purged by that person".into()));
            }
            Owner::Space => self.may(space, Right::Purge)?,
        }
        let despite = held::confirmed(self.document_held_back(space, document)?, code)?;
        let stream = self.stream_of(space, document)?;
        self.purge_despite(space, &stream, despite.as_ref())
    }

    // Persons

    /// Removes a person with all their devices (`docs/rfc/0007-erasure-and-locks.md`, When a person leaves): the
    /// documents of the space stay; the person's shared documents go to the space, to another person, or – when the
    /// person asked to be forgotten – are purged with their name. Documents nobody else sees are purged in any case,
    /// where this device can read them at all. Locked documents are never purged: they stay with the space. Needs
    /// `members`, and `purge` to forget a person.
    ///
    /// A document about which something is held back is not purged ([`AppError::HeldBack`]): with one among those to be
    /// purged, [`Leaving::Erase`] is refused before anything is done – it is asked again with
    /// [`Leaving::EraseConfirmed`] –, and what nobody else sees goes to the space.
    ///
    /// What becomes of the documents is written by this device as itself, also when it acts for someone: they do not
    /// see all of them.
    pub fn remove_person(&mut self, space: &SpaceId, person: &PersonId, leaving: Leaving) -> Result<(), AppError> {
        self.may_remove(space, person, &leaving)?;
        if leaving.erases() {
            self.look_again(space)?;
            let code = if let Leaving::EraseConfirmed(code) = &leaving { Some(code.as_str()) } else { None };
            held::confirmed(self.leaves_held_back(space, person)?, code)?;
        }
        self.take_out(space, person, &leaving)
    }

    /// Whether whoever asks may remove a person, and the documents can go where they are to.
    fn may_remove(&self, space: &SpaceId, person: &PersonId, leaving: &Leaving) -> Result<(), AppError> {
        self.may(space, Right::Members)?;
        if *person == self.me(space)? {
            return Err(AppError::NotAllowed("a person does not remove themselves".into()));
        }
        if *person == self.streams.person(space)? {
            return Err(AppError::NotAllowed("the server that keeps the space is not removed from it".into()));
        }
        if self.streams.roster(space)?.person(person).is_none() {
            return Err(AppError::NotFound(format!("no person {person}")));
        }
        self.keeps_an_admin(space, person)?;
        if let Leaving::To(other) = leaving
            && (other == person || self.streams.roster(space)?.person(other).is_none())
        {
            return Err(AppError::NotFound(format!("no person {other} to give the documents to")));
        }
        if leaving.erases() {
            self.may(space, Right::Purge)?;
        }
        Ok(())
    }

    fn take_out(&mut self, space: &SpaceId, person: &PersonId, leaving: &Leaving) -> Result<(), AppError> {
        // Removed first: handing on a person's documents is allowed for whoever removed them, once they are gone.
        self.streams.remove_person(space, person)?;
        self.refresh(space)?;
        let acting = self.acting.take();
        let settled = self.settle(space, person, leaving);
        self.acting = acting;
        self.look_as_acting();
        settled
    }

    /// Forgets a person for good, for a server whose account was deleted: takes them out of the space if they are still
    /// in it, purges the documents they own and their name. Asked again after it failed halfway, it goes on; locked
    /// documents stay with the space. Those about which something is held back are left as they are, and it says so at the end
    /// with [`AppError::HeldBack`]: it is asked again later, or with [`Workspace::erase_person_confirmed`].
    pub fn erase_person(&mut self, space: &SpaceId, person: &PersonId) -> Result<(), AppError> {
        self.erase(space, person, &Leaving::Erase)
    }

    /// As [`Workspace::erase_person`], also what waits for something held back: somebody was shown what
    /// [`Workspace::erasure_held_back`] says and confirmed it with its code.
    pub fn erase_person_confirmed(&mut self, space: &SpaceId, person: &PersonId, code: &str) -> Result<(), AppError> {
        self.look_again(space)?;
        held::confirmed(self.erasure_held_back(space, person)?, Some(code))?;
        self.erase(space, person, &Leaving::EraseConfirmed(code.to_owned()))
    }

    fn erase(&mut self, space: &SpaceId, person: &PersonId, leaving: &Leaving) -> Result<(), AppError> {
        self.not_acting()?;
        if self.streams.roster(space)?.person(person).is_some() {
            self.may_remove(space, person, leaving)?;
            return self.take_out(space, person, leaving);
        }
        self.settle(space, person, leaving)
    }

    /// The documents of `person` nobody else in the space sees.
    pub(crate) fn seen_by_nobody_else(
        &self,
        space: &SpaceId,
        person: &PersonId,
    ) -> Result<BTreeSet<DocumentId>, AppError> {
        let view = self.whole(space)?;
        let today = aktujo_core::day_of(kernoid_spaces::now_ms());
        let server = self.streams.person(space)?;
        let roster = self.streams.roster(space)?;
        let others = roster.persons().filter(|p| p.id != *person && !(self.blobs.is_none() && p.id == server));
        let seen: BTreeSet<_> = others.flat_map(|p| view.streams_seen_by(&p.id, &today)).collect();
        let own = Owner::Person(person.clone());
        let owned = view.documents.active().chain(view.documents.trashed()).filter(|d| d.owner == own);
        Ok(owned
            .filter(|d| view.streams.get(&d.id).is_some_and(|stream| !seen.contains(stream)))
            .map(|d| d.id.clone())
            .collect())
    }

    /// Hands on or purges what a person who is no longer in the space owns there, as this device itself.
    fn settle(&mut self, space: &SpaceId, person: &PersonId, leaving: &Leaving) -> Result<(), AppError> {
        self.look_again(space)?;
        // A device that may not purge hands them to the space, which shows them to nobody either.
        let may_purge = self.may(space, Right::Purge).is_ok();
        let private = self.seen_by_nobody_else(space, person)?;
        let owned: Vec<(DocumentId, bool)> = self
            .whole(space)?
            .documents
            .active()
            .chain(self.whole(space)?.documents.trashed())
            .filter(|d| d.owner == Owner::Person(person.clone()))
            .map(|d| (d.id.clone(), d.is_locked()))
            .collect();
        for (document, locked) in owned {
            let purge = leaving.erases() || may_purge && private.contains(&document);
            let held = self.document_held_back(space, &document)?;
            let waits = held.is_some() && !matches!(leaving, Leaving::EraseConfirmed(_));
            if purge && !locked && waits && leaving.erases() {
                continue;
            }
            if purge && !locked && !waits {
                if !self.document(space, &document)?.trashed {
                    self.write_document(space, &DocumentEvent::DocumentTrashed { document: document.clone() })?;
                }
                let stream = self.stream_of(space, &document)?;
                self.purge_despite(space, &stream, held.as_ref())?;
                continue;
            }
            let to = match leaving {
                // What is private is no one else's to have, locked or not.
                Leaving::To(other) if !private.contains(&document) => Owner::Person(other.clone()),
                _ => Owner::Space,
            };
            self.write_document(space, &DocumentEvent::DocumentOwner { document: document.clone(), owner: to })?;
            let stream = self.stream_of(space, &document)?;
            self.relink(space, &stream)?;
        }
        if leaving.erases() {
            self.purge_name(space, person)?;
            held::confirmed(self.leaves_held_back(space, person)?, None)?;
        }
        Ok(())
    }

    /// Erases the name of a person, if it is still there. Whatever is held back: nothing but the name is lost with it.
    fn purge_name(&mut self, space: &SpaceId, person: &PersonId) -> Result<(), AppError> {
        let access = &self.view(space)?.access;
        match access.name_streams.get(person).filter(|stream| !access.purged.contains_key(stream)).cloned() {
            Some(stream) => self.purge_stream(space, &stream),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FieldDef, FieldType, Kind, NewFile};

    fn pdf(bytes: &[u8]) -> NewFile<'_> {
        NewFile { name: "Receipt.pdf", media_type: "application/pdf", bytes }
    }

    #[test]
    fn a_locked_revision_holds_and_is_kept() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let space = w.found_space("Books").unwrap();
        let receipt = w.add_document(&space, pdf(b"%PDF receipt")).unwrap().document;
        w.set_title(&space, &receipt, "Receipt 1").unwrap();
        let lock = w.lock(&space, &receipt, "Tax return 2026", Some(false)).unwrap();
        assert!(matches!(w.trash(&space, &receipt), Err(AppError::NotAllowed(_))));
        // A change while it holds is written, and refused – on every device alike.
        w.set_title(&space, &receipt, "Changed").unwrap();
        assert_eq!(w.document(&space, &receipt).unwrap().title, "Receipt 1");
        assert_eq!(w.conflicts(&space).unwrap().len(), 1);
        let revision = w.revision(&space, &receipt, &lock.revision).unwrap();
        assert_eq!(revision.title, "Receipt 1");

        w.unlock(&space, &receipt, &lock.id).unwrap();
        w.set_title(&space, &receipt, "Receipt one").unwrap();
        let doc = w.document(&space, &receipt).unwrap();
        assert_eq!(doc.title, "Receipt one");
        assert!(!doc.is_locked());
        // The locked revision can still be shown.
        assert_eq!(w.revision(&space, &receipt, &lock.revision).unwrap().title, "Receipt 1");
    }

    #[test]
    fn rules_lock_and_bin_what_is_due_and_purging_forgets() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let space = w.found_space("Books").unwrap();
        let receipt = Kind::new("receipt", "Receipt", vec![FieldDef::new("date", "Date", FieldType::Date)]);
        w.define_kind(&space, receipt).unwrap();
        let old = w.add_document(&space, pdf(b"%PDF old")).unwrap().document;
        w.set_kind(&space, &old, Some("receipt")).unwrap();
        w.set_field(&space, &old, "date", Value::Date("2020-01-01".into())).unwrap();
        let rule = LockRule {
            id: "tax".into(),
            scope: Scope::Kind { kind: "receipt".into() },
            days: 30,
            from: Since::Field { key: "date".into() },
            reason: "Tax".into(),
            new_revisions: false,
        };
        w.define_lock_rule(&space, rule).unwrap();
        assert_eq!(w.due(&space).unwrap(), vec![Due::Lock { document: old.clone(), rule: "tax".into() }]);
        assert_eq!(w.apply_rules(&space).unwrap().locked, vec![old.clone()]);
        assert!(w.due(&space).unwrap().is_empty(), "one lock per rule and document");

        let scratch = w.add_document(&space, pdf(b"%PDF scratch")).unwrap().document;
        let tmp = w.make_folder(&space, "Temporary", Owner::Space, None).unwrap();
        let mut settings = w.folder(&space, &tmp).unwrap().settings.clone();
        settings.retention = vec![aktujo_core::RetentionRule {
            days: 1,
            from: Since::Field { key: "date".into() },
            reason: "old".into(),
        }];
        w.set_folder_settings(&space, &tmp, settings).unwrap();
        w.file(&space, &scratch, &tmp).unwrap();
        w.file(&space, &old, &tmp).unwrap();
        w.set_field(&space, &scratch, "date", Value::Date("2021-05-05".into())).unwrap();
        let applied = w.apply_rules(&space).unwrap();
        assert_eq!(applied.binned, vec![scratch.clone()], "a locked document is left alone");

        assert!(matches!(w.purge(&space, &old), Err(AppError::NotAllowed(_))));
        let hash = w.document(&space, &scratch).unwrap().current().original.hash;
        w.purge(&space, &scratch).unwrap();
        assert!(matches!(w.document(&space, &scratch), Err(AppError::NotFound(_))));
        assert!(w.original(&hash).is_err(), "its originals are gone");
        assert_eq!(w.spaces().unwrap()[0].trashed, 0);
    }
}
