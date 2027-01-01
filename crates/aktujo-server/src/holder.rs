// SPDX-License-Identifier: AGPL-3.0-or-later
//! What aktujo keeps about an account, for kernoid: it exports and erases accounts and organisations, and asks here for
//! what the spaces hold.

use std::sync::Arc;

use aktujo_service::Sink;
use jiff::Timestamp;
use kernoid_accounts::{Identity, IdentityError};
use kernoid_platform::privacy::kernoid_privacy::holder::{
    ArchiveWriter, BoxFuture, DataKind, Erased, HeldBack, Holder, HolderError, Location, Scope, Subject,
};
use uuid::Uuid;

use crate::{Left, Organisation, Organisations, Result, ServerError};

const KIND: &str = "aktujo.person";
/// How many files wait to be written into an archive.
const WAITING: usize = 2;

pub(crate) struct Accounts {
    pub(crate) organisations: Arc<Organisations>,
    pub(crate) identity: Identity,
}

impl Accounts {
    /// Runs `work` on the organisation of a subject where it may block; `None` if aktujo has none.
    async fn with<T: Send + 'static>(
        &self,
        subject: &Subject,
        work: impl FnOnce(&Organisation, &str) -> Result<T> + Send + 'static,
    ) -> std::result::Result<Option<T>, HolderError> {
        let Some(organisation) = self.organisations.known(&subject.owner).await? else { return Ok(None) };
        let account = subject.id.clone();
        let done = tokio::task::spawn_blocking(move || work(&organisation, &account)).await;
        Ok(Some(done.map_err(HolderError::new)??))
    }

    /// Whether the account and its organisation are still there, not deleted.
    async fn lives(&self, subject: &Subject) -> Result<bool> {
        let (Ok(tenant), Ok(account)) = (Uuid::parse_str(&subject.owner), Uuid::parse_str(&subject.id)) else {
            return Ok(false);
        };
        let identity = &self.identity;
        match (identity.tenant_instance(tenant).await, identity.account(account).await) {
            (Ok(_), Ok(account)) => Ok(!account.removed),
            (Err(IdentityError::NotFound(_)), _) | (_, Err(IdentityError::NotFound(_))) => Ok(false),
            (Err(error), _) | (_, Err(error)) => Err(error.into()),
        }
    }

    async fn organisation_lives(&self, subject: &Subject) -> Result<bool> {
        let Ok(tenant) = Uuid::parse_str(&subject.owner) else { return Ok(false) };
        match self.identity.tenant_instance(tenant).await {
            Ok(_) => Ok(true),
            Err(IdentityError::NotFound(_)) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    async fn objection_to(&self, subject: &Subject) -> std::result::Result<Option<HeldBack>, HolderError> {
        if !self.lives(subject).await? {
            return Ok(None);
        }
        let alone = self.with(subject, |organisation, account| organisation.sole_admin_of(account)).await?;
        Ok(alone.filter(|spaces| *spaces > 0).map(|spaces| HeldBack {
            kind: KIND.into(),
            reason: format!(
                "the only admin of spaces others are in ({spaces}): give someone else the role there first"
            ),
            until: None,
        }))
    }

    async fn erase_from(&self, subject: &Subject) -> std::result::Result<Erased, HolderError> {
        let lives = self.organisation_lives(subject).await?;
        if !lives && self.organisations.founded_by(subject).await? {
            // The last of a deleted organisation is what founded its spaces: with it goes everything.
            self.organisations.remove(&subject.owner).await?;
            return Ok(Erased { erased: vec![KIND.into()], held: Vec::new() });
        }
        // What is locked is kept for the organisation; once that is deleted, for nobody.
        let left = self.with(subject, move |organisation, account| organisation.erase(account, lives)).await?;
        let Left { locked, waiting, until } = left.unwrap_or_default();
        let mut held = Vec::new();
        if locked > 0 {
            let reason = format!("locked documents in spaces nobody else is in ({locked})");
            held.push(HeldBack { kind: KIND.into(), reason, until: None });
        }
        if waiting > 0 {
            let reason = format!(
                "changes that are not shown yet, from a device with a wrong clock, in spaces ({waiting}): an administrator can confirm the erasure in aktujo"
            );
            let until = i64::try_from(until).ok().and_then(|ms| Timestamp::from_millisecond(ms).ok());
            held.push(HeldBack { kind: KIND.into(), reason, until });
        }
        let erased = if held.is_empty() { vec![KIND.into()] } else { Vec::new() };
        Ok(Erased { erased, held })
    }

    async fn export_to(&self, subject: &Subject, out: &mut dyn ArchiveWriter) -> std::result::Result<(), HolderError> {
        let (files, mut written) = tokio::sync::mpsc::channel(WAITING);
        let subject = subject.clone();
        let reading =
            self.with(&subject, move |organisation, account| organisation.export(account, &mut Passed(files)));
        // Has the receiving end: if writing fails it goes with this, which ends the reading.
        let writing = async move {
            while let Some((path, bytes)) = written.recv().await {
                let bytes: Vec<u8> = bytes;
                out.entry(&path, &bytes).map_err(HolderError::new)?;
                out.ready().await;
            }
            Ok::<_, HolderError>(())
        };
        let (read, wrote) = tokio::join!(reading, writing);
        wrote?;
        read.map(drop)
    }
}

/// Files passed on to who writes the archive.
struct Passed(tokio::sync::mpsc::Sender<(String, Vec<u8>)>);

impl Sink for Passed {
    fn file(&mut self, path: &str, bytes: &[u8]) -> std::io::Result<()> {
        let gone = |_| std::io::Error::other("the archive is not written any more");
        self.0.blocking_send((path.to_owned(), bytes.to_vec())).map_err(gone)
    }

    fn finish(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Holder for Accounts {
    fn name(&self) -> &str {
        "aktujo"
    }

    fn inventory(&self) -> Vec<DataKind> {
        vec![DataKind {
            kind: KIND.into(),
            purpose: "the documents the person owns in spaces, their name and what they may do there".into(),
            basis: "the use of the service".into(),
            location: Location::Server,
            retention: "until the person leaves the space or the account is deleted".into(),
        }]
    }

    fn objection<'a>(
        &'a self,
        subject: &'a Subject,
    ) -> BoxFuture<'a, std::result::Result<Option<HeldBack>, HolderError>> {
        Box::pin(self.objection_to(subject))
    }

    /// The documents they own.
    fn objects<'a>(
        &'a self,
        subject: &'a Subject,
        ids: &'a [String],
    ) -> BoxFuture<'a, std::result::Result<Vec<(String, String)>, HolderError>> {
        Box::pin(async move {
            let ids = ids.to_vec();
            let owned = self.with(subject, move |organisation, account| organisation.owned(account, &ids)).await?;
            Ok(owned.unwrap_or_default().into_iter().map(|id| (id, KIND.to_owned())).collect())
        })
    }

    fn export<'a>(
        &'a self,
        subject: &'a Subject,
        out: &'a mut dyn ArchiveWriter,
    ) -> BoxFuture<'a, std::result::Result<(), HolderError>> {
        Box::pin(self.export_to(subject, out))
    }

    fn erase<'a>(
        &'a self,
        subject: &'a Subject,
        scope: &'a Scope,
    ) -> BoxFuture<'a, std::result::Result<Erased, HolderError>> {
        Box::pin(
            async move { if scope.includes(KIND) { self.erase_from(subject).await } else { Ok(Erased::default()) } },
        )
    }

    /// Nothing to do: nobody signs in to a restricted account, and the server does nothing in its name.
    fn restrict<'a>(&'a self, _: &'a Subject, _: bool) -> BoxFuture<'a, std::result::Result<(), HolderError>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

impl From<ServerError> for HolderError {
    fn from(error: ServerError) -> Self {
        HolderError::new(error)
    }
}
