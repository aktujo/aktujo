// SPDX-License-Identifier: MIT
//! What a space holds back: events a device with a wrong clock dated too far ahead. At a relay kernoid keeps them and
//! shows them once their time has come (`kernoid_spaces::streams::StreamLog`). Until then they count for nothing here
//! – a lock among them does not hold, a new owner is not the owner –, and nobody sees that they are there.
//!
//! So nothing is done meanwhile that cannot be undone: nothing in the space is purged, and no rule puts a document into
//! the bin. Everything else goes on, and [`crate::SpaceInfo::held_back`] says what is missing.

use std::collections::{BTreeMap, BTreeSet};

use kernoid_core::log::{DeviceId, Log};

use crate::{AppError, SpaceId, Workspace, access::Access};

/// What is in a space and not shown yet, as it is dated too far ahead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBack {
    /// How many changes.
    pub changes: usize,
    /// When all of them are shown at the latest, in milliseconds since 1970: the time of the last.
    pub until: u64,
    /// Whose devices dated them, by name – that of the person, or else of the device –, as far as they have one.
    pub by: BTreeSet<String>,
}

/// What one stream holds back: for each device how many events, and the time of the last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Held(BTreeMap<DeviceId, (usize, u64)>);

impl Held {
    /// Of the events held back in a stream; none if there are none.
    pub(crate) fn of(held_back: &Log) -> Option<Held> {
        let mut held = Held::default();
        for (_, event) in held_back.ordered() {
            let (changes, until) = held.0.entry(event.time.device.clone()).or_default();
            *changes += 1;
            *until = event.time.wall_ms.max(*until);
        }
        (!held.0.is_empty()).then_some(held)
    }
}

impl Workspace {
    /// What a space holds back, in all its streams this device can open – whoever asks: it concerns everybody that
    /// nothing is purged.
    pub(crate) fn held_back(&self, space: &SpaceId) -> Result<Option<HeldBack>, AppError> {
        let view = self.whole(space)?;
        if view.parts.held.is_empty() {
            return Ok(None);
        }
        let roster = self.streams.roster(space)?;
        let name = |access: &Access, device: &DeviceId| {
            let person = access.person_of(device)?;
            let given = || roster.person(person).and_then(|person| person.name.clone());
            let called = || roster.devices_of(person).find(|known| known.device == *device)?.name.clone();
            view.names.get(person).cloned().or_else(given).or_else(called)
        };
        let mut all = HeldBack { changes: 0, until: 0, by: BTreeSet::new() };
        for (device, (changes, until)) in view.parts.held.values().flat_map(|held| &held.0) {
            all.changes += changes;
            all.until = all.until.max(*until);
            all.by.extend(name(&view.access, device));
        }
        Ok(Some(all))
    }

    /// Refuses what cannot be undone while the space holds something back. Folds all of it again first: what was held
    /// back is shown once its time has come, without anything new arriving.
    pub(crate) fn nothing_held_back(&mut self, space: &SpaceId) -> Result<(), AppError> {
        self.whole(space)?;
        self.streams.store().note_all(space);
        self.refresh(space)?;
        self.held_back(space)?.map_or(Ok(()), |held| Err(AppError::HeldBack(held)))
    }
}

#[cfg(any(test, feature = "testing"))]
impl Workspace {
    /// For tests: puts a change into a space as if it had arrived from a device whose clock is `ahead` milliseconds
    /// ahead. It gives the space another name.
    #[doc(hidden)]
    pub fn arrives_ahead(&mut self, space: &SpaceId, ahead: u64) -> Result<(), AppError> {
        use kernoid_spaces::store::streams::StreamBackend as _;

        let stream = self.streams.space_stream(space)?;
        let (seq, prev) = self.streams.chain_head(space, &stream)?;
        let time = kernoid_core::log::Hlc {
            wall_ms: kernoid_spaces::now_ms() + ahead,
            counter: 0,
            device: self.streams.device_name().clone(),
        };
        let named = aktujo_core::SpaceEvent::SpaceNamed { name: "Later".into() };
        let event = kernoid_core::log::Event::new(time, seq, prev, &named).expect("a valid event");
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

    #[test]
    fn nothing_is_purged_while_a_lock_is_held_back() {
        let (mut w, space, receipt, scratch) = locked_ahead(YEAR);
        assert!(!document(&w, &space, &receipt).is_locked(), "it does not count yet");
        for id in [&receipt, &scratch] {
            w.trash(&space, id).unwrap();
            let refused = w.purge(&space, id);
            assert!(matches!(refused, Err(AppError::HeldBack(_))), "{refused:?}");
            w.restore(&space, id).unwrap();
        }
        assert_eq!(w.original(&Sha256Hash::of(b"Receipt")).unwrap(), b"Receipt");
    }

    #[test]
    fn what_is_held_back_is_told() {
        let (w, space, ..) = locked_ahead(YEAR);
        let held = w.spaces().unwrap()[0].held_back.clone().unwrap();
        assert_eq!((held.changes, held.by), (1, ["Laptop".to_owned()].into()));
        assert!(held.until > now_ms() + YEAR - DAY && held.until <= now_ms() + YEAR);
        let refused = AppError::HeldBack(w.held_back(&space).unwrap().unwrap()).to_string();
        assert!(refused.contains(&aktujo_core::day_of(held.until)), "{refused}");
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
        assert!(w.apply_rules(&space).unwrap().binned.is_empty());
        assert!(!document(&w, &space, &receipt).trashed);
    }

    /// It is looked at when something is to be purged, not when the space was last folded.
    #[test]
    fn once_everything_is_shown_it_goes_on() {
        let (mut w, space, receipt, scratch) = locked_ahead(DAY + 3000);
        w.trash(&space, &scratch).unwrap();
        w.trash(&space, &receipt).unwrap();
        assert!(matches!(w.purge(&space, &scratch), Err(AppError::HeldBack(_))));
        std::thread::sleep(std::time::Duration::from_millis(3100));
        assert!(matches!(w.purge(&space, &receipt), Err(AppError::NotAllowed(_))), "the lock holds now");
        assert!(w.spaces().unwrap()[0].held_back.is_none());
        w.purge(&space, &scratch).unwrap();
    }

    /// Who is removed gets nothing from then on, whatever is held back; what they leave waits.
    #[test]
    fn a_person_is_removed_and_what_they_leave_is_kept() {
        let (mut w, space, ..) = locked_ahead(YEAR);
        let mut bob = Workspace::in_memory("bob").unwrap();
        let permissions = [crate::Permission::Write];
        bob.join(&w.invite(&space, true, &permissions).unwrap(), Some("Bob")).unwrap();
        w.sync(&space).unwrap();
        bob.sync(&space).unwrap();
        let me = bob.me(&space).unwrap();
        let note = add(&mut bob, &space, "Note");
        bob.set_owner(&space, &note, Owner::Person(me.clone())).unwrap();
        bob.sync(&space).unwrap();
        w.sync(&space).unwrap();
        let theirs = Owner::Person(me.clone());
        assert_eq!(document(&w, &space, &note).owner, theirs);

        // Who asks for it to be purged is told that it is not, before anything is done.
        let refused = w.remove_person(&space, &me, Leaving::Erase);
        assert!(matches!(refused, Err(AppError::HeldBack(_))), "{refused:?}");
        assert!(w.streams.roster(&space).unwrap().person(&me).is_some());

        // A server whose account was deleted cannot choose: the person is out, and it asks again.
        for _ in 0..2 {
            assert!(matches!(w.erase_person(&space, &me), Err(AppError::HeldBack(_))));
            assert!(w.streams.roster(&space).unwrap().person(&me).is_none());
            assert_eq!(document(&w, &space, &note).owner, theirs, "left as it was");
            assert!(!w.whole(&space).unwrap().names.contains_key(&me), "but for the name");
        }
    }

    #[test]
    fn what_nobody_else_sees_goes_to_the_space_meanwhile() {
        let (mut server, space, _, bob) = crate::changes::tests::server();
        let file = NewFile { name: "Diary", media_type: "text/plain", bytes: b"Diary" };
        let mut as_bob = crate::changes::tests::acting(&mut server, &space, &bob);
        let diary = as_bob.add_document(&space, file).unwrap();
        as_bob.set_owner(&space, &diary.document, Owner::Person(bob.clone())).unwrap();
        as_bob.set_audience(&space, &diary.document, Audience::default()).unwrap();
        drop(as_bob);
        assert!(server.seen_by_nobody_else(&space, &bob).unwrap().contains(&diary.document));
        server.arrives_ahead(&space, YEAR).unwrap();
        assert_eq!(server.held_back(&space).unwrap().unwrap().changes, 1);

        server.remove_person(&space, &bob, Leaving::ToSpace).unwrap();
        assert_eq!(server.whole(&space).unwrap().documents.get(&diary.document).unwrap().owner, Owner::Space);
    }
}
