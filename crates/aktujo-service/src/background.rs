// SPDX-License-Identifier: MIT
//! A thread that works in the background until it is told to stop: what the [`Worker`](crate::Worker), the
//! [`Syncer`](crate::Syncer) and the [`Watcher`](crate::Watcher) have in common.

use std::{
    sync::{Mutex, MutexGuard, mpsc},
    thread::JoinHandle,
};

/// The threads, and what wakes them. Without it they end once they are done with what they are at.
#[derive(Debug)]
pub(crate) struct Threads<T> {
    wake: Mutex<Option<mpsc::Sender<T>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl<T> Threads<T> {
    pub(crate) fn new(wake: mpsc::Sender<T>, threads: Vec<JoinHandle<()>>) -> Self {
        Threads { wake: Mutex::new(Some(wake)), threads: Mutex::new(threads) }
    }

    /// Wakes them; nothing once they were told to stop.
    pub(crate) fn wake(&self, with: T) {
        if let Some(wake) = &*locked(&self.wake) {
            let _ = wake.send(with);
        }
    }

    /// Tells them to stop, and waits until they have.
    pub(crate) fn stop(&self) {
        locked(&self.wake).take();
        let threads = std::mem::take(&mut *locked(&self.threads));
        for thread in threads {
            let _ = thread.join();
        }
    }
}

/// Dropped, they are waited for, too – but not where a runtime of tokio runs: the threads may need it for their
/// database, and where it is ending itself, both would wait for each other for good. There they are only told to stop;
/// who has to wait calls [`stop`](Threads::stop) while the runtime works.
impl<T> Drop for Threads<T> {
    fn drop(&mut self) {
        locked(&self.wake).take();
        if tokio::runtime::Handle::try_current().is_err() {
            self.stop();
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex, mpsc},
        thread,
        time::Duration,
    };

    use crate::{Reader, Syncer, Worker, Workspace};

    const SOON: Duration = Duration::from_secs(10);
    const LATER: Duration = Duration::from_millis(300);

    /// Drops what `start` makes on a thread of its own, while its threads wait for the workspace; whether that is over
    /// before they get it.
    fn ends_at_once<T: Send + 'static>(start: impl FnOnce(Arc<Mutex<Workspace>>) -> T, in_runtime: bool) -> bool {
        let workspace = Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()));
        let held = workspace.lock().unwrap();
        let started = start(workspace.clone());
        let (done, over) = mpsc::channel();
        let dropping = thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let _context = in_runtime.then(|| runtime.enter());
            drop(started);
            done.send(()).unwrap();
        });
        let at_once = over.recv_timeout(if in_runtime { SOON } else { LATER }).is_ok();
        drop(held);
        dropping.join().unwrap();
        at_once
    }

    #[test]
    fn a_runtime_that_ends_is_not_kept_waiting() {
        assert!(ends_at_once(|workspace| Syncer::start(workspace, None, SOON), true));
        assert!(ends_at_once(|workspace| Worker::start(workspace, Reader::text_layer()), true));
    }

    #[test]
    fn elsewhere_what_is_under_way_is_waited_for() {
        assert!(!ends_at_once(|workspace| Syncer::start(workspace, None, SOON), false));
        assert!(!ends_at_once(|workspace| Worker::start(workspace, Reader::text_layer()), false));
    }

    #[test]
    fn stopped_it_lets_go_of_the_workspace_and_stays_so() {
        let workspace = Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()));
        let worker = Arc::new(Worker::start(workspace.clone(), Reader::text_layer()));
        let syncer = Syncer::start(workspace.clone(), Some(worker.clone()), SOON);
        syncer.stop();
        worker.stop();
        assert_eq!(Arc::strong_count(&workspace), 1);
        syncer.wake();
        worker.wake();
        syncer.stop();
        worker.stop();
    }
}
