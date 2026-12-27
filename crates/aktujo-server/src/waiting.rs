// SPDX-License-Identifier: AGPL-3.0-or-later
//! Waiting for a future on a thread of its own.

use std::{
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
};

/// Wakes a thread that is parked. What is waited for may park the thread for reasons of its own and take the waking for
/// its own, so that it was woken is kept here, too.
struct Parked {
    thread: Thread,
    woken: AtomicBool,
}

impl Wake for Parked {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

/// Runs `future` to its end on this thread, which does nothing else meanwhile. Unlike tokio's `Handle::block_on` it
/// does not enter the runtime: what is waited for may itself wait for a runtime.
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let parked = Arc::new(Parked { thread: thread::current(), woken: AtomicBool::new(false) });
    let waker = Waker::from(parked.clone());
    let mut context = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        while !parked.woken.swap(false, Ordering::Acquire) {
            thread::park();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{future::poll_fn, time::Duration};

    use super::*;

    #[test]
    fn what_is_ready_and_what_another_thread_brings() {
        assert_eq!(block_on(async { 1 }), 1);
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let other = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            sender.send(2).unwrap();
        });
        assert_eq!(block_on(receiver), Ok(2));
        other.join().unwrap();
    }

    #[test]
    fn a_waking_that_something_else_took_is_not_lost() {
        let mut polled = 0;
        let output = block_on(poll_fn(|context| {
            polled += 1;
            if polled == 2 {
                return Poll::Ready(polled);
            }
            context.waker().wake_by_ref();
            // As a lock or a channel would: it takes the token that the waking left.
            thread::park();
            Poll::Pending
        }));
        assert_eq!(output, 2);
    }

    /// The API's handlers wait for the workspace, and that for a runtime of its own.
    #[tokio::test]
    async fn what_is_waited_for_may_wait_for_a_runtime() {
        let inner = async { tokio::runtime::Runtime::new().unwrap().block_on(async { 3 }) };
        assert_eq!(tokio::task::spawn_blocking(|| block_on(inner)).await.unwrap(), 3);
    }
}
