// SPDX-License-Identifier: AGPL-3.0-or-later
//! The organisations of a server, each with a node of its own: its spaces, their keys, their state in memory, and what
//! works on them in the background.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use aktujo_sdk::{AppError, FileKeys, KeyStore, Reader, SpaceId, Syncer, Worker, Workspace};
use kernoid_accounts::Identity;
use kernoid_crypt::seal::Key;
use kernoid_db::{Db, Object};
use kernoid_relay::{
    Founder, Relay,
    node::{InProcess, Node, OnlyInProcess},
};
use kernoid_server::stores::Stores;
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::{Result, ServerError, Settings, tables};

/// The scheme of aktujo's spaces at a relay, and the path below which it is reached.
const SCHEME: &str = "aktujo";
/// The name of the device a node writes as.
const DEVICE: &str = "server";
/// Whose accounts found the spaces, and who made them: aktujo's server.
const SERVICE: &str = "aktujo";
/// How often keys due and what stayed behind go to the relay, besides after every change.
const SYNC_EVERY: Duration = Duration::from_secs(60);

/// One organisation: the workspace of its node, shared by all who ask, and what runs beside.
#[derive(Debug)]
pub struct Organisation {
    name: String,
    relay_url: String,
    workspace: Arc<Mutex<Workspace>>,
    worker: Arc<Worker>,
    syncer: Arc<Syncer>,
}

impl Organisation {
    /// As who signs people in calls it: the id of kernoid's tenant.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn workspace(&self) -> &Arc<Mutex<Workspace>> {
        &self.workspace
    }

    pub fn worker(&self) -> &Arc<Worker> {
        &self.worker
    }

    pub fn syncer(&self) -> &Arc<Syncer> {
        &self.syncer
    }

    /// The workspace as the server itself – also after a thread panicked while holding it: every command leaves it whole
    /// or not at all. Like everything about a node on a thread that may block, never on a worker of the runtime.
    pub fn lock(&self) -> MutexGuard<'_, Workspace> {
        self.workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Founds a space, at the server's own relay.
    pub fn found_space(&self, name: &str) -> std::result::Result<SpaceId, AppError> {
        self.lock().found_at(name, &self.relay_url)
    }
}

/// The organisations that are open, and what is needed to open one.
#[derive(Debug)]
pub struct Organisations {
    db: Db,
    stores: Stores,
    identity: Identity,
    origin: String,
    key: Key,
    reader: Arc<Reader>,
    runtime: Handle,
    /// `None` once the server stops: nothing is opened any more.
    open: tokio::sync::Mutex<Option<BTreeMap<String, Arc<Organisation>>>>,
}

impl Organisations {
    pub(crate) async fn new(settings: &Settings, stores: &Stores) -> Result<Self> {
        let db: Db = stores.db.clone().into();
        let known = db.count(tables::organisations().all(), 1).await? > 0;
        let key = key(settings, known)?;
        let reader = tokio::task::spawn_blocking(Reader::builtin).await??;
        Ok(Self {
            db,
            identity: stores.identity(),
            stores: stores.clone(),
            origin: settings.public_url.clone(),
            key,
            reader: Arc::new(reader),
            runtime: Handle::current(),
            open: tokio::sync::Mutex::new(Some(BTreeMap::new())),
        })
    }

    /// Opens every organisation that has been here, so that its work goes on without anyone asking.
    pub(crate) async fn open_all(&self) -> Result<()> {
        for row in self.db.find(tables::organisations().all()).await? {
            self.get(&row.get::<String>("organisation")?).await?;
        }
        Ok(())
    }

    /// The organisation of a tenant, opened if it is not yet – and made, with an account that founds its spaces, when
    /// it is asked for the first time.
    pub async fn get(&self, name: &str) -> Result<Arc<Organisation>> {
        // One at a time: a node is opened once.
        let mut open = self.open.lock().await;
        let Some(open) = open.as_mut() else { return Err(ServerError::Node("the server is stopping".into())) };
        if let Some(organisation) = open.get(name) {
            return Ok(organisation.clone());
        }
        let founder = self.founder(name).await?;
        let organisation = Arc::new(self.open(name, founder).await?);
        open.insert(name.to_owned(), organisation.clone());
        Ok(organisation)
    }

    /// Who founds an organisation's spaces at the relay: a service account, since a space goes with the account of its
    /// founder.
    async fn founder(&self, name: &str) -> Result<Founder> {
        if let Some(row) = self.db.get(tables::organisations().at([name])).await? {
            return Ok(Founder { tenant: row.get("tenant")?, account: row.get("founder")? });
        }
        let tenant: Uuid = name.parse().map_err(|_| ServerError::Node(format!("{name:?} is no tenant")))?;
        let account = self.identity.add_service(tenant, SERVICE, SERVICE).await?;
        let row = Object::new().set("organisation", name).set("tenant", tenant).set("founder", account);
        self.db.insert(tables::organisations(), row).await?;
        Ok(Founder { tenant, account })
    }

    async fn open(&self, name: &str, founder: Founder) -> Result<Organisation> {
        let relay = Relay::new(
            self.stores.db.clone(),
            self.stores.blobs.clone(),
            &[SCHEME.to_owned()],
            None,
            Arc::new(OnlyInProcess(founder)),
        );
        let transport = Arc::new(InProcess::new(relay, &self.origin, self.runtime.clone()));
        let node = Node::new(self.db.clone(), &founder.tenant.to_string(), self.key.clone(), self.runtime.clone())
            .map_err(|error| ServerError::Node(error.to_string()))?;
        let reader = self.reader.clone();
        let relay_url = format!("{}/relay/{SCHEME}", self.origin);
        let name = name.to_owned();
        let opened = tokio::task::spawn_blocking(move || {
            let workspace = Arc::new(Mutex::new(Workspace::on_server(Box::new(node), transport, DEVICE)?));
            let worker = Arc::new(Worker::start(workspace.clone(), reader));
            let syncer = Arc::new(Syncer::start(workspace.clone(), Some(worker.clone()), SYNC_EVERY));
            Ok::<_, AppError>(Organisation { name, relay_url, workspace, worker, syncer })
        });
        Ok(opened.await??)
    }

    /// Ends the work in the background; what is being read is read to its end.
    pub(crate) async fn close(&self) -> Result<()> {
        let open = self.open.lock().await.take();
        // Dropping them waits for their threads, which wait for the database: not on a worker of the runtime.
        tokio::task::spawn_blocking(move || drop(open)).await?;
        Ok(())
    }
}

/// The server's key. A new one is made only for a server that keeps nothing yet: with another, nothing it has opens.
fn key(settings: &Settings, known: bool) -> Result<Key> {
    let keys = FileKeys::new(&settings.key_file);
    let failed = |error: aktujo_sdk::KeyError| ServerError::Key(error.to_string());
    if let Some(secret) = keys.get("").map_err(failed)? {
        return Ok(Key::from_bytes(secret));
    }
    let file = settings.key_file.display();
    if known {
        return Err(ServerError::Key(format!("{file} is not there, and without it nothing of the spaces opens")));
    }
    let secret = Key::random().map_err(|error| ServerError::Key(error.to_string()))?;
    keys.set("", secret.as_bytes()).map_err(failed)?;
    tracing::info!("made the server's key in {file}: keep a copy apart from the database");
    Ok(secret)
}
