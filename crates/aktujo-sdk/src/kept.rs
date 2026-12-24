// SPDX-License-Identifier: MIT
//! What a workspace is kept in: on a device one database for everything (`kernoid_spaces::store::Store`), in a server
//! the store of the server for the spaces ([`Workspace::on_server`]) and beside it, in memory, what is made anew from
//! them – the search index above all.
//!
//! The workspace knows one type for both, so that every command, the API and the terminal interface stay the same.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{Mutex, MutexGuard},
};

use kernoid_crypt::{
    Domain,
    stream::{RosterRecord, StreamId, StreamKey},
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
}

/// The spaces in a server's store. The events read from it stay in memory: the state of a space is folded from all of
/// them after every change, and each stream would be a query. That holds since one process alone writes there.
struct Server {
    store: Box<dyn StreamBackend>,
    events: Mutex<BTreeMap<(SpaceId, StreamId), Events>>,
}

impl Server {
    fn events(&self) -> MutexGuard<'_, BTreeMap<(SpaceId, StreamId), Events>> {
        self.events.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl fmt::Debug for Kept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kept").field("server", &self.server.is_some()).finish_non_exhaustive()
    }
}

impl From<Store> for Kept {
    fn from(store: Store) -> Self {
        Kept { beside: store, server: None }
    }
}

impl Kept {
    /// The spaces in `store`, the rest in memory.
    pub(crate) fn on_server(store: Box<dyn StreamBackend>) -> Result<Self, StoreError> {
        let server = Server { store, events: Mutex::default() };
        Ok(Kept { beside: Store::in_memory()?, server: Some(server) })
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

    fn add_roster_record(&mut self, domain: Domain, record: &RosterRecord) -> Result<(), StoreError> {
        self.spaces_mut().add_roster_record(domain, record)
    }

    fn add_roster_records(
        &mut self,
        domain: Domain,
        space: &SpaceId,
        records: &[RosterRecord],
        due: bool,
    ) -> Result<(), StoreError> {
        self.spaces_mut().add_roster_records(domain, space, records, due)
    }

    fn stream_spaces(&self) -> Result<Vec<SpaceId>, StoreError> {
        self.spaces().stream_spaces()
    }

    fn add_stream(&self, space: &SpaceId, stream: &StreamId, inbox: bool) -> Result<bool, StoreError> {
        self.spaces().add_stream(space, stream, inbox)
    }

    fn streams(&self, space: &SpaceId) -> Result<Vec<StreamState>, StoreError> {
        self.spaces().streams(space)
    }

    fn stream(&self, space: &SpaceId, stream: &StreamId) -> Result<Option<StreamState>, StoreError> {
        self.spaces().stream(space, stream)
    }

    fn set_position(&self, space: &SpaceId, stream: &StreamId, position: i64) -> Result<(), StoreError> {
        self.spaces().set_position(space, stream, position)
    }

    fn set_due(&self, space: &SpaceId, stream: &StreamId, due: bool) -> Result<(), StoreError> {
        self.spaces().set_due(space, stream, due)
    }

    fn set_purging(&self, space: &SpaceId, stream: &StreamId, purging: bool) -> Result<(), StoreError> {
        self.spaces().set_purging(space, stream, purging)
    }

    fn remove_stream_space(&mut self, space: &SpaceId) -> Result<(), StoreError> {
        if let Some(server) = &self.server {
            server.events().retain(|(of, _), _| of != space);
        }
        self.spaces_mut().remove_stream_space(space)
    }

    fn remove_stream(&mut self, space: &SpaceId, stream: &StreamId) -> Result<(), StoreError> {
        if let Some(server) = &self.server {
            server.events().remove(&(space.clone(), stream.clone()));
        }
        self.spaces_mut().remove_stream(space, stream)
    }

    fn put_stream_key(
        &self,
        space: &SpaceId,
        stream: &StreamId,
        generation: u32,
        key: &StreamKey,
    ) -> Result<(), StoreError> {
        self.spaces().put_stream_key(space, stream, generation, key)
    }

    fn stream_keys(&self, space: &SpaceId, stream: &StreamId) -> Result<BTreeMap<u32, StreamKey>, StoreError> {
        self.spaces().stream_keys(space, stream)
    }

    fn add_parent(&self, space: &SpaceId, stream: &StreamId, parent: &Parent) -> Result<(), StoreError> {
        self.spaces().add_parent(space, stream, parent)
    }

    fn remove_parent(&self, space: &SpaceId, stream: &StreamId, parent: &Parent) -> Result<(), StoreError> {
        self.spaces().remove_parent(space, stream, parent)
    }

    fn parents(&self, space: &SpaceId, stream: &StreamId) -> Result<Vec<Parent>, StoreError> {
        self.spaces().parents(space, stream)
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
        self.spaces().put_stream_record(space, stream, position, canonical)
    }

    fn stream_records(&self, space: &SpaceId, stream: &StreamId) -> Result<Vec<(i64, Vec<u8>)>, StoreError> {
        self.spaces().stream_records(space, stream)
    }

    fn last_stream_record(&self, space: &SpaceId, stream: &StreamId) -> Result<Option<(i64, Vec<u8>)>, StoreError> {
        self.spaces().last_stream_record(space, stream)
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
        let Some(server) = &self.server else { return self.beside.add_stream_event(space, stream, hash, canonical) };
        let mut held = server.events();
        let new = server.store.add_stream_event(space, stream, hash, canonical)?;
        if new && let Some(events) = held.get_mut(&(space.clone(), stream.clone())) {
            events.push(canonical.to_vec());
        }
        Ok(new)
    }

    fn has_stream(&self, space: &SpaceId, stream: &StreamId) -> Result<bool, StoreError> {
        self.spaces().has_stream(space, stream)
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
