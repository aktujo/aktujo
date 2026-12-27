// SPDX-License-Identifier: AGPL-3.0-or-later
//! One process for a database: the state of a node is in the memory of its process, and two would write past each
//! other. The process holds a lease and renews it; when it cannot, it stops before another may begin. And should it not
//! notice – it slept, or its last work takes long –, the database refuses what it writes ([`Lease::fence`]).

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use kernoid_db::{
    Adapter, Changes, Db, Object, One,
    op::{below, from_now, is, now},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{Result, ServerError, fence::fenced, tables::process};

const NAME: &str = "server";
/// How long the database stays with a process that is not heard of.
const LASTS: Duration = Duration::from_secs(60);
const RENEWED_EVERY: Duration = Duration::from_secs(15);
/// The process stops when it could not renew for this long – while the lease still holds.
const GIVES_UP: Duration = Duration::from_secs(40);
/// How long a starting process waits for one that ended without giving the database back.
const WAITS: Duration = Duration::from_secs(75);
/// The least time the database gets to answer who asks for it.
const ANSWERS: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) struct Lease {
    /// Not fenced.
    db: Db,
    holder: Uuid,
    shutdown: CancellationToken,
}

impl Lease {
    /// Takes the database for this process, waiting for one that ended without a word; `shutdown` is called when the
    /// lease is lost.
    pub(crate) async fn take(db: Db, shutdown: CancellationToken) -> Result<Self> {
        Self::take_within(db, shutdown, WAITS).await
    }

    pub(crate) async fn take_within(db: Db, shutdown: CancellationToken, waits: Duration) -> Result<Self> {
        let holder = Uuid::new_v4();
        let begun = Instant::now();
        let mut told = false;
        loop {
            // A process that stopped in the middle of a commit still holds the row: it is not waited for without end.
            let left = waits.saturating_sub(begun.elapsed()).max(ANSWERS);
            match tokio::time::timeout(left, claim(&db, holder)).await {
                Ok(claimed) => {
                    if claimed? {
                        break;
                    }
                }
                Err(_) => return Err(ServerError::Taken(begun.elapsed().as_secs())),
            }
            if begun.elapsed() >= waits || shutdown.is_cancelled() {
                return Err(ServerError::Taken(waits.as_secs()));
            }
            if !told {
                tracing::warn!("another process works on this database, or one ended a moment ago: waiting for it");
                told = true;
            }
            tokio::time::sleep(Duration::from_secs(1).min(waits)).await;
        }
        tokio::spawn(renew(db.clone(), holder, shutdown.clone()));
        Ok(Self { db, holder, shutdown })
    }

    /// The database of `adapter` – the one the lease is in –, written only while this process holds the lease.
    pub(crate) fn fence(&self, adapter: Arc<dyn Adapter>) -> Db {
        fenced(adapter, held_by(self.holder), self.shutdown.clone())
    }

    pub(crate) async fn give_back(&self) -> Result<()> {
        self.db.remove(held_by(self.holder)).await?;
        Ok(())
    }
}

fn held_by(holder: Uuid) -> One {
    process().at([NAME]).when(is("holder", holder))
}

async fn claim(db: &Db, holder: Uuid) -> Result<bool> {
    let object = Object::new().set("name", NAME).set("holder", holder).set("until", from_now(LASTS));
    if db.insert(process(), object).await? {
        return Ok(true);
    }
    let ended = process().at([NAME]).when(below("until", now()));
    let mine = Changes::new().set("holder", holder).set("until", from_now(LASTS));
    Ok(db.change(ended, mine).await?.is_some())
}

async fn renew(db: Db, holder: Uuid, shutdown: CancellationToken) {
    let mut renewed = Instant::now();
    loop {
        tokio::select! {
            () = tokio::time::sleep(RENEWED_EVERY) => {}
            () = shutdown.cancelled() => return,
        }
        // Counted from before it was asked: the lease may begin no earlier.
        let asked = Instant::now();
        let left = GIVES_UP.saturating_sub(renewed.elapsed());
        match tokio::time::timeout(left, db.change(held_by(holder), Changes::new().set("until", from_now(LASTS)))).await
        {
            Ok(Ok(Some(_))) => renewed = asked,
            Ok(Ok(None)) => {
                tracing::error!("another process took this database: this one stops");
                return shutdown.cancel();
            }
            Ok(Err(error)) if renewed.elapsed() + RENEWED_EVERY < GIVES_UP => {
                tracing::warn!(%error, "the lease of the database was not renewed");
            }
            Ok(Err(_)) | Err(_) => {
                tracing::error!("the lease of the database could not be renewed in time: this process stops");
                return shutdown.cancel();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use kernoid_db::Isolation;

    use super::*;

    #[tokio::test]
    async fn one_process_has_the_database() {
        let db = Db::from(kernoid_db::memory::Memory::new());
        db.migrate(crate::tables::part()).await.unwrap();
        let first = Lease::take(db.clone(), CancellationToken::new()).await.unwrap();
        let second = Lease::take_within(db.clone(), CancellationToken::new(), Duration::ZERO).await;
        assert!(matches!(second, Err(ServerError::Taken(_))));
        first.give_back().await.unwrap();
        let second = Lease::take_within(db.clone(), CancellationToken::new(), Duration::ZERO).await.unwrap();

        // It ended without giving it back, and its time is over.
        let over = Changes::new().set("until", kernoid_db::op::ago(Duration::from_secs(1)));
        db.change(process().at([NAME]), over).await.unwrap().unwrap();
        let third = Lease::take_within(db.clone(), CancellationToken::new(), Duration::ZERO).await.unwrap();
        second.give_back().await.unwrap();
        assert_eq!(db.count(process().all(), 2).await.unwrap(), 1, "only its own is given back");
        third.give_back().await.unwrap();
        assert_eq!(db.count(process().all(), 2).await.unwrap(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_process_that_lost_the_database_stops() {
        let db = Db::from(kernoid_db::memory::Memory::new());
        db.migrate(crate::tables::part()).await.unwrap();
        let stopped = CancellationToken::new();
        let _lease = Lease::take(db.clone(), stopped.clone()).await.unwrap();
        db.change(process().at([NAME]), Changes::new().set("holder", Uuid::new_v4())).await.unwrap().unwrap();
        tokio::time::timeout(LASTS, stopped.cancelled()).await.expect("it stops while the lease lasts");
    }

    fn organisation(name: &str) -> Object {
        Object::new().set("organisation", name).set("tenant", Uuid::new_v4()).set("founder", Uuid::new_v4())
    }

    /// Two processes on one database, whatever it is: the first sleeps, the second takes over.
    async fn the_first_writes_nothing_more(adapter: Arc<dyn Adapter>) {
        let organisations = crate::tables::organisations();
        let db = Db::new(adapter.clone());
        let (stopped, goes_on) = (CancellationToken::new(), CancellationToken::new());
        let first = Lease::take(db.clone(), stopped.clone()).await.unwrap();
        let old = first.fence(adapter.clone());
        assert!(old.insert(organisations, organisation("a")).await.unwrap());
        assert!(!old.insert(organisations, organisation("a")).await.unwrap(), "answered as without the fence");
        let mut begun = old.begin(Isolation::Locked).await.unwrap();
        begun.insert(organisations, organisation("b")).await.unwrap();
        begun.commit().await.unwrap();

        // Its time is over without its noticing.
        let over = Changes::new().set("until", kernoid_db::op::ago(Duration::from_secs(1)));
        db.change(process().at([NAME]), over).await.unwrap().unwrap();
        let second = Lease::take_within(db.clone(), goes_on.clone(), Duration::ZERO).await.unwrap();
        let new = second.fence(adapter);

        assert_eq!(old.count(organisations.all(), 9).await.unwrap(), 2, "it may still read");
        assert!(!stopped.is_cancelled());
        assert!(old.insert(organisations, organisation("c")).await.is_err());
        assert!(stopped.is_cancelled(), "it stops at the first refusal");
        assert!(old.put(organisations, organisation("a")).await.is_err());
        assert!(old.remove(organisations.at(["a"])).await.is_err());
        assert!(old.remove_all(organisations.all()).await.is_err());
        let mut late = old.begin(Isolation::Serializable).await.unwrap();
        late.insert(organisations, organisation("d")).await.unwrap();
        assert!(late.commit().await.is_err());
        let mut reads = old.begin(Isolation::Locked).await.unwrap();
        assert!(reads.get(organisations.at(["a"])).await.unwrap().is_some());
        reads.commit().await.unwrap();

        assert!(new.insert(organisations, organisation("e")).await.unwrap());
        assert!(!goes_on.is_cancelled());
        first.give_back().await.unwrap();
        assert!(new.remove(organisations.at(["e"])).await.unwrap(), "the first gave back nothing of the second's");
        second.give_back().await.unwrap();
        assert!(new.insert(organisations, organisation("f")).await.is_err(), "nor does one write that gave it back");
        assert_eq!(db.count(organisations.all(), 9).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn a_process_that_was_replaced_writes_nothing_more() {
        let memory = kernoid_db::memory::Memory::new();
        Db::from(memory.clone()).migrate(crate::tables::part()).await.unwrap();
        the_first_writes_nothing_more(Arc::new(memory)).await;
    }

    #[tokio::test]
    async fn a_process_that_was_replaced_writes_nothing_more_in_a_file() {
        let folder = std::env::temp_dir().join(format!("aktujo-lease-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        let sqlite = kernoid_db::sqlite::SqliteDb::open(folder.join("test.db")).await.unwrap();
        Db::from(sqlite.clone()).migrate(crate::tables::part()).await.unwrap();
        the_first_writes_nothing_more(Arc::new(sqlite)).await;
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
