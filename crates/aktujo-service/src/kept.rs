// SPDX-License-Identifier: MIT
//! What a workspace is kept in: on a device one database for everything (`kernoid_spaces::store::Store`), in a server
//! the store of the server for the spaces ([`Workspace::on_server`]) and beside it, in memory, what is made anew from
//! them – the search index above all.
//!
//! The workspace knows one type for both, so that every command, the API and the terminal interface stay the same.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{Mutex, MutexGuard},
};

use kernoid_crypt::{
    Domain,
    stream::{Roster, RosterRecord, StreamId, StreamKey},
};
use kernoid_spaces::store::{
    Backend, Store, StoreError,
    streams::{Outgoing, Parent, StreamBackend, StreamState},
};

use crate::SpaceId;

/// The events of a stream as they are stored.
type Events = Vec<Vec<u8>>;

/// The store of a workspace.
pub(crate) struct Kept {
    /// The settings of the workspace, its search index and its own tables – and the spaces, unless they are elsewhere.
    beside: Store,
    /// The spaces, if a server keeps them.
    server: Option<Server>,
    /// What was written since the state of each space was folded.
    changes: Mutex<BTreeMap<SpaceId, Changes>>,
}

/// What was written to a space since its state was folded. Everything written goes through [`Kept`], whether a command
/// wrote it or a synchronisation brought it.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    /// More than some streams: the roster, or a stream that went.
    pub(crate) all: bool,
    /// The streams with new events or another parent, and new streams.
    pub(crate) streams: BTreeSet<StreamId>,
}

/// The spaces in a server's store. What is read from it stays in memory: the state of a space is folded from it,
/// all of it at times, and each stream would be several queries. That holds since one process alone writes there.
struct Server {
    store: Box<dyn StreamBackend>,
    events: Mutex<BTreeMap<(SpaceId, StreamId), Events>>,
    held: Mutex<BTreeMap<SpaceId, Held>>,
}

/// What was read of a space beside its events. A write takes out what it changes, whether it succeeds or not.
#[derive(Default)]
struct Held {
    /// The roster, every record checked once.
    roster: Option<(Domain, Roster)>,
    streams: Option<BTreeMap<StreamId, StreamState>>,
    parents: BTreeMap<StreamId, Vec<Parent>>,
    /// The keys and the last record of a stream, which a synchronisation asks for of every stream.
    keys: BTreeMap<StreamId, BTreeMap<u32, StreamKey>>,
    last: BTreeMap<StreamId, Option<(i64, Vec<u8>)>>,
}

impl Held {
    /// After records were written: the roster with them, each checked as it is applied, so that not all those before are
    /// read and checked again. If one does not follow what is held, none is held.
    fn follow(&mut self, written: &[RosterRecord]) {
        let Some((domain, mut roster)) = self.roster.take() else { return };
        if written.iter().all(|record| roster.apply(record.clone()).is_ok()) {
            self.roster = Some((domain, roster));
        }
    }
}

impl Server {
    fn events(&self) -> MutexGuard<'_, BTreeMap<(SpaceId, StreamId), Events>> {
        self.events.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn held<T>(&self, space: &SpaceId, with: impl FnOnce(&mut Held) -> T) -> T {
        let mut held = self.held.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        with(held.entry(space.clone()).or_default())
    }

    /// Forgets all that is held of a space. A record that was not taken may mean that another process wrote here,
    /// although only one is to ([`Server`]): then its events are not held either, nor what it did to the streams.
    fn forget(&self, space: &SpaceId) {
        self.events().retain(|(of, _), _| of != space);
        self.held(space, |held| *held = Held::default());
    }

    /// The streams of a space, read if they are not held.
    fn streams<T>(
        &self,
        space: &SpaceId,
        with: impl FnOnce(&BTreeMap<StreamId, StreamState>) -> T,
    ) -> Result<T, StoreError> {
        self.held(space, |held| {
            if held.streams.is_none() {
                let read = self.store.streams(space)?;
                held.streams = Some(read.into_iter().map(|state| (state.stream.clone(), state)).collect());
            }
            Ok(with(held.streams.as_ref().expect("read just now")))
        })
    }

    /// After a write to one stream: the same change to what is held – or, if the write failed, nothing is held.
    fn changed(
        &self,
        space: &SpaceId,
        stream: &StreamId,
        written: Result<(), StoreError>,
        change: impl FnOnce(&mut StreamState),
    ) -> Result<(), StoreError> {
        self.held(space, |held| match (&written, &mut held.streams) {
            (Ok(()), Some(streams)) => {
                if let Some(state) = streams.get_mut(stream) {
                    change(state);
                }
            }
            _ => held.streams = None,
        });
        written
    }
}

impl fmt::Debug for Kept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kept").field("server", &self.server.is_some()).finish_non_exhaustive()
    }
}

impl From<Store> for Kept {
    fn from(store: Store) -> Self {
        Kept { beside: store, server: None, changes: Mutex::default() }
    }
}

impl Kept {
    /// The spaces in `store`, the rest in memory.
    pub(crate) fn on_server(store: Box<dyn StreamBackend>) -> Result<Self, StoreError> {
        let server = Server { store, events: Mutex::default(), held: Mutex::default() };
        Ok(Kept { beside: Store::in_memory()?, server: Some(server), changes: Mutex::default() })
    }

    /// The database with the tables of aktujo's own.
    pub(crate) fn connection(&self) -> &kernoid_spaces::store::rusqlite::Connection {
        self.beside.connection()
    }

    /// A setting of a space, or of the device.
    pub(crate) fn setting(&self, space: Option<&SpaceId>, key: &str) -> Result<Option<String>, StoreError> {
        Backend::setting(&self.beside, space, key)
    }

    /// Sets a setting of a space, or of the device.
    pub(crate) fn set_setting(&self, space: Option<&SpaceId>, key: &str, value: &str) -> Result<(), StoreError> {
        Backend::set_setting(&self.beside, space, key, value)
    }

    fn changes(&self) -> MutexGuard<'_, BTreeMap<SpaceId, Changes>> {
        self.changes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// What was written to a space since this was last asked.
    pub(crate) fn take_changes(&self, space: &SpaceId) -> Changes {
        self.changes().remove(space).unwrap_or_default()
    }

    /// Whether something was written to a space since then.
    pub(crate) fn has_changes(&self, space: &SpaceId) -> bool {
        self.changes().contains_key(space)
    }

    /// Notes that all of a space is to be folded again.
    pub(crate) fn note_all(&self, space: &SpaceId) {
        self.changes().entry(space.clone()).or_default().all = true;
    }

    fn note(&self, space: &SpaceId, stream: &StreamId) {
        self.changes().entry(space.clone()).or_default().streams.insert(stream.clone());
    }

    fn spaces(&self) -> &dyn StreamBackend {
        match &self.server {
            Some(server) => &*server.store,
            None => &self.beside,
        }
    }

    fn spaces_mut(&mut self) -> &mut dyn StreamBackend {
        match &mut self.server {
            Some(server) => &mut *server.store,
            None => &mut self.beside,
        }
    }
}

// Every method is passed on, also those with a default: a store may do better.
impl StreamBackend for Kept {
    fn space_state(&self, space: &SpaceId) -> Result<Option<String>, StoreError> {
        self.spaces().space_state(space)
    }

    fn set_space_state(&self, space: &SpaceId, state: &str) -> Result<(), StoreError> {
        self.spaces().set_space_state(space, state)
    }

    fn spaces_with_state(&self) -> Result<Vec<SpaceId>, StoreError> {
        self.spaces().spaces_with_state()
    }

    fn roster_records(&self, space: &SpaceId) -> Result<Vec<RosterRecord>, StoreError> {
        self.spaces().roster_records(space)
    }

    fn roster(&self, domain: Domain, space: &SpaceId) -> Result<Roster, StoreError> {
        let Some(server) = &self.server else { return self.beside.roster(domain, space) };
        server.held(space, |held| {
            if let Some((of, roster)) = &held.roster
                && *of == domain
            {
                return Ok(roster.clone());
            }
            let roster = server.store.roster(domain, space)?;
            held.roster = Some((domain, roster.clone()));
            Ok(roster)
        })
    }

    fn add_roster_record(&mut self, domain: Domain, record: &RosterRecord) -> Result<(), StoreError> {
        self.note_all(&record.space);
        let added = self.spaces_mut().add_roster_record(domain, record);
        if let Some(server) = &self.server {
            match &added {
                Ok(()) => server.held(&record.space, |held| held.follow(std::slice::from_ref(record))),
                Err(_) => server.forget(&record.space),
            }
        }
        added
    }

    fn add_roster_records(
        &mut self,
        domain: Domain,
        space: &SpaceId,
        records: &[RosterRecord],
        due: bool,
    ) -> Result<(), StoreError> {
        let added = self.spaces_mut().add_roster_records(domain, space, records, due);
        // A synchronisation writes none if there is nothing new: then nothing is folded again.
        if due || !records.is_empty() || added.is_err() {
            self.note_all(space);
        }
        if let Some(server) = &self.server {
            match &added {
                Ok(()) => server.held(space, |held| {
                    held.follow(records);
                    if due {
                        held.streams = None;
                    }
                }),
                Err(_) => server.forget(space),
            }
        }
        added
    }

    fn stream_spaces(&self) -> Result<Vec<SpaceId>, StoreError> {
        self.spaces().stream_spaces()
    }

    fn add_stream(&self, space: &SpaceId, stream: &StreamId, inbox: bool) -> Result<bool, StoreError> {
        let added = self.spaces().add_stream(space, stream, inbox);
        // Every synchronisation adds the space stream and the person's, which are there.
        if !matches!(added, Ok(false)) {
            self.note(space, stream);
            if let Some(server) = &self.server {
                server.held(space, |held| held.streams = None);
            }
        }
        added
    }

    fn streams(&self, space: &SpaceId) -> Result<Vec<StreamState>, StoreError> {
        let Some(server) = &self.server else { return self.beside.streams(space) };
        server.streams(space, |streams| streams.values().cloned().collect())
    }

    fn stream(&self, space: &SpaceId, stream: &StreamId) -> Result<Option<StreamState>, StoreError> {
        let Some(server) = &self.server else { return self.beside.stream(space, stream) };
        server.streams(space, |streams| streams.get(stream).cloned())
    }

    fn set_position(&self, space: &SpaceId, stream: &StreamId, position: i64) -> Result<(), StoreError> {
        let written = self.spaces().set_position(space, stream, position);
        let Some(server) = &self.server else { return written };
        server.changed(space, stream, written, |state| state.position = state.position.max(position))
    }

    fn set_due(&self, space: &SpaceId, stream: &StreamId, due: bool) -> Result<(), StoreError> {
        let written = self.spaces().set_due(space, stream, due);
        let Some(server) = &self.server else { return written };
        server.changed(space, stream, written, |state| state.due = due)
    }

    fn set_purging(&self, space: &SpaceId, stream: &StreamId, purging: bool) -> Result<(), StoreError> {
        self.note_all(space);
        let written = self.spaces().set_purging(space, stream, purging);
        let Some(server) = &self.server else { return written };
        server.changed(space, stream, written, |state| state.purging = purging)
    }

    fn remove_stream_space(&mut self, space: &SpaceId) -> Result<(), StoreError> {
        self.note_all(space);
        if let Some(server) = &self.server {
            server.events().retain(|(of, _), _| of != space);
        }
        let removed = self.spaces_mut().remove_stream_space(space);
        if let Some(server) = &self.server {
            server.held(space, |held| *held = Held::default());
        }
        removed
    }

    fn remove_stream(&mut self, space: &SpaceId, stream: &StreamId) -> Result<(), StoreError> {
        self.note_all(space);
        if let Some(server) = &self.server {
            server.events().remove(&(space.clone(), stream.clone()));
        }
        let removed = self.spaces_mut().remove_stream(space, stream);
        if let Some(server) = &self.server {
            server.held(space, |held| {
                held.streams = None;
                held.parents.remove(stream);
                held.keys.remove(stream);
                held.last.remove(stream);
            });
        }
        removed
    }

    fn put_stream_key(
        &self,
        space: &SpaceId,
        stream: &StreamId,
        generation: u32,
        key: &StreamKey,
    ) -> Result<(), StoreError> {
        let written = self.spaces().put_stream_key(space, stream, generation, key);
        if let Some(server) = &self.server {
            server.held(space, |held| held.keys.remove(stream));
        }
        written
    }

    fn stream_keys(&self, space: &SpaceId, stream: &StreamId) -> Result<BTreeMap<u32, StreamKey>, StoreError> {
        let Some(server) = &self.server else { return self.beside.stream_keys(space, stream) };
        server.held(space, |held| {
            if let Some(keys) = held.keys.get(stream) {
                return Ok(keys.clone());
            }
            let keys = server.store.stream_keys(space, stream)?;
            held.keys.insert(stream.clone(), keys.clone());
            Ok(keys)
        })
    }

    fn add_parent(&self, space: &SpaceId, stream: &StreamId, parent: &Parent) -> Result<(), StoreError> {
        self.note(space, stream);
        let written = self.spaces().add_parent(space, stream, parent);
        if let Some(server) = &self.server {
            server.held(space, |held| held.parents.remove(stream));
        }
        written
    }

    fn remove_parent(&self, space: &SpaceId, stream: &StreamId, parent: &Parent) -> Result<(), StoreError> {
        let written = self.spaces().remove_parent(space, stream, parent);
        if let Some(server) = &self.server {
            server.held(space, |held| held.parents.remove(stream));
        }
        written
    }

    fn parents(&self, space: &SpaceId, stream: &StreamId) -> Result<Vec<Parent>, StoreError> {
        let Some(server) = &self.server else { return self.beside.parents(space, stream) };
        server.held(space, |held| {
            if let Some(parents) = held.parents.get(stream) {
                return Ok(parents.clone());
            }
            let parents = server.store.parents(space, stream)?;
            held.parents.insert(stream.clone(), parents.clone());
            Ok(parents)
        })
    }

    fn children(&self, space: &SpaceId, parent: &Parent) -> Result<Vec<StreamId>, StoreError> {
        self.spaces().children(space, parent)
    }

    fn put_stream_record(
        &self,
        space: &SpaceId,
        stream: &StreamId,
        position: i64,
        canonical: &[u8],
    ) -> Result<(), StoreError> {
        let written = self.spaces().put_stream_record(space, stream, position, canonical);
        if let Some(server) = &self.server {
            server.held(space, |held| held.last.remove(stream));
        }
        written
    }

    fn stream_records(&self, space: &SpaceId, stream: &StreamId) -> Result<Vec<(i64, Vec<u8>)>, StoreError> {
        self.spaces().stream_records(space, stream)
    }

    fn last_stream_record(&self, space: &SpaceId, stream: &StreamId) -> Result<Option<(i64, Vec<u8>)>, StoreError> {
        let Some(server) = &self.server else { return self.beside.last_stream_record(space, stream) };
        server.held(space, |held| {
            if let Some(last) = held.last.get(stream) {
                return Ok(last.clone());
            }
            let last = server.store.last_stream_record(space, stream)?;
            held.last.insert(stream.clone(), last.clone());
            Ok(last)
        })
    }

    fn stream_events(&self, space: &SpaceId, stream: &StreamId) -> Result<Vec<Vec<u8>>, StoreError> {
        let Some(server) = &self.server else { return self.beside.stream_events(space, stream) };
        let at = (space.clone(), stream.clone());
        let mut held = server.events();
        if let Some(events) = held.get(&at) {
            return Ok(events.clone());
        }
        let events = server.store.stream_events(space, stream)?;
        held.insert(at, events.clone());
        Ok(events)
    }

    fn add_stream_event(
        &self,
        space: &SpaceId,
        stream: &StreamId,
        hash: &str,
        canonical: &[u8],
    ) -> Result<bool, StoreError> {
        self.note(space, stream);
        let Some(server) = &self.server else { return self.beside.add_stream_event(space, stream, hash, canonical) };
        let mut held = server.events();
        let new = server.store.add_stream_event(space, stream, hash, canonical)?;
        if new && let Some(events) = held.get_mut(&(space.clone(), stream.clone())) {
            events.push(canonical.to_vec());
        }
        Ok(new)
    }

    fn has_stream(&self, space: &SpaceId, stream: &StreamId) -> Result<bool, StoreError> {
        let Some(server) = &self.server else { return self.beside.has_stream(space, stream) };
        server.streams(space, |streams| streams.contains_key(stream))
    }

    fn enqueue(&self, space: &SpaceId, stream: &StreamId, kind: &str, payload: &[u8]) -> Result<i64, StoreError> {
        self.spaces().enqueue(space, stream, kind, payload)
    }

    fn outbox(&self, space: &SpaceId) -> Result<Vec<Outgoing>, StoreError> {
        self.spaces().outbox(space)
    }

    fn set_outgoing_record(&self, space: &SpaceId, seq: i64, record: Option<&[u8]>) -> Result<(), StoreError> {
        self.spaces().set_outgoing_record(space, seq, record)
    }

    fn dequeue(&self, space: &SpaceId, seq: i64) -> Result<(), StoreError> {
        self.spaces().dequeue(space, seq)
    }

    fn persist(&mut self) -> Result<(), StoreError> {
        self.spaces_mut().persist()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is held in memory says the same as the store after every write.
    #[test]
    fn a_server_holds_what_its_store_says() {
        let space = SpaceId::generate(1);
        let [one, two, unknown] = [(); 3].map(|()| StreamId::generate());
        let mut kept = Kept::on_server(Box::new(Store::in_memory().unwrap())).unwrap();
        let same = |kept: &Kept| {
            let store = &kept.server.as_ref().unwrap().store;
            let mut said = store.streams(&space).unwrap();
            said.sort_by(|a, b| a.stream.cmp(&b.stream));
            assert_eq!(kept.streams(&space).unwrap(), said);
            for stream in [&one, &two, &unknown] {
                assert_eq!(kept.stream(&space, stream).unwrap(), store.stream(&space, stream).unwrap());
                assert_eq!(kept.has_stream(&space, stream).unwrap(), store.has_stream(&space, stream).unwrap());
                assert_eq!(kept.parents(&space, stream).unwrap(), store.parents(&space, stream).unwrap());
                let keys =
                    |keys: BTreeMap<u32, StreamKey>| keys.into_iter().map(|(n, key)| (n, key.0)).collect::<Vec<_>>();
                assert_eq!(
                    keys(kept.stream_keys(&space, stream).unwrap()),
                    keys(store.stream_keys(&space, stream).unwrap())
                );
                let last = kept.last_stream_record(&space, stream).unwrap();
                assert_eq!(last, store.last_stream_record(&space, stream).unwrap());
            }
        };
        same(&kept);
        assert!(kept.add_stream(&space, &one, false).unwrap());
        same(&kept);
        assert!(!kept.add_stream(&space, &one, false).unwrap());
        assert!(kept.add_stream(&space, &two, true).unwrap());
        same(&kept);
        kept.set_position(&space, &one, 7).unwrap();
        same(&kept);
        kept.set_position(&space, &one, 3).unwrap();
        assert_eq!(kept.stream(&space, &one).unwrap().unwrap().position, 7);
        kept.set_due(&space, &one, true).unwrap();
        kept.set_purging(&space, &two, true).unwrap();
        kept.set_due(&space, &unknown, true).unwrap();
        same(&kept);
        let parent = Parent::Stream(two.clone());
        kept.add_parent(&space, &one, &parent).unwrap();
        same(&kept);
        assert_eq!(kept.parents(&space, &one).unwrap(), std::slice::from_ref(&parent));
        kept.remove_parent(&space, &one, &parent).unwrap();
        same(&kept);
        for generation in 0..2 {
            kept.put_stream_key(&space, &one, generation, &StreamKey::generate()).unwrap();
            same(&kept);
        }
        for (position, record) in [(1, b"one"), (3, b"two"), (2, b"new")] {
            kept.put_stream_record(&space, &one, position, record).unwrap();
            same(&kept);
        }
        kept.add_parent(&space, &one, &parent).unwrap();
        kept.remove_stream(&space, &one).unwrap();
        same(&kept);
        kept.remove_stream_space(&space).unwrap();
        same(&kept);
        assert!(kept.streams(&space).unwrap().is_empty());
    }

    /// The roster held is, after every write, the one all records give when they are read again.
    #[test]
    fn the_roster_held_follows_what_is_written() {
        let (mut w, space, _, bob) = crate::changes::tests::server();
        let domain = crate::CRYPT_DOMAIN;
        let same = |w: &crate::Workspace| {
            let kept = w.streams.store();
            let read = kept.server.as_ref().unwrap().store.roster(domain, &space).unwrap();
            assert_eq!(format!("{:?}", kept.roster(domain, &space).unwrap()), format!("{read:?}"));
            read
        };
        let held =
            |w: &crate::Workspace| w.streams.store().server.as_ref().unwrap().held(&space, |h| h.roster.is_some());
        let before = same(&w).records().len();
        w.add_person(&space, "Cleo", aktujo_core::USER).unwrap();
        assert!(held(&w));
        assert_eq!(same(&w).records().len(), before + 1);
        w.streams.store_mut().add_roster_records(domain, &space, &[], false).unwrap();
        assert!(held(&w), "nothing was written");
        w.remove_person(&space, &bob, crate::Leaving::ToSpace).unwrap();
        let read = same(&w);
        assert!(read.person(&bob).is_none());

        // The store refuses a record that does not follow: nothing is held, and it is read anew.
        let old = read.records().last().unwrap().clone();
        assert!(w.streams.store_mut().add_roster_record(domain, &old).is_err());
        assert!(!held(&w));
        same(&w);
    }
}
