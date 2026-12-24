// SPDX-License-Identifier: AGPL-3.0-or-later
//! One process for a database: the state of a node is in the memory of its process, and two would write past each
//! other. The process holds a lease and renews it; when it cannot, it stops before another may begin.

use std::time::{Duration, Instant};

use kernoid_db::{
    Changes, Db, Object,
    op::{below, from_now, is, now},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{Result, ServerError, tables::process};

const NAME: &str = "server";
/// How long the database stays with a process that is not heard of.
const LASTS: Duration = Duration::from_secs(60);
const RENEWED_EVERY: Duration = Duration::from_secs(15);
/// The process stops when it could not renew for this long – while the lease still holds.
const GIVES_UP: Duration = Duration::from_secs(40);
/// How long a starting process waits for one that ended without giving the database back.
const WAITS: Duration = Duration::from_secs(75);

#[derive(Debug)]
pub(crate) struct Lease {
    db: Db,
    holder: Uuid,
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
        while !claim(&db, holder).await? {
            if begun.elapsed() >= waits || shutdown.is_cancelled() {
                return Err(ServerError::Taken(waits.as_secs()));
            }
            if !told {
                tracing::warn!("another process works on this database, or one ended a moment ago: waiting for it");
                told = true;
            }
            tokio::time::sleep(Duration::from_secs(1).min(waits)).await;
        }
        tokio::spawn(renew(db.clone(), holder, shutdown));
        Ok(Self { db, holder })
    }

    pub(crate) async fn give_back(&self) -> Result<()> {
        self.db.remove(process().at([NAME]).when(is("holder", self.holder))).await?;
        Ok(())
    }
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
        let mine = process().at([NAME]).when(is("holder", holder));
        // Counted from before it was asked: the lease may begin no earlier.
        let asked = Instant::now();
        let left = GIVES_UP.saturating_sub(renewed.elapsed());
        match tokio::time::timeout(left, db.change(mine, Changes::new().set("until", from_now(LASTS)))).await {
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
}
