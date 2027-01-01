// SPDX-License-Identifier: AGPL-3.0-or-later
//! The organisations of a server, each with a node of its own: its spaces, their keys, their state in memory, and what
//! works on them in the background.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use aktujo_api::{Background, LinkRules as _, Shared};
use aktujo_service::{AppError, FileKeys, KeyStore, Reader, SpaceId, SpaceRules, Syncer, Worker, Workspace};
use kernoid_accounts::Identity;
use kernoid_blob::objects::FolderObjects;
use kernoid_crypt::seal::Key;
use kernoid_db::{Adapter, Db, Object, op::is, postgres::PostgresDb};
use kernoid_platform::privacy::kernoid_privacy::holder::Subject;
use kernoid_relay::{
    Founder, Relay,
    node::{InProcess, Node, OnlyInProcess},
};
use kernoid_server::stores::Stores;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{Result, ServerError, Settings, guests, lease::Lease, signing_in::is_active, tables};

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
    pub(crate) db: Db,
    pub(crate) runtime: Handle,
    pub(crate) relay: Relay,
    pub(crate) founder: Founder,
    relay_url: String,
    workspace: Arc<Mutex<Workspace>>,
    worker: Arc<Worker>,
    syncer: Arc<Syncer>,
    api: Shared,
    /// The rules for guest links, where kernoid administers.
    pub(crate) rules: Option<Arc<guests::Rules>>,
}

impl Organisation {
    /// As who signs people in calls it: the id of kernoid's tenant, or what a provider names.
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

    /// Ends the work in the background; what is being read is read to its end. On a thread that may block: it waits for
    /// others, which wait for the database.
    fn stop(&self) {
        self.syncer.stop();
        self.worker.stop();
    }

    /// What the API works with, for nobody yet.
    pub(crate) fn api(&self) -> &Shared {
        &self.api
    }

    /// The workspace as the server itself – also after a thread panicked while holding it: every command leaves it whole
    /// or not at all. Like everything about a node on a thread that may block, never on a worker of the runtime.
    pub fn lock(&self) -> MutexGuard<'_, Workspace> {
        self.workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The rules of the administration for guest links in a space, as they are now – for
    /// [`Workspace::make_link`] and [`Workspace::guest`]. Not while the workspace is locked: it waits for the database.
    pub fn link_rules(&self, space: &SpaceId) -> Result<SpaceRules> {
        let Some(rules) = &self.rules else { return Ok(SpaceRules::none()) };
        rules.at(space).map_err(|error| ServerError::Node(format!("the rules for links: {error}")))
    }

    /// Founds a space, at the server's own relay.
    pub fn found_space(&self, name: &str) -> std::result::Result<SpaceId, AppError> {
        self.lock().found_at(name, &self.relay_url)
    }
}

/// What the organisations stand on.
#[derive(Debug, Clone)]
pub(crate) enum Ground {
    /// kernoid's stores, with its accounts, and the same database as aktujo writes it.
    Kernoid(Box<Stores>, Identity, Db),
    /// A folder; the accounts are elsewhere.
    Folder(Db, Arc<FolderObjects>),
}

impl Ground {
    /// Takes the database for this process: what aktujo writes in it from here on, only this process writes.
    pub(crate) async fn kernoid(stores: Stores, shutdown: CancellationToken) -> Result<(Self, Lease)> {
        let identity = stores.identity();
        let (db, lease) = held(Arc::new(PostgresDb::new(stores.db.clone())), shutdown).await?;
        Ok((Ground::Kernoid(Box::new(stores), identity, db), lease))
    }

    /// The same for a folder.
    pub(crate) async fn folder(
        adapter: Arc<dyn Adapter>,
        objects: Arc<FolderObjects>,
        shutdown: CancellationToken,
    ) -> Result<(Self, Lease)> {
        let (db, lease) = held(adapter, shutdown).await?;
        Ok((Ground::Folder(db, objects), lease))
    }

    pub(crate) fn db(&self) -> Db {
        match self {
            Ground::Kernoid(_, _, db) | Ground::Folder(db, _) => db.clone(),
        }
    }

    /// The relay the spaces of a founder are kept at: one for each, on the same tables.
    pub(crate) fn relay(&self, founder: Founder) -> Relay {
        let (schemes, founders) = ([SCHEME.to_owned()], Arc::new(OnlyInProcess(founder)));
        match self {
            // On kernoid's own pool, which is not fenced: this relay is made for several processes, and refuses what does
            // not follow on what it has.
            Ground::Kernoid(stores, ..) => {
                Relay::new(stores.db.clone(), stores.blobs.clone(), &schemes, None, founders)
            }
            Ground::Folder(db, objects) => {
                Relay::alone(db.clone(), &schemes, None, founders).with_blobs(objects.clone())
            }
        }
    }
}

async fn held(adapter: Arc<dyn Adapter>, shutdown: CancellationToken) -> Result<(Db, Lease)> {
    let lease = Lease::take(Db::new(adapter.clone()), shutdown).await?;
    Ok((lease.fence(adapter), lease))
}

/// The organisations that are open, and what is needed to open one.
#[derive(Debug)]
pub struct Organisations {
    db: Db,
    ground: Ground,
    origin: String,
    key: Key,
    reader: Arc<Reader>,
    runtime: Handle,
    /// `None` once the server stops: nothing is opened any more.
    open: tokio::sync::Mutex<Option<BTreeMap<String, Arc<Organisation>>>>,
}

impl Organisations {
    pub(crate) async fn new(settings: &Settings, ground: Ground, reader: Option<Arc<Reader>>) -> Result<Self> {
        let db = ground.db();
        let known = db.count(tables::organisations().all(), 1).await? > 0;
        let key = key(settings, known)?;
        let reader = match reader {
            Some(reader) => reader,
            None => Arc::new(tokio::task::spawn_blocking(Reader::in_process).await??),
        };
        Ok(Self {
            db,
            ground,
            origin: settings.public_url.clone(),
            key,
            reader,
            runtime: Handle::current(),
            open: tokio::sync::Mutex::new(Some(BTreeMap::new())),
        })
    }

    /// The database of the server: kernoid's tables, aktujo's and those of the program built on it
    /// ([`Program::tables`](crate::Program::tables)).
    pub fn db(&self) -> &Db {
        &self.db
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
        self.open_in(open, name, founder).await
    }

    /// The organisation of a tenant, if it has been here. One that is being removed is not made again.
    pub async fn known(&self, name: &str) -> Result<Option<Arc<Organisation>>> {
        let mut open = self.open.lock().await;
        let Some(open) = open.as_mut() else { return Err(ServerError::Node("the server is stopping".into())) };
        let Some(founder) = self.founded(name).await? else { return Ok(None) };
        if let Some(organisation) = open.get(name) {
            return Ok(Some(organisation.clone()));
        }
        self.open_in(open, name, founder).await.map(Some)
    }

    /// Opens an organisation and keeps it among those that are open.
    async fn open_in(
        &self,
        open: &mut BTreeMap<String, Arc<Organisation>>,
        name: &str,
        founder: Founder,
    ) -> Result<Arc<Organisation>> {
        let organisation = Arc::new(self.open(name, founder).await?);
        open.insert(name.to_owned(), organisation.clone());
        Ok(organisation)
    }

    /// The organisation whose guest links are answered below `tenant`: it has been here, and is not deactivated.
    pub(crate) async fn with_guests(&self, tenant: &str) -> Result<Option<Arc<Organisation>>> {
        // One spelling only.
        let Some(tenant) = tenant.parse::<Uuid>().ok().filter(|id| id.to_string() == tenant) else { return Ok(None) };
        let found = self.db.find(tables::organisations().by("tenant").when(is("tenant", tenant))).await?;
        let Some(row) = found.into_iter().next() else { return Ok(None) };
        if let Ground::Kernoid(_, identity, _) = &self.ground
            && !is_active(identity, tenant).await?
        {
            return Ok(None);
        }
        self.known(&row.get::<String>("organisation")?).await
    }

    /// Whether an account founds the spaces of its organisation.
    pub(crate) async fn founded_by(&self, account: &Subject) -> Result<bool> {
        let row = self.db.get(tables::organisations().at([account.owner.as_str()])).await?;
        Ok(row.map(|row| row.get::<Uuid>("founder")).transpose()?.is_some_and(|id| id.to_string() == account.id))
    }

    /// Removes an organisation with all its spaces, here and at the relay.
    pub(crate) async fn remove(&self, name: &str) -> Result<()> {
        let Some(organisation) = self.known(name).await? else { return Ok(()) };
        let gone = organisation.clone();
        tokio::task::spawn_blocking(move || {
            let spaces = gone.lock().spaces()?;
            spaces.iter().try_for_each(|space| gone.remove_space(&space.id))
        })
        .await??;
        // With those the node had forgotten before the relay was told; and with who was in them.
        for space in organisation.relay.spaces(organisation.founder.tenant).await? {
            organisation.relay.remove_space(organisation.founder.tenant, &space.space).await?;
        }
        self.db.remove(tables::organisations().at([name])).await?;
        let mut open = self.open.lock().await;
        let closed = open.as_mut().and_then(|open| open.remove(name));
        drop(closed);
        tokio::task::spawn_blocking(move || organisation.stop()).await?;
        Ok(())
    }

    /// Who founds an organisation's spaces at the relay: a service account, since a space goes with the account of its
    /// founder.
    async fn founder(&self, name: &str) -> Result<Founder> {
        if let Some(founder) = self.founded(name).await? {
            return Ok(founder);
        }
        let (tenant, account) = match &self.ground {
            Ground::Kernoid(_, identity, _) => {
                let tenant = name.parse().map_err(|_| ServerError::Node(format!("{name:?} is no tenant")))?;
                (tenant, identity.add_service(tenant, SERVICE, SERVICE).await?)
            }
            // Nobody but the relay asks for them.
            Ground::Folder(..) => (Uuid::new_v4(), Uuid::new_v4()),
        };
        let row = Object::new().set("organisation", name).set("tenant", tenant).set("founder", account);
        self.db.insert(tables::organisations(), row).await?;
        Ok(Founder { tenant, account })
    }

    /// The founder of an organisation that has been here.
    async fn founded(&self, name: &str) -> Result<Option<Founder>> {
        let Some(row) = self.db.get(tables::organisations().at([name])).await? else { return Ok(None) };
        Ok(Some(Founder { tenant: row.get("tenant")?, account: row.get("founder")? }))
    }

    async fn open(&self, name: &str, founder: Founder) -> Result<Organisation> {
        let relay = self.ground.relay(founder);
        let transport = Arc::new(InProcess::new(relay.clone(), &self.origin, self.runtime.clone()));
        let node = Node::new(self.db.clone(), &founder.tenant.to_string(), self.key.clone(), self.runtime.clone())
            .map_err(|error| ServerError::Node(error.to_string()))?;
        let rules = match &self.ground {
            Ground::Kernoid(_, identity, _) => Some(Arc::new(guests::Rules {
                identity: identity.clone(),
                tenant: founder.tenant,
                runtime: self.runtime.clone(),
            })),
            Ground::Folder(..) => None,
        };
        let reader = self.reader.clone();
        let relay_url = format!("{}/relay/{SCHEME}", self.origin);
        let (name, db, runtime) = (name.to_owned(), self.db.clone(), self.runtime.clone());
        let opened = tokio::task::spawn_blocking(move || {
            let workspace = Arc::new(Mutex::new(Workspace::on_server(Box::new(node), transport, DEVICE)?));
            let ocr = reader.ocr();
            let worker = Arc::new(Worker::start(workspace.clone(), reader.clone()));
            let syncer = Arc::new(Syncer::start(workspace.clone(), Some(worker.clone()), SYNC_EVERY));
            let background =
                Background { worker: Some(worker.clone()), syncer: Some(syncer.clone()), watcher: None, ocr };
            let mut api = Shared::new(workspace.clone(), background)
                .with_titles(reader)
                .with_links_below(&guests::path(&founder.tenant.to_string()));
            if let Some(rules) = &rules {
                api = api.with_rules(rules.clone());
            }
            let organisation =
                Organisation { name, db, runtime, relay, founder, relay_url, workspace, worker, syncer, api, rules };
            Ok::<_, AppError>(organisation)
        });
        Ok(opened.await??)
    }

    /// Ends the work in the background; what is being read is read to its end.
    pub(crate) async fn close(&self) -> Result<()> {
        let open = self.open.lock().await.take();
        // Told to and not only dropped: an answer under way may still hold one.
        tokio::task::spawn_blocking(move || open.iter().flat_map(BTreeMap::values).for_each(|one| one.stop())).await?;
        Ok(())
    }
}

/// The server's key. A new one is made only for a server that keeps nothing yet: with another, nothing it has opens.
fn key(settings: &Settings, known: bool) -> Result<Key> {
    let keys = FileKeys::new(&settings.key_file);
    let failed = |error: aktujo_service::KeyError| ServerError::Key(error.to_string());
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Today the server does not show its relay to devices. Where it will, they take part in its spaces and bring none.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_device_founds_a_space_at_the_servers_relay() {
        let folder = std::env::temp_dir().join(format!("aktujo-relay-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        let db = Db::from(kernoid_db::sqlite::SqliteDb::in_memory().await.unwrap());
        kernoid_relay::migrate(&db).await.unwrap();
        let founder = Founder { tenant: Uuid::new_v4(), account: Uuid::new_v4() };
        let relay = Ground::Folder(db, Arc::new(FolderObjects::open(&folder).unwrap())).relay(founder);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/relay/{SCHEME}", listener.local_addr().unwrap());
        let app = kernoid_relay::router(relay.clone());
        let serving = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let device = tokio::task::spawn_blocking(move || {
            let mut device = Workspace::in_memory("laptop").unwrap();
            let space = device.found_space("From a device").unwrap();
            for key in [None, Some("a key")] {
                let refused = device.start_sync(&space, &url, key).unwrap_err().to_string();
                assert!(refused.contains("founded by its own server"), "{refused}");
            }
        });
        device.await.unwrap();
        assert!(relay.spaces(founder.tenant).await.unwrap().is_empty());
        serving.abort();
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
