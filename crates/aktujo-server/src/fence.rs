// SPDX-License-Identifier: AGPL-3.0-or-later
//! The database as only the process that holds it may write it: whatever is written is committed together with a look
//! at who holds it ([`crate::lease`]). A process that slept, or was cut off, while another took the database over is
//! refused the first time it writes, however late it wakes up; no clock and no waiting is involved.
//!
//! The look is the last thing in a transaction and holds what it saw until the commit. So either the commit comes first,
//! and who takes the database over sees what it wrote – or there is a new holder, and nothing is written. Those who write
//! at the same time hold it together and do not wait for each other; only who takes the database over waits for them.

use std::{any::Any, sync::Arc, time::Duration};

use jiff::Timestamp;
use kernoid_db::{
    Adapter, BoxFuture, Capabilities, Collection, Collections, Db, Error, Isolation, Listen, Lock, One, Op, Reply,
    Result, Step, Transaction,
};
use tokio_util::sync::CancellationToken;

/// How often a single change is tried while others are in the way.
const TRIES: u32 = 10;

#[derive(Debug, thiserror::Error)]
#[error("another process took this database over: nothing is written here any more")]
struct Lost;

/// What says whether the database is still this process's.
#[derive(Debug, Clone)]
struct Held {
    /// Who holds the database, on the condition that it is this process.
    holder: One,
    /// Called when it does not.
    shutdown: CancellationToken,
}

/// `inner`, written only while `holder` – with the condition that it is this process – is there; `shutdown` is called
/// when it is not.
pub(crate) fn fenced(inner: Arc<dyn Adapter>, holder: One, shutdown: CancellationToken) -> Db {
    Db::new(Arc::new(Fenced { inner, held: Held { holder, shutdown } }))
}

#[derive(Debug)]
struct Fenced {
    inner: Arc<dyn Adapter>,
    held: Held,
}

struct Writing {
    inner: Box<dyn Transaction>,
    held: Held,
    wrote: bool,
}

/// Whether nothing is different after it. What a later kernoid adds counts as written.
fn only_reads(op: &Op) -> bool {
    matches!(op, Op::Get { .. } | Op::Find(_) | Op::Count { .. } | Op::Sum { .. } | Op::Wake { .. })
}

/// Whether an operation that may write found nothing to write. There is much of that, and it costs no write to the
/// disk – which the look, holding what it sees, would.
fn wrote_nothing(reply: &Reply) -> bool {
    matches!(reply, Reply::Done(false) | Reply::Many(0) | Reply::Row(None))
}

impl Fenced {
    async fn write(&self, op: &Op) -> Result<Reply> {
        let mut transaction = self.begin(Isolation::Locked).await?;
        match transaction.run(op).await {
            Ok(reply) => transaction.commit().await.map(|()| reply),
            Err(error) => {
                let _ = transaction.rollback().await;
                Err(error)
            }
        }
    }
}

impl Adapter for Fenced {
    /// The database's own: transactions are lent as without the fence.
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn run<'a>(&'a self, op: &'a Op) -> BoxFuture<'a, Result<Reply>> {
        if only_reads(op) {
            return self.inner.run(op);
        }
        Box::pin(async move {
            for _ in 1..TRIES {
                match self.write(op).await {
                    Err(Error::Again) => {}
                    done => return done,
                }
            }
            self.write(op).await
        })
    }

    fn begin(&self, isolation: Isolation) -> BoxFuture<'_, Result<Box<dyn Transaction>>> {
        Box::pin(async move {
            let inner = self.inner.begin(isolation).await?;
            Ok(Box::new(Writing { inner, held: self.held.clone(), wrote: false }) as Box<dyn Transaction>)
        })
    }

    fn now(&self) -> BoxFuture<'_, Result<Timestamp>> {
        self.inner.now()
    }

    fn listen(&self, channel: &'static str) -> BoxFuture<'_, Result<Box<dyn Listen>>> {
        self.inner.listen(channel)
    }

    fn woken(&self, channels: &[&'static str]) {
        self.inner.woken(channels);
    }

    fn pause(&self, for_: Duration) -> BoxFuture<'_, ()> {
        self.inner.pause(for_)
    }

    fn alone(&self, part: &'static str) -> BoxFuture<'_, Result<Box<dyn Any + Send>>> {
        self.inner.alone(part)
    }

    /// Not fenced: tables are made before there is a lease.
    fn apply<'a>(&'a self, collections: &'a Collections, step: &'a Step) -> BoxFuture<'a, Result<bool>> {
        self.inner.apply(collections, step)
    }

    fn differences<'a>(&'a self, collection: &'a Collection) -> BoxFuture<'a, Result<Option<Vec<String>>>> {
        self.inner.differences(collection)
    }
}

impl Transaction for Writing {
    fn run<'a>(&'a mut self, op: &'a Op) -> BoxFuture<'a, Result<Reply>> {
        Box::pin(async move {
            let reply = self.inner.run(op).await?;
            self.wrote |= !only_reads(op) && !wrote_nothing(&reply);
            Ok(reply)
        })
    }

    fn now(&mut self) -> BoxFuture<'_, Result<Timestamp>> {
        self.inner.now()
    }

    fn commit(self: Box<Self>) -> BoxFuture<'static, Result<()>> {
        let Writing { mut inner, held, wrote } = *self;
        Box::pin(async move {
            if !wrote {
                return inner.commit().await;
            }
            // Held until the commit, and asked for last: who waits for it holds nothing this transaction needs.
            let look = Op::Get { one: held.holder, lock: Some(Lock::Shared) };
            let error = match inner.run(&look).await {
                Ok(Reply::Row(Some(_))) => return inner.commit().await,
                Ok(_) => {
                    if !held.shutdown.is_cancelled() {
                        tracing::error!("another process took this database: nothing is written, and this one stops");
                        held.shutdown.cancel();
                    }
                    Error::database(Lost)
                }
                Err(error) => error,
            };
            let _ = inner.rollback().await;
            Err(error)
        })
    }

    fn rollback(self: Box<Self>) -> BoxFuture<'static, Result<()>> {
        self.inner.rollback()
    }
}
