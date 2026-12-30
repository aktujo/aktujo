// SPDX-License-Identifier: MIT
//! Synchronising in the background (`docs/rfc/0004-archive-0.1.md`, decision 12): every space that is synchronised,
//! at a regular interval and whenever an interface asks – after a change, for example. What arrives is read by the
//! [`Worker`], if there is one; it also fetches the texts the search index of a server lacks. How it went is kept per space ([`crate::SpaceInfo::synced`]). After each round, the
//! rules of every space are applied ([`Workspace::apply_all_rules`]): what is due is locked or put into the bin.
//!
//! Nobody waits for the relay meanwhile: it is asked while the workspace is free, which is held only to take in what
//! came, by steps, and to send what waits (`courier`). OPEN: for each new stream the relay is asked once while the
//! workspace is held, and for everything while something waits to be sent.
//!
//! What a command writes goes to the relay with it, so after a change ([`Syncer::written`]) only the spaces are
//! synchronised where something could not be sent. What others wrote comes at the regular interval.

use std::{
    sync::{Arc, Mutex, MutexGuard, mpsc},
    thread,
    time::{Duration, Instant},
};

use crate::{SpaceId, Worker, Workspace, background::Threads, courier::synchronise};

/// What a round synchronises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Round {
    /// The spaces where something waits.
    Waiting,
    All,
}

/// Synchronising on a thread of its own: at once, then every `every` and whenever it is woken. It stops when told
/// to or dropped, after the synchronisation it is in. Dropped where a runtime of tokio runs, that is not waited for.
#[derive(Debug)]
pub struct Syncer(Threads<Round>);

impl Syncer {
    /// Starts synchronising `workspace`; `worker` is woken when something arrived.
    pub fn start(workspace: Arc<Mutex<Workspace>>, worker: Option<Arc<Worker>>, every: Duration) -> Self {
        let (wake, woken) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("aktujo-sync".into())
            .spawn(move || {
                let mut round = Round::All;
                let mut next = Instant::now();
                loop {
                    if round == Round::All {
                        next = Instant::now() + every;
                    }
                    if synchronise_all(&workspace, round)
                        && let Some(worker) = &worker
                    {
                        worker.wake();
                    }
                    round = match woken.recv_timeout(next.saturating_duration_since(Instant::now())) {
                        Ok(round) => woken.try_iter().fold(round, Ord::max),
                        Err(mpsc::RecvTimeoutError::Timeout) => Round::All,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    };
                }
            })
            .expect("a thread starts");
        Syncer(Threads::new(wake, vec![thread]))
    }

    /// Synchronises every space now: something is new at the relay, or may be.
    pub fn wake(&self) {
        self.0.wake(Round::All);
    }

    /// After a change here: synchronises the spaces where something waits for the relay, and applies the rules. This
    /// costs next to nothing if all was sent, however many documents there are.
    pub fn written(&self) {
        self.0.wake(Round::Waiting);
    }

    /// Ends it, and waits until the synchronisation it is in is over.
    pub fn stop(&self) {
        self.0.stop();
    }
}

/// Synchronises spaces, each on its own – one that fails does not stop the others –, and applies the rules. Whether there
/// is something to read.
fn synchronise_all(workspace: &Mutex<Workspace>, round: Round) -> bool {
    let lock = || -> MutexGuard<'_, Workspace> { workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) };
    let spaces: Vec<SpaceId> = {
        let workspace = lock();
        let spaces = workspace.spaces_at_a_relay().unwrap_or_default().into_iter();
        spaces.filter(|space| round == Round::All || workspace.has_to_synchronise(space)).collect()
    };
    let mut received = false;
    for space in &spaces {
        // How it went is kept for the space.
        received |= synchronise(lock, space).unwrap_or(false);
    }
    let mut workspace = lock();
    let _ = workspace.apply_all_rules();
    received || !workspace.wanted.is_empty()
}
