// SPDX-License-Identifier: AGPL-3.0-or-later
//! What another program adds to the server when it is built on it: tables, jobs, holders of personal data, a reader,
//! a web app and a brand of its own. Its routes come when the server runs ([`Server::router_with`](crate::Server::router_with)).

use std::sync::Arc;

use aktujo_service::Reader;
use kernoid_db::Part;
use kernoid_platform::{jobs::worker::Handlers, privacy::kernoid_privacy::holder::Holder};
use kernoid_server::embedded::Brand;

use crate::{Accounts, Organisations, Result, ServerError, Settings};

type Made<T> = Box<dyn FnOnce(&Arc<Organisations>) -> T + Send>;

/// What a program gives the server to run with, for [`Server::start_with`](crate::Server::start_with).
///
/// ```no_run
/// # async fn example(settings: &std::path::Path) -> aktujo_server::Result<()> {
/// use aktujo_server::{Caller, Program, run_with};
/// use axum::{Json, Router, routing::get};
///
/// // The titles of all documents that whoever asks may see.
/// async fn titles(caller: Caller) -> aktujo_server::Result<Json<Vec<String>>> {
///     let titles = caller.act(|workspace| {
///         let mut titles = Vec::new();
///         for space in workspace.spaces()? {
///             titles.extend(workspace.documents(&space.id)?.iter().map(|document| document.title.clone()));
///         }
///         Ok(titles)
///     });
///     Ok(Json(titles.await?))
/// }
///
/// // First in `main`, before anything else: files are read and drawn in a process of their own.
/// aktujo_service::work_apart();
///
/// let program = Program::new().web_app("/music/");
/// run_with(settings, program, |_server| {
///     let quick = Router::new()
///         .route("/music/", get(async || "the web app"))
///         .route("/music/api/titles", get(titles));
///     (quick, Router::new())
/// })
/// .await
/// # }
/// ```
#[derive(Default)]
#[must_use]
pub struct Program {
    pub(crate) tables: Vec<&'static Part>,
    pub(crate) jobs: Vec<Made<Handlers>>,
    pub(crate) holders: Vec<Made<Arc<dyn Holder>>>,
    pub(crate) reader: Option<Arc<Reader>>,
    pub(crate) home: Option<String>,
    pub(crate) brand: Option<Brand>,
    pub(crate) in_process: bool,
    pub(crate) without_own_spaces: bool,
}

impl std::fmt::Debug for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Program")
            .field("tables", &self.tables.iter().map(|part| part.name()).collect::<Vec<_>>())
            .field("jobs", &self.jobs.len())
            .field("holders", &self.holders.len())
            .field("reader", &self.reader)
            .field("home", &self.home)
            .field("brand", &self.brand)
            .field("in_process", &self.in_process)
            .field("without_own_spaces", &self.without_own_spaces)
            .finish()
    }
}

impl Program {
    pub fn new() -> Self {
        Self::default()
    }

    /// Tables of the program, made and updated at the start, after aktujo's, in the same database; it reads and writes
    /// them through [`Organisations::db`]. What they hold about people belongs into a [`holder`](Self::holder).
    pub fn tables(mut self, tables: &'static Part) -> Self {
        self.tables.push(tables);
        self
    }

    /// Handlers of the program's jobs, for kernoid's worker, made once the organisations are there to work on. They are
    /// added through the queue of [`Server::kernoid`](crate::Server::kernoid). Only with accounts of the server's own:
    /// with `[provider]` there is no worker, and the server does not start.
    pub fn jobs(mut self, jobs: impl FnOnce(&Arc<Organisations>) -> Handlers + Send + 'static) -> Self {
        self.jobs.push(Box::new(jobs));
        self
    }

    /// A holder of what the program keeps about people beside aktujo, so that exports and erasures reach it: the
    /// owner of a subject is the organisation, its id the account's. It is asked before aktujo's own: while it erases,
    /// [`Organisation::persons`](crate::Organisation::persons) still says who the account is in the spaces. Only with
    /// accounts of the server's own: a provider does not tell when an account goes, and the server does not start.
    pub fn holder(mut self, holder: impl FnOnce(&Arc<Organisations>) -> Arc<dyn Holder> + Send + 'static) -> Self {
        self.holders.push(Box::new(holder));
        self
    }

    /// What reads and recognises documents, in place of [`Reader::builtin`] – which it can be made of, with
    /// [`Reader::with_recogniser`].
    pub fn reader(mut self, reader: impl Into<Arc<Reader>>) -> Self {
        self.reader = Some(reader.into());
        self
    }

    /// The program has a web app of its own at `home`, a path like `/music/`: aktujo's is not served, and whoever comes
    /// to `/` or has signed in is sent there. aktujo's API and the pages of guest links stay.
    pub fn web_app(mut self, home: impl Into<String>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// The program's name, logo, icon and accent colour in place of kernoid's: where people sign in, on the page of their
    /// account and in the mail they get. aktujo's own web app and the pages of guest links stay as they are. With
    /// `[provider]` people sign in at the provider, and it changes nothing.
    pub fn brand(mut self, brand: Brand) -> Self {
        self.brand = Some(brand);
        self
    }

    /// People found no spaces of their own: aktujo's API refuses it with `403`, and says so in `/status`, for all but
    /// administrators of the organisation – whoever may manage it (`tenant.manage`) with accounts of the server's own;
    /// with `[provider]` aktujo knows of none, and only the program founds spaces. The program still does wherever it
    /// calls [`Organisation::found_for`](crate::Organisation::found_for) or
    /// [`Organisation::found_space`](crate::Organisation::found_space): whom it lets do so is for it to decide. Spaces
    /// that are there stay as they are. Without this everyone who is signed in may found spaces.
    pub fn without_own_spaces(mut self) -> Self {
        self.without_own_spaces = true;
        self
    }

    /// Files are read and drawn in the server's own process, where **a file made for it can take the server down** – for
    /// tests, whose `main` is not theirs. Without this the server only starts if the program called
    /// [`aktujo_service::work_apart`] first in its `main`.
    pub fn in_process(mut self) -> Self {
        self.in_process = true;
        self
    }

    /// Whether a server of these settings can do what the program needs.
    pub(crate) fn check(&self, settings: &Settings) -> Result<()> {
        let refused = |why: &str| Err(ServerError::Program(why.into()));
        if !self.in_process && !aktujo_service::works_apart() {
            return refused("it has to call aktujo_service::work_apart() first in main");
        }
        if matches!(settings.accounts, Accounts::Provider(_)) && !(self.jobs.is_empty() && self.holders.is_empty()) {
            return refused("its jobs and holders need accounts of the server's own, [kernoid]");
        }
        match &self.home {
            Some(home) if !is_home(home) => refused("the path of its web app is one like /music/"),
            _ => Ok(()),
        }
    }
}

/// Whether a path can be one's home: written as it is into addresses, and nobody else's.
fn is_home(path: &str) -> bool {
    let Some(inner) = path.strip_prefix('/') else { return false };
    let plain = |part: &str| {
        part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) && !matches!(part, "" | "." | "..")
    };
    inner.strip_suffix('/').unwrap_or(inner).split('/').all(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_home_is_a_plain_path() {
        for good in ["/music/", "/music", "/our/music-2/"] {
            assert!(is_home(good), "{good}");
        }
        for bad in ["", "/", "//", "//evil.example/", "music/", "/a//b", "/a/../b", "/a?b", "/a&next=b", "/{x}", "/\\x"]
        {
            assert!(!is_home(bad), "{bad}");
        }
    }
}
