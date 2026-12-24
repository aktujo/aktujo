// SPDX-License-Identifier: AGPL-3.0-or-later
//! The server mode of aktujo (`docs/rfc/0011-servers-and-accounts.md`): many people, each through their browser, in
//! organisations with accounts and spaces.
//!
//! Accounts, organisations and sign-in are kernoid's, built in ([`kernoid_server::embedded`]). aktujo has for each
//! organisation one node ([`Organisation`]) that holds every key of its spaces, answers for whoever asks, and writes
//! what they do in their name. A server is one process on one database ([`Server::start`]).

mod api;
mod guests;
mod holder;
mod lease;
mod organisations;
mod persons;
mod settings;
mod setup;
mod tables;

use std::{path::Path, sync::Arc};

use axum::Router;
use kernoid_server::embedded::{Embedded, Program};
use kernoid_server::stores::Stores;
use tokio_util::sync::CancellationToken;

pub use api::{AddedPerson, NewAccount, PATH, description, openapi};
pub use organisations::{Organisation, Organisations};
pub use persons::{Account, Left};
pub use settings::{Settings, SettingsError};
pub use setup::{First, Made, set_up};

/// Why the server did not start, or stopped.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error("the accounts: {0}")]
    Embedded(#[from] kernoid_server::embedded::EmbedError),
    #[error("the database's tables: {0}")]
    Migrate(#[from] kernoid_store::MigrateError),
    #[error("the owner of the database: {0}")]
    Owner(#[from] kernoid_store::OwnerError),
    #[error("the database: {0}")]
    Database(#[from] kernoid_db::Error),
    #[error("the database: {0}")]
    Connection(#[from] sqlx::Error),
    #[error("the name of a host or a domain: {0}")]
    Domain(#[from] kernoid_accounts::InvalidDomain),
    #[error("the administrator's address: {0}")]
    Address(#[from] kernoid_accounts::InvalidAddress),
    #[error("the accounts: {0}")]
    Accounts(#[from] kernoid_accounts::IdentityError),
    #[error(transparent)]
    Workspace(#[from] aktujo_sdk::AppError),
    #[error("the account is in this space already")]
    Already,
    #[error("the store of the spaces: {0}")]
    Node(String),
    #[error("the server's key: {0}")]
    Key(String),
    #[error("another aktujo works on this database – a server is one process; it was waited for {0} seconds")]
    Taken(u64),
    #[error("log.filter: {0}")]
    LogFilter(#[from] kernoid_config::log::FilterError),
    #[error("the log: {0}")]
    Log(#[from] kernoid_config::log::InitError),
    #[error("serving: {0}")]
    Serve(#[from] kernoid_server::ServeError),
    #[error("a task of the server stopped: {0}")]
    Task(#[from] tokio::task::JoinError),
}

pub type Result<T> = std::result::Result<T, ServerError>;

/// The server, running: its accounts, its organisations and their work in the background.
#[derive(Debug, Clone)]
pub struct Server {
    kernoid: Embedded,
    organisations: Arc<Organisations>,
    lease: Arc<lease::Lease>,
    shutdown: CancellationToken,
}

impl Server {
    /// Makes or updates the tables, takes the database for this process, opens every organisation and starts what runs
    /// in the background – until `shutdown`, which the server also calls itself when it loses the database to another
    /// process.
    pub async fn start(settings: Settings, shutdown: CancellationToken) -> Result<Self> {
        let config = settings.kernoid.clone();
        let stores = prepare(&settings).await?;
        let db: kernoid_db::Db = stores.db.clone().into();
        let lease = Arc::new(lease::Lease::take(db.clone(), shutdown.clone()).await?);
        let started = async {
            let organisations = Arc::new(Organisations::new(&settings, &stores).await?);
            // Whoever was erased since the backup that was restored is erased again in there: the organisations are
            // there before.
            let program = Program::new().holder(Arc::new(holder::Accounts(organisations.clone())));
            let kernoid = Embedded::start_with(config, program, shutdown.clone()).await?;
            organisations.open_all().await?;
            Ok((kernoid, organisations))
        };
        match started.await {
            Ok((kernoid, organisations)) => Ok(Self { kernoid, organisations, lease, shutdown }),
            Err(error) => {
                shutdown.cancel();
                lease.give_back().await?;
                Err(error)
            }
        }
    }

    /// kernoid's identity in this process: who is logged in, its routes, its queue.
    pub fn kernoid(&self) -> &Embedded {
        &self.kernoid
    }

    pub fn organisations(&self) -> &Arc<Organisations> {
        &self.organisations
    }

    /// Everything the server answers.
    pub fn router(&self) -> Router {
        let (quick, transfers) = api::routes(self.kernoid.state().clone(), self.organisations.clone());
        self.kernoid.router_with(quick.merge(guests::routes(self.organisations.clone())), transfers)
    }

    /// Serves until the server is shut down, then ends the work in the background and gives the database free.
    pub async fn serve(self) -> Result<()> {
        let served = self.kernoid.serve(self.router(), self.shutdown.clone()).await;
        self.stop().await?;
        Ok(served?)
    }

    /// Ends the work in the background and gives the database free.
    pub async fn stop(&self) -> Result<()> {
        self.shutdown.cancel();
        self.organisations.close().await?;
        self.lease.give_back().await
    }
}

/// Runs the server of a file of settings until the process is told to stop.
pub async fn run(settings: &Path) -> Result<()> {
    let settings = Settings::load(settings)?;
    let log = &settings.kernoid.log;
    let filter = kernoid_config::log::Filter::from_setting_or_env(log.filter.as_deref())?;
    kernoid_config::log::init(filter, log.format, None::<()>)?;
    let shutdown = CancellationToken::new();
    let told = shutdown.clone();
    tokio::spawn(async move {
        kernoid_config::serve::shutdown_signal().await;
        told.cancel();
    });
    let url = format!("{}{PATH}/", settings.public_url);
    let server = Server::start(settings, shutdown).await?;
    tracing::info!(url, "aktujo is ready");
    server.serve().await
}

/// The stores with every table made: kernoid's and aktujo's, in one schema.
async fn prepare(settings: &Settings) -> Result<Stores> {
    let database = &settings.kernoid.database;
    let owner = kernoid_store::connect_owner(database).await?;
    if let Some(schema) = &database.schema {
        // Whoever runs the database may have made it, for a role that makes none.
        let there = sqlx::query_scalar("SELECT to_regnamespace($1) IS NOT NULL").bind(schema);
        if !there.fetch_one(&owner).await? {
            // kernoid's configuration takes only lower-case letters, digits and _.
            let make = format!("CREATE SCHEMA IF NOT EXISTS \"{schema}\"");
            sqlx::query(sqlx::AssertSqlSafe(make)).execute(&owner).await?;
        }
    }
    let separated = kernoid_store::migrate(database).await?;
    let own = kernoid_db::postgres::PostgresDb::new(owner.clone());
    kernoid_db::Db::from(owner.clone()).migrate(tables::part()).await?;
    if separated {
        let role = kernoid_store::runtime_role(database)?;
        own.grant(tables::part(), &role).await?;
    }
    owner.close().await;
    Ok(Stores::open(Arc::new(settings.kernoid.clone())).await?)
}
