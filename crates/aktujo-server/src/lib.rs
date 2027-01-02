// SPDX-License-Identifier: AGPL-3.0-or-later
//! The server mode of aktujo (`docs/rfc/0011-servers-and-accounts.md`): many people, each through their browser, in
//! organisations with accounts and spaces.
//!
//! Accounts, organisations and sign-in are kernoid's, built in ([`kernoid_server::embedded`]), or those of an OpenID
//! provider ([`Provider`]); then the server keeps everything in one folder. aktujo has for each
//! organisation one node ([`Organisation`]) that holds every key of its spaces, answers for whoever asks, and writes
//! what they do in their name. A server is one process on one database ([`Server::start`]).
//!
//! Another program can be built on it, with routes, tables, jobs and a web app of its own: [`Program`].

mod api;
mod caller;
mod fence;
mod guests;
mod holder;
mod lease;
mod organisations;
mod persons;
mod program;
mod provider;
mod settings;
mod setup;
mod signing_in;
mod tables;
mod waiting;

use std::{path::Path, sync::Arc};

use axum::{Extension, Router, response::Redirect, routing::get};
use kernoid_config::Config;
use kernoid_db::Part;
use kernoid_relay::Founder;
use kernoid_server::embedded::{self, Embedded};
use kernoid_server::stores::Stores;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{caller::Asking, organisations::Ground, signing_in::SigningIn};

pub use api::{AddedPerson, ErasureView, NewAccount, PATH, description, openapi};
pub use caller::Caller;
pub use kernoid_server::embedded::{Brand, BrandError};
pub use organisations::{Organisation, Organisations};
pub use persons::{Account, Left, Waiting};
pub use program::Program;
pub use settings::{Accounts, Http, Log, Provided, Provider, Settings, SettingsError};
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
    Workspace(#[from] aktujo_service::AppError),
    #[error("the account is in this space already")]
    Already,
    /// None of the accounts was added to a space: these were refused, by their place in the list, each with why.
    #[error("{} of the accounts cannot be added; the first, number {}: {}", .0.len(), .0[0].0 + 1, .0[0].1)]
    NotAdded(Vec<(usize, ServerError)>),
    #[error("the store of the spaces: {0}")]
    Node(String),
    #[error("the server's key: {0}")]
    Key(String),
    #[error("another aktujo works on this database – a server is one process; it was waited for {0} seconds")]
    Taken(u64),
    /// The server ended by itself. Started again, it waits for the database, and goes on.
    #[error(
        "the database was lost to another process, or did not answer in time: the server ended, to be started again"
    )]
    Lost,
    #[error("log.filter: {0}")]
    LogFilter(#[from] kernoid_runtime::logging::FilterError),
    #[error("[provider]: {0}")]
    Provider(#[from] kernoid_auth::relying::AuthError),
    #[error("the folder {0}: {1}")]
    Folder(String, String),
    #[error("listening: {0}")]
    Listen(String),
    #[error("the accounts are at the provider of [provider]: there is nothing to set up here")]
    Elsewhere,
    #[error("the program built on aktujo: {0}")]
    Program(String),
    #[error("the log: {0}")]
    Log(#[from] kernoid_runtime::logging::InitError),
    #[error("serving: {0}")]
    Serve(#[from] kernoid_server::ServeError),
    #[error("a task of the server stopped: {0}")]
    Task(#[from] tokio::task::JoinError),
}

impl From<aktujo_service::NotAdded> for ServerError {
    fn from(refused: aktujo_service::NotAdded) -> Self {
        match refused {
            aktujo_service::NotAdded::Persons(refused) => {
                ServerError::NotAdded(refused.into_iter().map(|(place, error)| (place, error.into())).collect())
            }
            aktujo_service::NotAdded::Space(error) => error.into(),
        }
    }
}

/// Where aktujo's own web app is.
const HOME: &str = "/aktujo/";

pub type Result<T> = std::result::Result<T, ServerError>;

/// Who signs people in and listens.
#[derive(Debug, Clone)]
enum Front {
    Kernoid(Box<Embedded>),
    Provider(Box<provider::Front>),
}

/// The server, running: its accounts, its organisations and their work in the background.
#[derive(Debug, Clone)]
pub struct Server {
    front: Front,
    organisations: Arc<Organisations>,
    /// Where the web app of the program built on this server is; none: aktujo's is served.
    home: Option<Arc<str>>,
    /// Whether everyone who is signed in may found spaces, or administrators only.
    own_spaces: bool,
    guest_files: aktujo_api::OtherFiles,
    lease: Arc<lease::Lease>,
    shutdown: CancellationToken,
}

impl Server {
    /// Makes or updates the tables, takes the database for this process, opens every organisation and starts what runs
    /// in the background – until `shutdown`, which the server also calls itself when it loses the database to another
    /// process, or cannot reach it for too long. [`serve`](Self::serve) then ends with [`ServerError::Lost`].
    pub async fn start(settings: Settings, shutdown: CancellationToken) -> Result<Self> {
        Self::start_with(settings, Program::new(), shutdown).await
    }

    /// As [`start`](Self::start), with what the `program` built on this server gives.
    pub async fn start_with(settings: Settings, program: Program, shutdown: CancellationToken) -> Result<Self> {
        program.check(&settings)?;
        if let Some(said) = &settings.unknown_guest_files {
            tracing::warn!(%said, "guest_files is one of refuse, download, show: files of guest links are refused");
        }
        let Program { tables, jobs, holders, reader, home, brand, in_process: _, without_own_spaces } = program;
        let (ground, lease) = match &settings.accounts {
            Accounts::Kernoid(config) => Ground::kernoid(prepare(config, &tables).await?, shutdown.clone()).await?,
            Accounts::Provider(provided) => {
                let (sqlite, objects) = provider::open(&provided.data).await?;
                for part in tables {
                    kernoid_db::Db::from(sqlite.clone()).migrate(part).await?;
                }
                Ground::folder(Arc::new(sqlite), objects, shutdown.clone()).await?
            }
        };
        let lease = Arc::new(lease);
        let started = async {
            let organisations = Arc::new(Organisations::new(&settings, ground.clone(), reader).await?);
            let front = match (&settings.accounts, &ground) {
                (Accounts::Kernoid(config), Ground::Kernoid(_, identity, _)) => {
                    // Whoever was erased since the backup that was restored is erased again in there: the
                    // organisations are there before.
                    let holder = holder::Accounts { organisations: organisations.clone(), identity: identity.clone() };
                    let mut program = embedded::Program::new();
                    if let Some(brand) = brand {
                        program = program.brand(brand);
                    }
                    for make in jobs {
                        program = program.jobs(make(&organisations));
                    }
                    // Before aktujo's, which forgets who the account is in the spaces.
                    for make in holders {
                        program = program.holder(make(&organisations));
                    }
                    let program = program.holder(Arc::new(holder));
                    let kernoid = Embedded::start_with((**config).clone(), program, shutdown.clone()).await?;
                    Front::Kernoid(Box::new(kernoid))
                }
                (Accounts::Provider(provided), _) => {
                    let front = provider::Front::new(provided, &settings.public_url, ground.db())?;
                    // What it removes is of every organisation; it founds nothing.
                    let relay = ground.relay(Founder { tenant: Uuid::nil(), account: Uuid::nil() });
                    tokio::spawn(front.clone().clean_up(relay, shutdown.clone()));
                    Front::Provider(Box::new(front))
                }
                (Accounts::Kernoid(_), Ground::Folder(..)) => unreachable!("made from the same settings above"),
            };
            organisations.open_all().await?;
            Ok((front, organisations))
        };
        match started.await {
            Ok((front, organisations)) => {
                let (home, own_spaces) = (home.map(Into::into), !without_own_spaces);
                Ok(Self { front, organisations, home, own_spaces, guest_files: settings.guest_files, lease, shutdown })
            }
            Err(error) => {
                shutdown.cancel();
                lease.give_back().await?;
                Err(error)
            }
        }
    }

    /// kernoid's identity in this process – who is logged in, its routes, its queue –, if the accounts are here.
    pub fn kernoid(&self) -> Option<&Embedded> {
        match &self.front {
            Front::Kernoid(kernoid) => Some(kernoid),
            Front::Provider(_) => None,
        }
    }

    pub fn organisations(&self) -> &Arc<Organisations> {
        &self.organisations
    }

    /// Everything the server answers.
    pub fn router(&self) -> Router {
        self.router_with(Router::new(), Router::new())
    }

    /// As [`router`](Self::router), with the routes of the program built on this server. A handler that takes a
    /// [`Caller`] answers whoever is signed in, and nobody else; one without is open to all. `quick` are those answered
    /// soon, within the bounds of kernoid's own: 2 MiB, 30 seconds. `transfers` have neither bound: they set their own,
    /// and take the [`Caller`] before the body. Everything below [`PATH`] is aktujo's, and kernoid's paths are its own;
    /// a route that is there already panics.
    pub fn router_with(&self, quick: Router, transfers: Router) -> Router {
        let signing_in = match &self.front {
            Front::Kernoid(kernoid) => SigningIn::Kernoid(Box::new(kernoid.state().clone())),
            Front::Provider(front) => SigningIn::Provider(Box::new(front.signing_in())),
        };
        let asking = Asking { signing_in, organisations: self.organisations.clone(), own_spaces: self.own_spaces };
        let home = self.home.as_deref();
        let (api_quick, api_transfers) = api::routes(&asking, home);
        let quick = quick.layer(Extension(asking.clone())).merge(api_quick);
        let quick = quick.merge(guests::routes(self.organisations.clone(), self.guest_files));
        let transfers = transfers.layer(Extension(asking)).merge(api_transfers);
        match (&self.front, home) {
            (Front::Kernoid(kernoid), None) => kernoid.router_with(quick, transfers),
            (Front::Kernoid(kernoid), Some(home)) => {
                let home = Redirect::temporary(home);
                kernoid.router_with(quick.route("/", get(async move || home)), transfers)
            }
            (Front::Provider(front), home) => front.router(home.unwrap_or(HOME), quick, transfers),
        }
    }

    /// Serves until the server is shut down, then ends the work in the background and gives the database free. If nobody
    /// told it to stop and it lost the database, that is [`ServerError::Lost`]: whoever runs the program is to start it
    /// again, so it has to end with an error.
    pub async fn serve(self) -> Result<()> {
        let app = self.router();
        self.serve_app(app).await
    }

    /// As [`serve`](Self::serve), with what [`router_with`](Self::router_with) returned.
    pub async fn serve_app(self, app: Router) -> Result<()> {
        let served = match &self.front {
            Front::Kernoid(kernoid) => kernoid.serve(app, self.shutdown.clone()).await.map_err(ServerError::from),
            Front::Provider(front) => front.serve(app, self.shutdown.clone()).await,
        };
        let stopped = self.stop().await;
        if self.lease.is_lost() {
            if let Err(error) = stopped {
                tracing::warn!(%error, "what the server still had to do");
            }
            return Err(ServerError::Lost);
        }
        stopped?;
        served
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
    run_with(settings, Program::new(), |_| (Router::new(), Router::new())).await
}

/// As [`run`], for a `program` built on the server, with its `routes` as [`Server::router_with`] takes them.
pub async fn run_with(
    settings: &Path,
    program: Program,
    routes: impl FnOnce(&Server) -> (Router, Router),
) -> Result<()> {
    let settings = Settings::load(settings)?;
    let (filter, format) = match &settings.accounts {
        Accounts::Kernoid(config) => (&config.log.filter, config.log.format),
        Accounts::Provider(provided) => (&provided.log.filter, provided.log.format),
    };
    let filter = kernoid_runtime::logging::Filter::from_setting_or_env(filter.as_deref())?;
    kernoid_runtime::logging::init(filter, format, None::<()>)?;
    let shutdown = CancellationToken::new();
    let told = shutdown.clone();
    tokio::spawn(async move {
        kernoid_runtime::serve::shutdown_signal().await;
        told.cancel();
    });
    let url = format!("{}{}", settings.public_url, program.home.as_deref().unwrap_or(HOME));
    if let Some((memory, needs)) = aktujo_service::short_of_memory() {
        let [memory, needs] = [memory, needs].map(|bytes| bytes >> 20);
        tracing::warn!("{memory} MiB of memory are little to read files with; the server should have {needs} MiB");
    }
    let server = Server::start_with(settings, program, shutdown).await?;
    let (quick, transfers) = routes(&server);
    let app = server.router_with(quick, transfers);
    tracing::info!(url, "aktujo is ready");
    server.serve_app(app).await
}

/// The stores with every table made: kernoid's, aktujo's and those of the `program` built on it, in one schema.
async fn prepare(config: &Config, program: &[&Part]) -> Result<Stores> {
    let database = &config.database;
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
    let role = if separated { Some(kernoid_store::runtime_role(database)?) } else { None };
    for part in [tables::part()].into_iter().chain(program.iter().copied()) {
        kernoid_db::Db::from(owner.clone()).migrate(part).await?;
        if let Some(role) = &role {
            own.grant(part, role).await?;
        }
    }
    owner.close().await;
    Ok(Stores::open(Arc::new(config.clone())).await?)
}
