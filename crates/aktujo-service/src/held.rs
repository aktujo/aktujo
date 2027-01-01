// SPDX-License-Identifier: MIT
//! What a space holds back: events a device with a wrong clock dated too far ahead. At a relay kernoid keeps them and
//! shows them once their time has come (`kernoid_spaces::streams::StreamLog`). Until then they count for nothing here
//! – a lock among them does not hold, a new owner is not the owner –, and nobody sees that they are there.
//!
//! So what cannot be undone waits, but only for what it concerns: a document is not purged while something about it is
//! held back, and a space nobody is in any more is not removed while anything in it is. Everything else goes on, and
//! [`crate::SpaceInfo::held_back`] says what is missing. Nor does it wait against a person's will: somebody can ask to be
//! forgotten today, and a date can be years ahead. Who was shown what is held back confirms it with [`HeldBack::code`].

use std::collections::{BTreeMap, BTreeSet};

use aktujo_core::{FolderEvent, doc::Document};
use kernoid_core::log::{DeviceId, EventHash, Log};
use kernoid_crypt::stream::{PersonId, StreamId};

use crate::{AppError, DocumentId, SpaceId, Workspace, access::Access};

/// What is there and not shown yet, as it is dated too far ahead: in a space, or about a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBack {
    /// How many changes.
    pub changes: usize,
    /// When all of them are shown at the latest, in milliseconds since 1970: the time of the last.
    pub until: u64,
    /// The devices that dated them.
    pub by: Vec<HeldBy>,
    /// Stands for exactly these changes: who confirms that something is deleted in spite of them gives it back. Another
    /// as soon as one is added or shown.
    pub code: String,
}

/// What one device dated too far ahead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBy {
    /// The device, as events name it.
    pub device: String,
    /// What people call it: the name of its person, or else its own, as far as it has one.
    pub name: Option<String>,
    /// How many changes.
    pub changes: usize,
    /// When all of them are shown at the latest, in milliseconds since 1970.
    pub until: u64,
}

impl std::fmt::Display for HeldBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (n, by) in self.by.iter().enumerate() {
            let name = by.name.as_deref().unwrap_or(&by.device);
            let day = aktujo_core::day_of(by.until);
            write!(f, "{}{name}: {} until {day}", if n > 0 { ", " } else { "" }, by.changes)?;
        }
        Ok(())
    }
}

/// An event held back.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ahead {
    hash: EventHash,
    device: DeviceId,
    time: u64,
    /// The stream of the document it is about, if that is not the one it is in.
    about: Option<StreamId>,
}

/// What one stream holds back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Held(Vec<Ahead>);

impl Held {
    /// Of the events held back in a stream; none if there are none.
    pub(crate) fn of(held_back: &Log) -> Option<Held> {
        let ahead = |(hash, event): &(EventHash, &kernoid_core::log::Event)| Ahead {
            hash: *hash,
            device: event.time.device.clone(),
            time: event.time.wall_ms,
            about: match event.payload() {
                Ok(FolderEvent::DocumentFiled { document } | FolderEvent::DocumentUnfiled { document }) => {
                    Some(document)
                }
                _ => None,
            },
        };
        let held: Vec<_> = held_back.ordered().iter().map(ahead).collect();
        (!held.is_empty()).then_some(Held(held))
    }
}

impl Workspace {
    /// What a space holds back, in all its streams this device can open – whoever asks: something may seem to be missing
    /// to everybody.
    pub fn held_back(&self, space: &SpaceId) -> Result<Option<HeldBack>, AppError> {
        self.held_where(space, |_, _| true)
    }

    /// What is held back about a document: in its own stream, or that it was filed in a folder or taken out of one.
    pub fn document_held_back(&self, space: &SpaceId, document: &DocumentId) -> Result<Option<HeldBack>, AppError> {
        self.about_held_back(space, &[document.clone()].into())
    }

    fn about_held_back(&self, space: &SpaceId, documents: &BTreeSet<DocumentId>) -> Result<Option<HeldBack>, AppError> {
        let view = self.whole(space)?;
        let streams: BTreeSet<_> = documents.iter().filter_map(|document| view.streams.get(document)).collect();
        self.held_where(space, |stream, about| streams.contains(stream) || about.is_some_and(|a| streams.contains(a)))
    }

    /// What is held back about the documents that are purged when a person is forgotten: those they own, but for locked
    /// ones.
    pub(crate) fn leaves_held_back(&self, space: &SpaceId, person: &PersonId) -> Result<Option<HeldBack>, AppError> {
        let documents = &self.whole(space)?.documents;
        let theirs = |d: &&Document| d.owner.person() == Some(person) && !d.is_locked();
        let purged = documents.active().chain(documents.trashed()).filter(theirs).map(|d| d.id.clone()).collect();
        self.about_held_back(space, &purged)
    }

    /// What the erasure of a person who is out of the space waits for, for a server: what is held back about the documents
    /// they left, and in a space nobody is in any more, which is removed then, all there is.
    pub fn erasure_held_back(&self, space: &SpaceId, person: &PersonId) -> Result<Option<HeldBack>, AppError> {
        if self.others(space)?.is_empty() { self.held_back(space) } else { self.leaves_held_back(space, person) }
    }

    /// Whether anything in a stream is held back.
    pub(crate) fn stream_held_back(&self, space: &SpaceId, stream: &StreamId) -> Result<bool, AppError> {
        Ok(self.whole(space)?.parts.held.contains_key(stream))
    }

    fn held_where(
        &self,
        space: &SpaceId,
        wanted: impl Fn(&StreamId, Option<&StreamId>) -> bool,
    ) -> Result<Option<HeldBack>, AppError> {
        let view = self.whole(space)?;
        let mut devices: BTreeMap<&DeviceId, (usize, u64)> = BTreeMap::new();
        let mut hashes = BTreeSet::new();
        for (stream, held) in &view.parts.held {
            for ahead in held.0.iter().filter(|ahead| wanted(stream, ahead.about.as_ref())) {
                let (changes, until) = devices.entry(&ahead.device).or_default();
                *changes += 1;
                *until = ahead.time.max(*until);
                hashes.insert(ahead.hash.to_string());
            }
        }
        if devices.is_empty() {
            return Ok(None);
        }
        let roster = self.streams.roster(space)?;
        let name = |access: &Access, device: &DeviceId| {
            let person = access.person_of(device)?;
            let given = || roster.person(person).and_then(|person| person.name.clone());
            let called = || roster.devices_of(person).find(|known| known.device == *device)?.name.clone();
            view.names.get(person).cloned().or_else(given).or_else(called)
        };
        let by: Vec<_> = devices
            .into_iter()
            .map(|(device, (changes, until))| HeldBy {
                device: device.to_string(),
                name: name(&view.access, device),
                changes,
                until,
            })
            .collect();
        let hashes = hashes.into_iter().collect::<Vec<_>>().join("\n");
        let digest = kernoid_core::Sha256Hash::of(format!("{space}\n{hashes}").as_bytes()).to_string();
        Ok(Some(HeldBack {
            changes: by.iter().map(|by| by.changes).sum(),
            until: by.iter().map(|by| by.until).max().unwrap_or_default(),
            by,
            code: digest[digest.len() - 12..].to_owned(),
        }))
    }

    /// Before something is purged: folds all of the space again if it held something back, as that is shown once its time
    /// has come, without anything new arriving.
    pub(crate) fn look_again(&mut self, space: &SpaceId) -> Result<(), AppError> {
        if !self.whole(space)?.parts.held.is_empty() {
            self.streams.store().note_all(space);
            self.refresh(space)?;
        }
        Ok(())
    }
}

/// Refuses what cannot be undone while something is held back, unless exactly that was confirmed.
pub(crate) fn confirmed(held: Option<HeldBack>, code: Option<&str>) -> Result<Option<HeldBack>, AppError> {
    match held {
        Some(held) if code != Some(held.code.as_str()) => Err(AppError::HeldBack(Box::new(held))),
        held => Ok(held),
    }
}

#[cfg(any(test, feature = "testing"))]
impl Workspace {
    /// For tests: puts a change into a space as if it had arrived from a device whose clock is `ahead` milliseconds
    /// ahead. It gives the space another name – or, with a document, that one another title.
    #[doc(hidden)]
    pub fn arrives_ahead(
        &mut self,
        space: &SpaceId,
        document: Option<&DocumentId>,
        ahead: u64,
    ) -> Result<(), AppError> {
        use kernoid_spaces::store::streams::StreamBackend as _;

        let stream = match document {
            Some(document) => self.stream_of(space, document)?,
            None => self.streams.space_stream(space)?,
        };
        let (seq, prev) = self.streams.chain_head(space, &stream)?;
        let time = kernoid_core::log::Hlc {
            wall_ms: kernoid_spaces::now_ms() + ahead,
            counter: 0,
            device: self.streams.device_name().clone(),
        };
        let title = "Later".to_owned();
        let event = match document.cloned() {
            Some(document) => {
                let titled = aktujo_core::doc::DocumentEvent::DocumentTitle { document, title };
                kernoid_core::log::Event::new(time, seq, prev, &titled)
            }
            None => {
                let named = aktujo_core::SpaceEvent::SpaceNamed { name: title };
                kernoid_core::log::Event::new(time, seq, prev, &named)
            }
        };
        let event = event.expect("a valid event");
        let canonical = event.to_canonical().expect("canonical");
        let hash = kernoid_core::Sha256Hash::of(&canonical).to_string();
        self.streams.store().add_stream_event(space, &stream, &hash, &canonical)?;
        self.refresh(space)
    }
}

#[cfg(test)]
mod tests {
    use aktujo_core::doc::{DocumentEvent, Lock};
    use aktujo_core::{Audience, Owner, RetentionRule, Since};
    use kernoid_core::log::{Event, Hlc};
    use kernoid_crypt::stream::StreamId;
    use kernoid_spaces::now_ms;
    use serde::Serialize;

    use super::*;
    use crate::{Document, DocumentId, Leaving, NewFile, Sha256Hash, Value};

    const DAY: u64 = 24 * 60 * 60 * 1000;
    const YEAR: u64 = 365 * DAY;

    /// Writes as a device whose clock is `ahead` milliseconds ahead. Only before the space is at a relay.
    fn write_ahead(w: &mut Workspace, space: &SpaceId, stream: &StreamId, event: &impl Serialize, ahead: u64) {
        let (seq, prev) = w.streams.chain_head(space, stream).unwrap();
        let time = Hlc { wall_ms: now_ms() + ahead, counter: 0, device: w.streams.device_name().clone() };
        let event = Event::new(time, seq, prev, event).unwrap();
        w.streams.write_events(&[(space.clone(), stream.clone(), event)]).unwrap();
        w.refresh(space).unwrap();
    }

    fn add(w: &mut Workspace, space: &SpaceId, title: &str) -> DocumentId {
        let file = NewFile { name: title, media_type: "text/plain", bytes: title.as_bytes() };
        w.add_document(space, file).unwrap().document
    }

    /// A space at a relay with two documents; the first was locked by a device whose clock was `ahead`.
    fn locked_ahead(ahead: u64) -> (Workspace, SpaceId, DocumentId, DocumentId) {
        let mut w = Workspace::in_memory("laptop").unwrap();
        w.set_device_name("Laptop").unwrap();
        let space = w.found_space("Books").unwrap();
        let (receipt, scratch) = (add(&mut w, &space, "Receipt"), add(&mut w, &space, "Scratch"));
        let lock = Lock {
            id: "tax".into(),
            revision: Sha256Hash::of(b"revision"),
            seen: BTreeMap::new(),
            reason: "Tax return".into(),
            new_revisions: false,
            rule: None,
        };
        let stream = w.stream_of(&space, &receipt).unwrap();
        let event = DocumentEvent::DocumentLocked { document: receipt.clone(), lock };
        write_ahead(&mut w, &space, &stream, &event, ahead);
        assert!(w.document(&space, &receipt).unwrap().is_locked(), "without a relay everything is shown");
        w.start_sync(&space, &crate::test_relay(), None).unwrap();
        (w, space, receipt, scratch)
    }

    fn document<'a>(w: &'a Workspace, space: &SpaceId, document: &DocumentId) -> &'a Document {
        w.document(space, document).unwrap()
    }

    fn held(refused: Result<(), AppError>) -> HeldBack {
        match refused {
            Err(AppError::HeldBack(held)) => *held,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_the_document_it_is_about_is_not_purged() {
        let (mut w, space, receipt, scratch) = locked_ahead(YEAR);
        assert!(!document(&w, &space, &receipt).is_locked(), "it does not count yet");
        w.trash(&space, &receipt).unwrap();
        w.trash(&space, &scratch).unwrap();
        held(w.purge(&space, &receipt));
        assert_eq!(w.original(&Sha256Hash::of(b"Receipt")).unwrap(), b"Receipt");
        w.purge(&space, &scratch).unwrap();
        assert!(w.document(&space, &scratch).is_err());
    }

    #[test]
    fn what_is_about_no_document_keeps_none() {
        let (mut w, space, _, scratch) = locked_ahead(YEAR);
        w.arrives_ahead(&space, None, YEAR).unwrap();
        assert_eq!(w.held_back(&space).unwrap().unwrap().changes, 2);
        w.trash(&space, &scratch).unwrap();
        w.purge(&space, &scratch).unwrap();
    }

    #[test]
    fn a_document_taken_out_of_a_folder_later_is_what_that_is_about() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let space = w.found_space("Books").unwrap();
        let (filed, other) = (add(&mut w, &space, "Filed"), add(&mut w, &space, "Other"));
        let folder = w.make_folder(&space, "Temporary", Owner::Space, None).unwrap();
        w.file(&space, &filed, &folder).unwrap();
        let unfiled = FolderEvent::DocumentUnfiled { document: w.stream_of(&space, &filed).unwrap() };
        write_ahead(&mut w, &space, &folder, &unfiled, YEAR);
        w.start_sync(&space, &crate::test_relay(), None).unwrap();
        assert_eq!(w.document_held_back(&space, &filed).unwrap().unwrap().changes, 1);
        assert_eq!(w.document_held_back(&space, &other).unwrap(), None);
    }

    /// Who has to delete it today does not wait for a year: what is held back is shown, and confirmed as it is.
    #[test]
    fn who_was_shown_it_confirms_that_it_is_purged() {
        let (mut w, space, receipt, _) = locked_ahead(YEAR);
        w.trash(&space, &receipt).unwrap();
        let shown = held(w.purge(&space, &receipt));
        assert_eq!((shown.changes, shown.by.len(), shown.by[0].changes), (1, 1, 1));
        assert_eq!((shown.by[0].device.as_str(), shown.by[0].name.as_deref()), ("laptop", Some("Laptop")));
        assert!(shown.until > now_ms() + YEAR - DAY && shown.until == shown.by[0].until);
        let said = AppError::HeldBack(Box::new(shown.clone())).to_string();
        assert!(said.contains(&format!("Laptop: 1 until {}", aktujo_core::day_of(shown.until))), "{said}");

        held(w.purge_confirmed(&space, &receipt, ""));
        // Another change that nobody was shown.
        w.arrives_ahead(&space, Some(&receipt), YEAR).unwrap();
        let more = held(w.purge_confirmed(&space, &receipt, &shown.code));
        assert!(more.changes == 2 && more.code != shown.code);
        // The code of the space is of other changes too.
        w.arrives_ahead(&space, None, YEAR).unwrap();
        let all = w.held_back(&space).unwrap().unwrap();
        held(w.purge_confirmed(&space, &receipt, &all.code));
        assert!(w.document(&space, &receipt).is_ok());

        w.purge_confirmed(&space, &receipt, &more.code).unwrap();
        assert!(w.document(&space, &receipt).is_err());
        assert!(w.original(&Sha256Hash::of(b"Receipt")).is_err());
        let stream = w.streams.space_stream(&space).unwrap();
        let log = w.streams.log(&space, &stream).unwrap().shown;
        let purged =
            log.ordered().into_iter().filter_map(|(_, event)| event.payload().ok()).find_map(|event| match event {
                aktujo_core::SpaceEvent::Purged { despite, .. } => despite,
                _ => None,
            });
        assert_eq!(purged, Some(aktujo_core::Despite { changes: 2, until: more.until }), "the record says so");
        w.sync(&space).unwrap();
        assert_eq!(w.held_back(&space).unwrap().unwrap().changes, 1, "that of the space");
    }

    /// Confirming lifts nothing else: what is locked already stays.
    #[test]
    fn a_lock_that_holds_is_not_confirmed_away() {
        let (mut w, space, receipt, _) = locked_ahead(YEAR);
        w.trash(&space, &receipt).unwrap();
        let code = held(w.purge(&space, &receipt)).code;
        w.restore(&space, &receipt).unwrap();
        w.lock(&space, &receipt, "Audit", None).unwrap();
        assert!(matches!(w.purge_confirmed(&space, &receipt, &code), Err(AppError::NotAllowed(_))));
    }

    #[test]
    fn no_rule_puts_a_document_into_the_bin_meanwhile() {
        let (mut w, space, receipt, scratch) = locked_ahead(YEAR);
        let folder = w.make_folder(&space, "Temporary", Owner::Space, None).unwrap();
        let mut settings = w.folder(&space, &folder).unwrap().settings.clone();
        settings.retention =
            vec![RetentionRule { days: 1, from: Since::Field { key: "date".into() }, reason: "old".into() }];
        w.set_folder_settings(&space, &folder, settings).unwrap();
        for id in [&receipt, &scratch] {
            w.file(&space, id, &folder).unwrap();
            w.set_field(&space, id, "date", Value::Date("2021-05-05".into())).unwrap();
        }
        assert_eq!(w.due(&space).unwrap().len(), 2);
        assert_eq!(w.apply_rules(&space).unwrap().binned, [scratch]);
        assert!(!document(&w, &space, &receipt).trashed);
    }

    /// It is looked at when something is to be purged, not when the space was last folded.
    #[test]
    fn once_everything_is_shown_it_counts() {
        let (mut w, space, receipt, _) = locked_ahead(DAY + 3000);
        w.trash(&space, &receipt).unwrap();
        held(w.purge(&space, &receipt));
        std::thread::sleep(std::time::Duration::from_millis(3100));
        assert!(matches!(w.purge(&space, &receipt), Err(AppError::NotAllowed(_))), "the lock holds now");
        assert!(w.spaces().unwrap()[0].held_back.is_none());
    }

    /// Who is forgotten is out at once, with their name and every document but the one it is about.
    #[test]
    fn a_person_is_forgotten_but_for_what_is_held_back() {
        let (mut w, space, ..) = locked_ahead(YEAR);
        let mut bob = Workspace::in_memory("bob").unwrap();
        let permissions = [crate::Permission::Write];
        bob.join(&w.invite(&space, true, &permissions).unwrap(), Some("Bob")).unwrap();
        w.sync(&space).unwrap();
        bob.sync(&space).unwrap();
        let me = bob.me(&space).unwrap();
        let theirs = Owner::Person(me.clone());
        let (note, letter) = (add(&mut bob, &space, "Note"), add(&mut bob, &space, "Letter"));
        for id in [&note, &letter] {
            bob.set_owner(&space, id, theirs.clone()).unwrap();
        }
        bob.sync(&space).unwrap();
        w.sync(&space).unwrap();
        w.arrives_ahead(&space, Some(&note), YEAR).unwrap();

        // Who asks for it is shown what there is, before anything is done.
        let shown = held(w.remove_person(&space, &me, Leaving::Erase));
        assert_eq!(shown.changes, 1, "not that of the receipt, which stays");
        held(w.remove_person(&space, &me, Leaving::EraseConfirmed("wrong".into())));
        assert!(w.streams.roster(&space).unwrap().person(&me).is_some());

        // A server whose account was deleted cannot choose: it asks again.
        for _ in 0..2 {
            held(w.erase_person(&space, &me));
            assert!(w.streams.roster(&space).unwrap().person(&me).is_none());
            assert_eq!(document(&w, &space, &note).owner, theirs, "left as it was");
            assert!(w.document(&space, &letter).is_err());
            assert!(!w.whole(&space).unwrap().names.contains_key(&me));
        }
        // And somebody confirms it.
        held(w.erase_person_confirmed(&space, &me, "wrong"));
        // Nobody else is left in the space: what it holds back is shown, all of it.
        let code = w.erasure_held_back(&space, &me).unwrap().unwrap().code;
        w.erase_person_confirmed(&space, &me, &code).unwrap();
        assert!(w.document(&space, &note).is_err());
        assert_eq!(w.held_back(&space).unwrap().unwrap().changes, 1, "that of the receipt");
    }

    #[test]
    fn a_person_is_forgotten_when_it_was_confirmed() {
        let (mut server, space, _, bob) = crate::changes::tests::server();
        let file = NewFile { name: "Diary", media_type: "text/plain", bytes: b"Diary" };
        let mut as_bob = crate::changes::tests::acting(&mut server, &space, &bob);
        let diary = as_bob.add_document(&space, file).unwrap().document;
        as_bob.set_owner(&space, &diary, Owner::Person(bob.clone())).unwrap();
        drop(as_bob);
        server.arrives_ahead(&space, Some(&diary), YEAR).unwrap();
        let code = held(server.remove_person(&space, &bob, Leaving::Erase)).code;
        server.remove_person(&space, &bob, Leaving::EraseConfirmed(code)).unwrap();
        assert!(server.whole(&space).unwrap().documents.get(&diary).is_none());
    }

    #[test]
    fn what_nobody_else_sees_goes_to_the_space_meanwhile() {
        let (mut server, space, _, bob) = crate::changes::tests::server();
        let mut as_bob = crate::changes::tests::acting(&mut server, &space, &bob);
        let [diary, draft] = ["Diary", "Draft"].map(|name| {
            let file = NewFile { name, media_type: "text/plain", bytes: name.as_bytes() };
            let document = as_bob.add_document(&space, file).unwrap().document;
            as_bob.set_owner(&space, &document, Owner::Person(bob.clone())).unwrap();
            as_bob.set_audience(&space, &document, Audience::default()).unwrap();
            document
        });
        drop(as_bob);
        assert_eq!(server.seen_by_nobody_else(&space, &bob).unwrap().len(), 2);
        server.arrives_ahead(&space, Some(&diary), YEAR).unwrap();

        server.remove_person(&space, &bob, Leaving::ToSpace).unwrap();
        let documents = &server.whole(&space).unwrap().documents;
        assert_eq!(documents.get(&diary).unwrap().owner, Owner::Space);
        assert!(documents.get(&draft).is_none(), "purged as ever");
    }
}
