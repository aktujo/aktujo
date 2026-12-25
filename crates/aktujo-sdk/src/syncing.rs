// SPDX-License-Identifier: MIT
//! Synchronising in the background (`docs/rfc/0004-archive-0.1.md`, decision 12): every space that is synchronised,
//! at a regular interval and whenever an interface asks – after a change, for example. What arrives is read by the
//! [`Worker`], if there is one; it also fetches the texts the search index of a server lacks. How it went is kept per space ([`crate::SpaceInfo::synced`]). After each round, the
//! rules of every space are applied ([`Workspace::apply_all_rules`]): what is due is locked or put into the bin.
//!
//! A synchronisation holds the workspace's lock while it talks to the relay, so commands wait for it meanwhile. In a
//! server it fetches no originals, so that it waits for the relay's database only. OPEN: splitting it, so that the
//! network is used outside the lock.

use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use crate::{Worker, Workspace};

/// Synchronising on a thread of its own: at once, then every `every` and whenever it is woken. It stops when dropped,
/// after the synchronisation it is in.
#[derive(Debug)]
pub struct Syncer {
    wake: Option<mpsc::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Syncer {
    /// Starts synchronising `workspace`; `worker` is woken when something arrived.
    pub fn start(workspace: Arc<Mutex<Workspace>>, worker: Option<Arc<Worker>>, every: Duration) -> Self {
        let (wake, woken) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("aktujo-sync".into())
            .spawn(move || {
                loop {
                    let (reports, wanted) = {
                        let mut workspace = workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        let reports = workspace.sync_all();
                        let _ = workspace.apply_all_rules();
                        (reports, !workspace.wanted.is_empty())
                    };
                    let received = reports
                        .map(|reports| reports.values().any(|r| r.as_ref().is_ok_and(|r| r.received > 0)))
                        .unwrap_or(false);
                    if (received || wanted)
                        && let Some(worker) = &worker
                    {
                        worker.wake();
                    }
                    match woken.recv_timeout(every) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                    while woken.try_recv().is_ok() {}
                }
            })
            .expect("a thread starts");
        Syncer { wake: Some(wake), thread: Some(thread) }
    }

    /// Synchronises now.
    pub fn wake(&self) {
        if let Some(wake) = &self.wake {
            let _ = wake.send(());
        }
    }
}

impl Drop for Syncer {
    fn drop(&mut self) {
        self.wake = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
