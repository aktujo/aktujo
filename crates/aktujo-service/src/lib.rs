// SPDX-License-Identifier: MIT
//! The workspace of aktujo: every command and query. The terminal interface, the API and the command line work
//! through it only – never with the store or the domain on their own.
//!
//! A workspace is one data folder on one device (`docs/rfc/0004-archive-0.1.md`): its spaces with their documents,
//! kept as kernoid's spaces of streams (`docs/rfc/0012-on-kernoid.md`) – the space stream with its name and kinds, one
//! stream per document – in a database encrypted with SQLCipher, the originals sealed with their stream's key in a
//! folder beside it, the key in the key store of the operating system. A space lives on the device first; it can be
//! brought to a relay later and shared with other people's devices, and what is written offline waits until then.
//!
//! The state of each space is folded from its streams when the workspace opens; after a change, only what changed is
//! folded again (`changes`). So is the full-text index ([`Workspace::search`]) kept beside the events,
//! in the same database. Text is read in the background ([`Worker`]): with OCR and its models built
//! in, with the feature `ocr`; without it, from text layers only (`aktujo-minimal`).

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    ops::DerefMut,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use aktujo_core::doc::{DocumentEvent, Documents, KindError, KindEvent, KindSkipped, Kinds, Skipped, ValueError};
use aktujo_core::{
    AccessError, DomainError, OriginalEvent, PERSON_KINDS, PersonEvent, SPACE_KINDS, SpaceEvent, device_name,
    space_name, title_of_file,
};
use kernoid_blob::{BlobError, Blobs, FolderBlobs, MemoryBlobs};
use kernoid_core::log::{DeviceId, Hlc, Log};
pub use kernoid_crypt::stream::{PersonId, StreamId};
use kernoid_crypt::{RecoveryCode, stream::Roster};
use kernoid_spaces::{
    SyncError, now_ms,
    store::Store as EventStore,
    store::streams::{Parent, StreamBackend},
    streams::{PART, Streams},
    transport::{Transport, default_transport},
};
use serde::{Deserialize, Serialize};

use changes::{Parts, Sort};
use courier::{Courier, Sealed};
use kept::Kept;
use reading::Texts;

mod access;
mod acting;
mod apart;
mod background;
mod catalog;
mod changes;
mod changing;
mod courier;
mod exporting;
mod folders;
mod guests;
mod held;
mod importing;
#[cfg(feature = "scan")]
mod improving;
mod kept;
mod keys;
mod locks;
#[cfg(feature = "ocr")]
mod models;
mod reading;
mod rules;
mod search;
mod sharing;
mod syncing;
mod watching;

pub use acting::{Acting, NewPerson, NotAdded, Persons};
pub use aktujo_core::doc::{
    Conflict, Document, DocumentId, FieldDef, FieldType, Find, Held, Kind, Lock, Original, Reading, Revision,
    TemplateRef, Value, Version, Weighted,
};
pub use aktujo_core::{
    ADMIN, Audience, CRYPT_DOMAIN, FolderSettings, GUEST, Grant, LockRule, Offer, Owner, Owners, RetentionRule, Right,
    Role, SERVER, Scope, Shows, Since, SpaceSettings, To, USER, day_of, kind_id,
};
pub use aktujo_extract::{Extraction, Line, Method, Page};
pub use apart::{short_of_memory, work_apart, works_apart};
pub use catalog::{
    Catalog, Choice, DEFAULT_SOURCE, Entry, ListedKind, OFFICIAL_AUTHOR, Origin as TemplateOrigin, Plan, Planned,
    Source, SourceInfo, Standing, Step, Template, fetch_catalog, fetch_template, source_url, template_of_file,
};
pub use changing::{Change, Refused};
pub use courier::fetching;
pub use exporting::{Exported, Folder, Sink, Zip, export, export_from, export_name, export_person};
pub use folders::FolderView;
pub use guests::{GuestDocument, GuestError, GuestFile, GuestView, Pass};
pub use held::{HeldBack, HeldBy};
pub use importing::{Files, FolderFiles, Imported, ZipFiles, import, import_error};
#[cfg(feature = "scan")]
pub use improving::{
    Colour, Crop, Improve, Quad, ScanError, VersionFile, add_combined_with, add_improved_with, combined, find_corners,
    improved, page_count, page_png, preview_png,
};
pub use kernoid_core::{
    Sha256Hash, SpaceId,
    policy::{
        Effective, Level,
        links::{Closed, LinkPolicy, Open},
    },
};
pub use kernoid_crypt::stream::Permission;
/// What a synchronisation did: events received, entries of the outbox sent or still waiting.
pub use kernoid_spaces::streams::StreamsReport as SyncReport;
#[cfg(feature = "system-keys")]
pub use keys::SystemKeys;
pub use keys::{FileKeys, KeyError, KeyStore, MemoryKeys};
pub use locks::{Due, Leaving, RuleApplied};
pub use reading::{Job, ReadState, Reader, Worker, read_all};
pub use rules::{Given, RefusedLink, SpaceRules};
pub use search::{Bin, Hit, Part, Search, date_of};
pub use sharing::{GroupView, LinkTerms, LinkView, Target};
pub use syncing::Syncer;
pub use watching::{ADDED, After, Looks, Watch, Watched, Watcher, look, media_type_of};

/// The database of a data folder.
const DATABASE: &str = "aktujo.sqlite";
/// The description of a data folder: its device name and the name of its key.
const FOLDER: &str = "aktujo.json";
/// The device setting that holds the name people read for this device.
const DEVICE_NAME: &str = "device.name";
/// The setting of a space founded here that holds its recovery code until it is brought to a relay and the code shown.
const RECOVERY: &str = "space.recovery";
/// The format of a data folder: 3 on kernoid 0.10.0, whose database starts anew. Those before – 1 of aktujo 0.4, 2 of
/// 0.5 – are not read (`docs/rfc/0012-on-kernoid.md`, section 9), and they do not read this one.
const FORMAT: u32 = 3;
/// The folder of the originals in a data folder.
const ORIGINALS: &str = "originals";

/// The data folder of the person using the program, unless one is given: `aktujo` in the folder for application
/// data – `$XDG_DATA_HOME` or `~/.local/share` on Linux, `~/Library/Application Support` on macOS, `%APPDATA%` on
/// Windows. `None` where the environment names none of these.
pub fn default_folder() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(windows) {
        var("APPDATA")?
    } else if cfg!(target_os = "macos") {
        var("HOME")?.join("Library").join("Application Support")
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|home| home.join(".local").join("share")))?
    };
    Some(base.join("aktujo"))
}

/// Why a command did not happen.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// What was asked is not valid.
    #[error(transparent)]
    Invalid(#[from] DomainError),
    /// A value that is not well formed or does not fit its field.
    #[error(transparent)]
    Value(#[from] ValueError),
    /// A kind that is not well formed.
    #[error(transparent)]
    Kind(#[from] KindError),
    /// A catalog of templates: not reachable, not readable, or not what it claims.
    #[error("catalog: {0}")]
    Catalog(String),
    /// A folder to watch that is not one of this device.
    #[error("{0}")]
    Watch(String),
    /// A role, an audience, a name or a rule that is not valid.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// A file that cannot be improved, or a page it does not have.
    #[error("improving: {0}")]
    Scan(String),
    /// A search that asks for more than a query may, or an index that cannot be read.
    #[error("search: {0}")]
    Search(String),
    /// An export that cannot be read back in.
    #[error("import: {0}")]
    Import(String),
    /// The database of the data folder.
    #[error(transparent)]
    Database(#[from] kernoid_spaces::store::StoreError),
    /// The originals.
    #[error(transparent)]
    Originals(#[from] BlobError),
    /// Synchronising through a relay, or the space of streams on this device.
    #[error(transparent)]
    Sync(#[from] SyncError),
    /// The key store.
    #[error(transparent)]
    Keys(#[from] KeyError),
    /// The data folder.
    #[error("the data folder: {0}")]
    Folder(String),
    /// Reading text: the models, or text kept in a form not known.
    #[error("reading: {0}")]
    Reading(String),
    /// No process could be started for a file, or too many run already: another time.
    #[error("{0}")]
    Busy(String),
    /// The data folder is there, but its key is not in the key store.
    #[error("the key of this data folder ({0}) is not in the key store")]
    KeyMissing(String),
    /// No space, document, kind or original by this name.
    #[error("{0}")]
    NotFound(String),
    /// This device may not do this in the space.
    #[error("{0}")]
    NotAllowed(String),
    /// A guest link the rules of an administration do not allow.
    #[error("{0}")]
    LinkRefused(RefusedLink),
    /// What is to be deleted for good has changes dated too far ahead and not shown yet: it waits for them, unless
    /// somebody was shown them and confirms it ([`HeldBack::code`]).
    #[error(
        "this is not deleted for good yet: there are changes nobody sees so far, as a device had the wrong clock – {0}"
    )]
    HeldBack(Box<HeldBack>),
}

impl From<io::Error> for AppError {
    fn from(error: io::Error) -> Self {
        AppError::Folder(error.to_string())
    }
}

/// What a data folder says about itself; not secret – the secret is in the key store.
#[derive(Debug, Serialize, Deserialize)]
struct DataFolder {
    /// The version of this description.
    format: u32,
    /// The device name this folder writes events under.
    device: DeviceId,
    /// The name of the secret in the key store, without its prefix.
    key: String,
}

/// A file to add: its name, its media type and its bytes.
#[derive(Debug, Clone, Copy)]
pub struct NewFile<'a> {
    /// The file name it came with.
    pub name: &'a str,
    /// The media type, e.g. `application/pdf`.
    pub media_type: &'a str,
    /// The bytes.
    pub bytes: &'a [u8],
}

impl NewFile<'_> {
    fn check(&self) -> Result<(), AppError> {
        if self.name.trim().is_empty() || self.media_type.trim().is_empty() {
            return Err(AppError::Folder("a file needs a name and a media type".into()));
        }
        Ok(())
    }

    /// What names it in a document.
    fn original(&self) -> Original {
        Original {
            hash: Sha256Hash::of(self.bytes),
            name: self.name.trim().to_owned(),
            media_type: self.media_type.trim().to_owned(),
            size: self.bytes.len() as u64,
        }
    }
}

/// How a new document is added: whose it is, whom it is shown to, into which folder. Left out: as the space and the
/// folder say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Adding {
    /// Whose it is: the space, or the person of this device.
    pub owner: Option<Owner>,
    /// Whom it is shown to besides its owner.
    pub audience: Option<Audience>,
    /// A folder to file it into.
    pub folder: Option<StreamId>,
    /// Its text is not to be read, on no device and in no version: it says nothing that is not elsewhere, as with a single
    /// part cut out of a document that was read. It is found by its title, kind and fields, and
    /// [`Workspace::read_again`] has it read after all.
    pub skip_reading: bool,
}

/// What adding a file did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    /// The document the file is in.
    pub document: DocumentId,
    /// Whether it is a new document – false if the same bytes were in the space already.
    pub new: bool,
}

/// Whose a document to be added is, and who sees it.
struct Belonging {
    owner: Owner,
    audience: Audience,
    skip_reading: bool,
}

/// What is to be done to add a file.
enum Planning {
    /// Nothing: this document has it.
    There(DocumentId),
    New(Belonging),
}

/// As [`Workspace::add_document_as`], with what gives the workspace each time: nobody holds it while the file goes to
/// the relay of a server.
pub fn add_document_with<W: DerefMut<Target = Workspace>>(
    lock: impl Fn() -> W,
    space: &SpaceId,
    file: NewFile<'_>,
    adding: Adding,
) -> Result<Added, AppError> {
    let stream = {
        let mut workspace = lock();
        match workspace.plan_document(space, &file, &adding)? {
            Planning::There(document) => return Ok(Added { document, new: false }),
            Planning::New(planned) => workspace.stream_for(space, &planned)?,
        }
    };
    let sealed = courier::bring(&lock, space, &stream, file.bytes)?;
    let mut workspace = lock();
    // Looked at again: what counted before may have changed meanwhile.
    match workspace.plan_document(space, &file, &adding)? {
        Planning::There(document) => {
            // Somebody else added it. What was brought for nothing goes, if it can; nothing names it.
            let _ = workspace.streams.purge(space, &stream);
            Ok(Added { document, new: false })
        }
        Planning::New(planned) => {
            workspace.note_original(space, &stream, sealed)?;
            workspace.write_added(space, &stream, &file, planned, adding.folder)
        }
    }
}

/// As [`Workspace::add_version`], with what gives the workspace each time: nobody holds it while the file goes to the
/// relay of a server.
pub fn add_version_with<W: DerefMut<Target = Workspace>>(
    lock: impl Fn() -> W,
    space: &SpaceId,
    id: &DocumentId,
    file: NewFile<'_>,
) -> Result<(), AppError> {
    let stream = lock().stream_for_version(space, id, &file)?;
    let Some(stream) = stream else { return Ok(()) };
    let sealed = courier::bring(&lock, space, &stream, file.bytes)?;
    let mut workspace = lock();
    if workspace.stream_for_version(space, id, &file)?.is_none() {
        return Ok(());
    }
    workspace.note_original(space, &stream, sealed)?;
    workspace.write_document(space, &DocumentEvent::DocumentVersion { document: id.clone(), original: file.original() })
}

fn no_space(space: &SpaceId) -> AppError {
    AppError::NotFound(format!("no space {space}"))
}

/// What the relay would let the devices of a person with `rights` do.
pub(crate) fn permissions_of(rights: &BTreeSet<Right>) -> BTreeSet<Permission> {
    [(Right::Write, Permission::Write), (Right::Members, Permission::Members), (Right::Purge, Permission::Purge)]
        .into_iter()
        .filter(|(right, _)| rights.contains(right))
        .map(|(_, permission)| permission)
        .collect()
}

/// A space as the workspace lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceInfo {
    /// The identity.
    pub id: SpaceId,
    /// Its name, once one arrived.
    pub name: Option<String>,
    /// Documents outside the bin.
    pub documents: usize,
    /// Documents in the bin.
    pub trashed: usize,
    /// The relay it is synchronised through, if it is.
    pub relay: Option<String>,
    /// What this device may do – `None` for one still waiting to be added. The device that founds a space may do
    /// everything; an invited one what the invitation gave it (`docs/rfc/0012-on-kernoid.md`; roles come with RFC 0009).
    pub permissions: Option<BTreeSet<Permission>>,
    /// Whether this device asked to join and waits to be added.
    pub waiting: bool,
    /// What was written here and waits for the relay – all of it in a space not yet brought to one.
    pub queued: usize,
    /// How the last synchronisation since the program started went, if there was one.
    pub synced: Option<Synced>,
    /// What is there and not shown yet, if anything is.
    pub held_back: Option<HeldBack>,
}

/// How a synchronisation went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synced {
    /// When it ended, in milliseconds since 1970.
    pub at: u64,
    /// Why it failed, if it did.
    pub problem: Option<String>,
}

/// A person of a space with their devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The person's identity.
    pub person: String,
    /// The name the person was given, if any: their own name, erasable – or else what their first device was called.
    pub name: Option<String>,
    /// Whether the person's name can be erased: it is in a stream of its own.
    pub named: bool,
    /// The person's role.
    pub role: String,
    /// What the role allows.
    pub rights: BTreeSet<Right>,
    /// The devices of the person.
    pub devices: Vec<MemberDevice>,
    /// Whether it is the person of this device.
    pub you: bool,
}

/// A device of a member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberDevice {
    /// The identity of its key.
    pub id: String,
    /// The device name it writes events under.
    pub device: String,
    /// The name people read for it, if it has one.
    pub name: Option<String>,
    /// What it may do.
    pub permissions: BTreeSet<Permission>,
    /// Whether it is a server's node – its operator can read what it is shown.
    pub server: bool,
    /// Whether it is this device.
    pub this: bool,
}

/// The state of one space, folded from its streams.
#[derive(Debug, Clone, Default)]
struct View {
    name: Option<String>,
    documents: Documents,
    kinds: Kinds,
    skipped: Vec<Skipped>,
    kind_skipped: Vec<KindSkipped>,
    /// The stream of each document.
    streams: BTreeMap<DocumentId, StreamId>,
    /// The document of each document stream.
    by_stream: BTreeMap<StreamId, DocumentId>,
    /// Where the bytes of each original are: the streams it was kept in, each with its parts there.
    originals: BTreeMap<Sha256Hash, Vec<(StreamId, Vec<Sha256Hash>)>>,
    /// Rights, roles, settings and rules.
    access: access::Access,
    /// The folders this device can open.
    folders: BTreeMap<StreamId, FolderView>,
    /// The groups this device can open.
    groups: BTreeMap<StreamId, GroupView>,
    /// The names of persons, from their streams.
    names: BTreeMap<PersonId, String>,
    /// The guest links of documents and folders.
    links: BTreeMap<String, LinkView>,
    /// Events about folders, groups and links that were not allowed.
    refused: Vec<(kernoid_core::log::EventHash, String)>,
    /// The stream of each event that did not apply, but for those of the space stream.
    refused_in: BTreeMap<kernoid_core::log::EventHash, StreamId>,
    /// What it takes to fold only what changed; empty in what a person sees.
    parts: Parts,
}

/// One workspace: the data and what can be done with it.
pub struct Workspace {
    streams: Streams<Kept>,
    /// The originals, sealed – to remove those of a purged stream. None in a server: its relay keeps them.
    blobs: Option<Arc<dyn Blobs>>,
    /// The device name events are written under.
    device: DeviceId,
    views: BTreeMap<SpaceId, View>,
    /// Whose work it is where files are worked on apart.
    whose: u64,
    /// The documents being read now: one, and one that takes long.
    reading: BTreeSet<(SpaceId, DocumentId)>,
    /// Versions that were not read soon: they are read after the others.
    long: BTreeSet<Sha256Hash>,
    /// Documents that could not be read and are to be read once more, because somebody asked. Not kept: a file made to
    /// break a reader is not read at every start.
    again: BTreeSet<(SpaceId, DocumentId)>,
    /// How the last synchronisation of each space went.
    synced: BTreeMap<SpaceId, Synced>,
    /// How the last look at each watched folder went.
    watched: BTreeMap<(SpaceId, std::path::PathBuf), Watched>,
    /// For whom it answers now, if not for the person of this device ([`acting`]).
    acting: Option<Persons>,
    /// What persons it answered for see of a space, by the day it was made on.
    seen: BTreeMap<(SpaceId, PersonId), (String, View)>,
    /// In a server: what goes between it and its relay, so that nobody waits for an original of somebody else.
    courier: Option<Arc<Courier>>,
    /// The way to the relays; in a server the same courier.
    wire: Arc<Courier>,
    /// Texts read from documents, at hand – in a server, whose relay has them.
    texts: Mutex<Texts>,
    /// The texts the search index waits for, which are to be fetched first.
    wanted: BTreeMap<SpaceId, BTreeSet<Sha256Hash>>,
    /// The documents indexed without their text, which had not arrived.
    waiting: BTreeMap<SpaceId, BTreeSet<DocumentId>>,
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workspace")
            .field("device", &self.device)
            .field("spaces", &self.views.len())
            .finish_non_exhaustive()
    }
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    /// A new, empty workspace in memory, gone when dropped.
    pub fn new() -> Self {
        Self::in_memory("this-device").expect("a workspace in memory opens")
    }

    /// A workspace in memory, writing under the device name `device` – for tests and trials.
    pub fn in_memory(device: &str) -> Result<Self, AppError> {
        let device: DeviceId =
            device.parse().map_err(|_| AppError::Folder(format!("{device:?} is not a device name")))?;
        let store = EventStore::in_memory()?;
        let blobs: Arc<dyn Blobs> = Arc::new(MemoryBlobs::new());
        let wire = Arc::new(Courier::new(default_transport()));
        let streams = Streams::with_transport(CRYPT_DOMAIN, device.clone(), Kept::from(store), wire.clone());
        Self::on(streams.with_blobs(blobs.clone()), Some(blobs), wire, device)
    }

    /// The workspace in the data folder `folder`, made if it is not there: the database encrypted with SQLCipher,
    /// the originals sealed beside it, the secret of the database in `keys`. A data folder of another format is refused and left as it is.
    pub fn open(folder: &Path, keys: &dyn KeyStore) -> Result<Self, AppError> {
        fs::create_dir_all(folder)?;
        let info_path = folder.join(FOLDER);
        let info: DataFolder = match fs::read(&info_path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| AppError::Folder(format!("{} cannot be read: {e}", info_path.display())))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if folder.join(DATABASE).exists() {
                    return Err(AppError::Folder(format!("{} is missing", info_path.display())));
                }
                let device: [u8; 4] = kernoid_core::random();
                let key: [u8; 16] = kernoid_core::random();
                let info = DataFolder {
                    format: FORMAT,
                    device: format!("device-{}", kernoid_codec::base64::hex::encode(device))
                        .parse()
                        .expect("a valid device name"),
                    key: kernoid_codec::base64::hex::encode(key),
                };
                fs::write(&info_path, serde_json::to_vec_pretty(&info).expect("JSON"))?;
                info
            }
            Err(error) => return Err(error.into()),
        };
        if info.format != FORMAT {
            let whose = if info.format < FORMAT { "an older" } else { "a newer" };
            return Err(AppError::Folder(format!(
                "{} was made by {whose} aktujo (format {}, this one reads {FORMAT}); it was left as it is – take that \
                 aktujo for it, or another folder",
                folder.display(),
                info.format
            )));
        }
        let name = format!("data-{}", info.key);
        let secret = match keys.get(&name)? {
            Some(secret) => secret,
            None if folder.join(DATABASE).exists() => return Err(AppError::KeyMissing(name)),
            None => {
                let secret: [u8; 32] = kernoid_core::random();
                keys.set(&name, &secret)?;
                if keys.get(&name)? != Some(secret) {
                    return Err(AppError::Keys(KeyError("the key store did not keep the key".into())));
                }
                secret
            }
        };
        let derived = keys::FolderKeys::derive(&secret);
        let store = EventStore::open_encrypted(&folder.join(DATABASE), &derived.database)?;
        // kernoid seals every original with its stream's key; the folder holds them as they are.
        let blobs: Arc<dyn Blobs> = Arc::new(FolderBlobs::open(&folder.join(ORIGINALS))?);
        let wire = Arc::new(Courier::new(default_transport()));
        let streams = Streams::with_transport(CRYPT_DOMAIN, info.device.clone(), Kept::from(store), wire.clone());
        Self::on(streams.with_blobs(blobs.clone()), Some(blobs), wire, info.device)
    }

    /// The workspace of a server's node (`docs/rfc/0011-servers-and-accounts.md`): its spaces kept in `spaces`, their
    /// relay reached through `relay`, where the originals are too. What is made from the spaces – the state of each, the
    /// search index – is in memory. Its devices are marked as a server's. No other process may write in `spaces`.
    pub fn on_server(
        spaces: Box<dyn StreamBackend>,
        relay: Arc<dyn Transport>,
        device: &str,
    ) -> Result<Self, AppError> {
        let device: DeviceId =
            device.parse().map_err(|_| AppError::Folder(format!("{device:?} is not a device name")))?;
        let kept = Kept::on_server(spaces)?;
        let courier = Arc::new(Courier::new(relay));
        let streams = Streams::with_transport(CRYPT_DOMAIN, device.clone(), kept, courier.clone()).as_server();
        Self::on(streams, None, courier, device)
    }

    fn on(
        streams: Streams<Kept>,
        blobs: Option<Arc<dyn Blobs>>,
        wire: Arc<Courier>,
        device: DeviceId,
    ) -> Result<Self, AppError> {
        // Who keeps no originals asks the relay for them.
        let courier = blobs.is_none().then(|| wire.clone());
        let mut workspace = Workspace {
            streams,
            blobs,
            device,
            views: BTreeMap::new(),
            whose: apart::whose(),
            reading: BTreeSet::new(),
            long: BTreeSet::new(),
            again: BTreeSet::new(),
            synced: BTreeMap::new(),
            watched: BTreeMap::new(),
            acting: None,
            seen: BTreeMap::new(),
            courier,
            wire,
            texts: Mutex::default(),
            wanted: BTreeMap::new(),
            waiting: BTreeMap::new(),
        };
        watching::prepare(&workspace)?;
        // Also those this device still waits to be let into.
        for space in workspace.streams.spaces()?.into_iter().chain(workspace.streams.waiting()?) {
            workspace.refresh(&space)?;
        }
        Ok(workspace)
    }

    /// The device name this workspace writes events under.
    pub fn device(&self) -> &str {
        self.device.as_str()
    }

    /// Folds what changed in a space since it was last folded, and brings its search index up to date.
    fn refresh(&mut self, space: &SpaceId) -> Result<(), AppError> {
        let acting = self.acting.take();
        let folded = self.fold_changes(space);
        self.acting = acting;
        if folded.is_err() {
            // What was taken as changed is not folded: all of it the next time.
            self.streams.store().note_all(space);
        }
        folded?;
        self.look_as_acting();
        Ok(())
    }

    /// Folds all of a space again, for the person of this device: the name, the kinds and the rights from the space
    /// stream, the documents, folders, groups and names from their own streams – each kind of stream told by its first
    /// event –, every event checked against the rights its author had.
    fn fold(&mut self, space: &SpaceId) -> Result<(), AppError> {
        let mut events: BTreeMap<kernoid_core::log::EventHash, StreamId> = BTreeMap::new();
        let mut space_log = Log::new();
        let mut documents_log = Log::new();
        let mut streams = BTreeMap::new();
        let mut originals: BTreeMap<Sha256Hash, Vec<(StreamId, Vec<Sha256Hash>)>> = BTreeMap::new();
        let mut skipped = Vec::new();
        let mut folder_logs: BTreeMap<StreamId, Log> = BTreeMap::new();
        let mut group_logs: BTreeMap<StreamId, Log> = BTreeMap::new();
        let mut name_logs: Vec<Log> = Vec::new();
        let mut link_logs: Vec<(StreamId, Log)> = Vec::new();
        let mut access = access::Access::default();
        let mut parts = Parts { day: aktujo_core::day_of(now_ms()), ..Parts::default() };
        // A space this device waits to be added to has no roster here yet.
        if let Ok(space_stream) = self.streams.space_stream(space) {
            let states = self.streams.streams(space)?;
            if let Some(state) = states.iter().find(|state| state.stream == space_stream) {
                let log = self.streams.log(space, &state.stream)?;
                parts.hold(&state.stream, &log.held_back);
                space_log = log.shown;
            }
            access = access::Access::fold(&self.streams.roster(space)?, &space_log);
            // What was purged is forgotten here too: its key thrown away, its originals removed.
            for stream in access.purged.keys() {
                if states.iter().any(|state| &state.stream == stream) {
                    self.forget_stream(space, stream)?;
                }
            }
            for state in self.streams.streams(space)? {
                if state.inbox || state.stream == space_stream || access.purged.contains_key(&state.stream) {
                    continue;
                }
                let log = self.streams.log(space, &state.stream)?;
                parts.hold(&state.stream, &log.held_back);
                let log = log.shown;
                events.extend(log.ordered().into_iter().map(|(hash, _)| (hash, state.stream.clone())));
                parts.keep(&mut originals, &state.stream, &log);
                let sort = Sort::of(&log);
                parts.sorts.insert(state.stream.clone(), sort);
                match sort {
                    Sort::Folder => {
                        folder_logs.insert(state.stream.clone(), log.clone());
                        link_logs.push((state.stream, log));
                    }
                    Sort::Person => name_logs.push(log),
                    Sort::Group => {
                        group_logs.insert(state.stream, log);
                    }
                    Sort::Document | Sort::None => {
                        let (own, events) = changes::own_events(&log, &mut skipped);
                        for (hash, event) in events {
                            if let Err(error) = documents_log.insert(event) {
                                skipped.push(Skipped::Unreadable { event: hash, reason: error.to_string() });
                            }
                        }
                        if let Some(document) = own {
                            parts.shared |= streams.insert(document, state.stream.clone()).is_some();
                        }
                        link_logs.push((state.stream, log));
                    }
                }
            }
            link_logs.retain(|(_, log)| changes::has_links(log));
            parts.linked = link_logs.iter().map(|(stream, _)| stream.clone()).collect();
            parts.space_stream = Some(space_stream);
        }
        let owners = sharing::owner_history(&access, &documents_log);
        let (documents, more) = Documents::from_log_checked(&documents_log, |_, event, payload| {
            sharing::check_document(&access, &owners, event, payload)
        });
        skipped.extend(more);
        let (kinds, kind_skipped) = Kinds::from_log(&space_log);
        let mut name = None;
        for (_, event) in space_log.ordered() {
            if SPACE_KINDS.contains(&event.kind.as_str())
                && let Ok(SpaceEvent::SpaceNamed { name: named }) = event.payload::<SpaceEvent>()
                && access.may_at(&access.author(event), Right::Write).is_ok()
            {
                name = Some(named);
            }
        }
        let by_stream: BTreeMap<StreamId, DocumentId> = streams.iter().map(|(d, s)| (s.clone(), d.clone())).collect();
        let around = folders::Around {
            access: &access,
            documents: &documents,
            by_stream: &by_stream,
            today: &parts.day.clone(),
        };
        for (stream, log) in &folder_logs {
            parts.fold_folder(&around, stream, log);
        }
        let folders = folders::untangle(parts.folders.clone());
        let groups = sharing::fold_groups(&access, &group_logs);
        let mut names = BTreeMap::new();
        for log in &name_logs {
            for (_, event) in log.ordered() {
                if PERSON_KINDS.contains(&event.kind.as_str())
                    && let Ok(PersonEvent::PersonNamed { person, name }) = event.payload::<PersonEvent>()
                    && access.name_streams.contains_key(&person)
                {
                    names.insert(person, name);
                }
            }
        }
        let links =
            sharing::fold_links(&access, &documents, &by_stream, &folders, &link_logs, &mut parts.links_refused);
        let refused = parts.refused(&access);
        let not_applied: BTreeSet<_> =
            skipped.iter().map(|s| *s.event()).chain(refused.iter().map(|(hash, _)| *hash)).collect();
        events.retain(|hash, _| not_applied.contains(hash));
        self.views.insert(
            space.clone(),
            View {
                name,
                documents,
                kinds,
                skipped,
                kind_skipped,
                streams,
                by_stream,
                originals,
                access,
                folders,
                groups,
                names,
                links,
                refused,
                refused_in: events,
                parts,
            },
        );
        self.reconcile(space, None)?;
        self.index(space)
    }

    /// Forgets a stream that was purged: its keys, its events and its originals on this device.
    fn forget_stream(&mut self, space: &SpaceId, stream: &StreamId) -> Result<(), AppError> {
        if let (Some(view), Some(blobs)) = (self.views.get(space), &self.blobs) {
            for (_, parts) in view.originals.values().flatten().filter(|(of, _)| of == stream) {
                for part in parts {
                    blobs.remove(part)?;
                }
            }
        }
        self.streams.store_mut().remove_stream(space, stream)?;
        Ok(())
    }

    /// Where a stream is to be linked as the space says now: below the space stream if it is shown to the space, to
    /// each person and below each group it is shown to, to its owner's person, below each folder it is in.
    fn targets(&self, space: &SpaceId, stream: &StreamId) -> Result<Option<BTreeSet<Parent>>, AppError> {
        self.targets_below(space, &self.streams.space_stream(space)?, stream)
    }

    /// [`Workspace::targets`] with the space stream known: finding it reads and checks the whole roster.
    fn targets_below(
        &self,
        space: &SpaceId,
        space_stream: &StreamId,
        stream: &StreamId,
    ) -> Result<Option<BTreeSet<Parent>>, AppError> {
        let view = self.whole(space)?;
        let today = aktujo_core::day_of(now_ms());
        let (owner, audience, folders) = if let Some(document) = view.by_stream.get(stream) {
            let Some(document) = view.documents.get(document) else { return Ok(None) };
            let folders: Vec<StreamId> =
                view.folders.values().filter(|f| f.documents.contains(stream)).map(|f| f.id.clone()).collect();
            (document.owner.clone(), document.audience.clone(), folders)
        } else if let Some(folder) = view.folders.get(stream) {
            let above: Vec<StreamId> =
                view.folders.values().filter(|f| f.folders.contains(stream)).map(|f| f.id.clone()).collect();
            (folder.owner.clone(), folder.settings.audience.clone(), above)
        } else {
            return Ok(None);
        };
        let mut targets = BTreeSet::new();
        for to in audience.holding(&today) {
            match to {
                To::Space => {
                    targets.insert(Parent::Stream(space_stream.clone()));
                }
                To::Person { person } => {
                    targets.insert(Parent::Person(person.clone()));
                }
                To::Group { group } => {
                    targets.insert(Parent::Stream(group.clone()));
                }
            }
        }
        if let Owner::Person(person) = owner {
            targets.insert(Parent::Person(person));
        }
        targets.extend(folders.into_iter().map(Parent::Stream));
        Ok(Some(targets))
    }

    /// Links a stream wherever it is to be and no longer where it is not to be: what is linked anew goes to the relay
    /// with the stream's key; a parent taken away makes the stream due for a new generation, so that nothing written
    /// from then on reaches who no longer sees it (`docs/rfc/0009-streams.md`, section 4).
    pub(crate) fn relink(&mut self, space: &SpaceId, stream: &StreamId) -> Result<(), AppError> {
        self.relink_all(space, [stream])
    }

    /// [`Workspace::relink`] for many streams: the roster is read once.
    pub(crate) fn relink_all<'a>(
        &mut self,
        space: &SpaceId,
        streams: impl IntoIterator<Item = &'a StreamId>,
    ) -> Result<(), AppError> {
        let mut streams = streams.into_iter().peekable();
        if streams.peek().is_none() {
            return Ok(());
        }
        let space_stream = self.streams.space_stream(space)?;
        let roster = self.streams.roster(space)?;
        for stream in streams {
            if let Some(targets) = self.targets_below(space, &space_stream, stream)? {
                self.link(space, stream, &targets, &roster)?;
            }
        }
        Ok(())
    }

    /// Links a stream below each of `targets` and nowhere else.
    fn link(
        &mut self,
        space: &SpaceId,
        stream: &StreamId,
        targets: &BTreeSet<Parent>,
        roster: &Roster,
    ) -> Result<(), AppError> {
        let present: BTreeSet<Parent> = self.streams.store().parents(space, stream)?.into_iter().collect();
        for target in targets.difference(&present) {
            match target {
                Parent::Stream(above) if self.streams.store().stream_keys(space, above)?.is_empty() => {}
                Parent::Stream(above) => self.streams.link_below(space, stream, above)?,
                Parent::Person(person) if roster.person_key(person).is_none() => {}
                Parent::Person(person) => self.streams.share(space, stream, person)?,
            }
        }
        self.narrow(space, stream, targets)
    }

    /// Takes away the parents of a stream that are not among `targets`, and makes it and what is below it due.
    fn narrow(&mut self, space: &SpaceId, stream: &StreamId, targets: &BTreeSet<Parent>) -> Result<(), AppError> {
        let present = self.streams.store().parents(space, stream)?;
        let mut narrowed = false;
        for parent in present.iter().filter(|p| !targets.contains(p)) {
            // A stream keeps one parent at least, or no device here could find it again.
            if present.len() == 1 && targets.is_empty() {
                break;
            }
            self.streams.store().remove_parent(space, stream, parent)?;
            narrowed = true;
        }
        if narrowed {
            let store = self.streams.store();
            store.set_due(space, stream, true)?;
            let mut below = store.children(space, &Parent::Stream(stream.clone()))?;
            let mut seen = BTreeSet::new();
            while let Some(child) = below.pop() {
                if seen.insert(child.clone()) {
                    store.set_due(space, &child, true)?;
                    below.extend(store.children(space, &Parent::Stream(child))?);
                }
            }
        }
        Ok(())
    }

    /// Takes away the links of every document and folder – or of `only` these – that the space no longer says – an audience made smaller
    /// on another device, a grant that ended, a document taken out of a folder. Only this device's notes change; new
    /// links are written by the commands that widen.
    fn reconcile(&mut self, space: &SpaceId, only: Option<&BTreeSet<StreamId>>) -> Result<(), AppError> {
        let view = self.view(space)?;
        let streams: Vec<StreamId> = match only {
            Some(only) => only.iter().cloned().collect(),
            None => view.by_stream.keys().chain(view.folders.keys()).cloned().collect(),
        };
        if streams.is_empty() {
            return Ok(());
        }
        let space_stream = self.streams.space_stream(space)?;
        for stream in streams {
            if let Some(targets) = self.targets_below(space, &space_stream, &stream)? {
                self.narrow(space, &stream, &targets)?;
            }
        }
        Ok(())
    }

    /// The person of this device in a space – or the one the workspace answers for now.
    pub fn me(&self, space: &SpaceId) -> Result<PersonId, AppError> {
        match &self.acting {
            None => Ok(self.streams.person(space)?),
            Some(persons) => persons.get(space).cloned().ok_or_else(|| no_space(space)),
        }
    }

    /// Whether the person of this device has a right in the space now – and, for what the relay enforces, whether this
    /// device has kernoid's permission too.
    pub(crate) fn may(&self, space: &SpaceId, right: Right) -> Result<(), AppError> {
        let view = self.view(space)?;
        let permissions = match self.permissions(space)? {
            Some(permissions) => permissions,
            None => return Err(AppError::NotAllowed("this device waits to be added to this space".into())),
        };
        let me = self.me(space)?;
        if !view.access.rights_of(&me, None).contains(&right) {
            return Err(AppError::NotAllowed(format!("your role in this space does not allow {right:?}")));
        }
        let device = match right {
            Right::Write => Some(Permission::Write),
            Right::Members => Some(Permission::Members),
            Right::Purge => Some(Permission::Purge),
            _ => None,
        };
        if let Some(permission) = device
            && !permissions.contains(&permission)
        {
            return Err(AppError::NotAllowed(format!("this device was not given {permission:?} when it joined")));
        }
        Ok(())
    }

    /// Who writes the next event, and the time it will at least have – for checking a command as the event will be
    /// checked.
    pub(crate) fn author(&self, space: &SpaceId) -> Result<access::Author, AppError> {
        let mut at = Hlc { wall_ms: now_ms(), counter: 0, device: self.device.clone() };
        if let Some(last) = self.whole(space)?.access.last_change()
            && *last > at
        {
            at.clone_from(last);
        }
        Ok(access::Author { at, person: Ok(self.me(space)?) })
    }

    /// The events of a space – of the space stream and of every document's stream – as one log; for a person the
    /// workspace answers for, of the streams they see.
    pub(crate) fn space_log(&self, space: &SpaceId) -> Result<Log, AppError> {
        let mut all = Log::new();
        if let Ok(space_stream) = self.streams.space_stream(space) {
            let view = self.view(space)?;
            let seen = |stream: &StreamId| {
                self.acting.is_none()
                    || *stream == space_stream
                    || view.by_stream.contains_key(stream)
                    || view.folders.contains_key(stream)
                    || view.groups.get(stream).is_some_and(|group| group.open)
                    || view.access.name_streams.values().any(|names| names == stream)
            };
            for state in self.streams.streams(space)? {
                if !state.inbox && seen(&state.stream) {
                    all.merge(&self.streams.log(space, &state.stream)?.all());
                }
            }
        }
        Ok(all)
    }

    /// The state of a space as this device knows it – whomever the workspace answers for: to keep the space in order,
    /// never to show it.
    fn whole(&self, space: &SpaceId) -> Result<&View, AppError> {
        self.views.get(space).ok_or_else(|| no_space(space))
    }

    /// The state of a space as whoever asks sees it. Every query and every command looks through this.
    fn view(&self, space: &SpaceId) -> Result<&View, AppError> {
        match &self.acting {
            None => self.whole(space),
            Some(persons) => persons
                .get(space)
                .and_then(|person| self.seen.get(&(space.clone(), person.clone())))
                .map(|(_, view)| view)
                .ok_or_else(|| no_space(space)),
        }
    }

    /// Every space whoever asks sees, with its state.
    fn visible(&self) -> impl Iterator<Item = (&SpaceId, &View)> {
        self.views.keys().filter_map(|space| Some((space, self.view(space).ok()?)))
    }

    /// Writes an event into a stream – for the person the workspace answers for, if it is not this device's.
    pub(crate) fn put(&mut self, space: &SpaceId, stream: &StreamId, payload: &impl Serialize) -> Result<(), AppError> {
        if self.acting.is_none() {
            self.streams.write(space, stream, payload)?;
            return Ok(());
        }
        let mut payload = serde_json::to_value(payload).expect("an event is JSON");
        let person = self.me(space)?.to_string();
        payload.as_object_mut().expect("an event is an object").insert(access::FOR.into(), person.into());
        self.streams.write(space, stream, &payload)?;
        Ok(())
    }

    /// What this device may do in a space, as the roster says – `None` while it waits to be added.
    fn permissions(&self, space: &SpaceId) -> Result<Option<BTreeSet<Permission>>, AppError> {
        let me = self.streams.device_id(space)?;
        Ok(self.streams.roster(space)?.device(&me).map(|device| device.permissions.clone()))
    }

    /// Whether this device may write in the space: once it was added, with `write` – kernoid's and its person's role.
    fn may_write(&self, space: &SpaceId) -> Result<(), AppError> {
        self.view(space)?;
        match self.permissions(space)? {
            Some(permissions) if permissions.contains(&Permission::Write) => self.may(space, Right::Write),
            Some(_) => Err(AppError::NotAllowed("this device may only read in this space".into())),
            None => Err(AppError::NotAllowed("this device waits to be added to this space".into())),
        }
    }

    /// Writes an event about the space – its name, its kinds, roles, settings, rules – into the space stream.
    pub(crate) fn write_space(&mut self, space: &SpaceId, payload: &impl Serialize) -> Result<(), AppError> {
        self.may_write(space)?;
        let stream = self.streams.space_stream(space)?;
        self.put(space, &stream, payload)?;
        self.refresh(space)
    }

    /// The stream of a document.
    pub(crate) fn stream_of(&self, space: &SpaceId, id: &DocumentId) -> Result<StreamId, AppError> {
        self.view(space)?.streams.get(id).cloned().ok_or_else(|| AppError::NotFound(format!("no document {id}")))
    }

    /// Writes an event about a document into the document's stream.
    pub(crate) fn write_document(&mut self, space: &SpaceId, event: &DocumentEvent) -> Result<(), AppError> {
        self.may_write(space)?;
        let stream = self.stream_of(space, event.document())?;
        self.put(space, &stream, event)?;
        self.refresh(space)
    }

    /// Keeps bytes as an original in a stream – sealed, in parts – and notes where they are. Returns their SHA-256.
    pub(crate) fn keep_original(
        &mut self,
        space: &SpaceId,
        stream: &StreamId,
        bytes: &[u8],
    ) -> Result<Sha256Hash, AppError> {
        let hash = Sha256Hash::of(bytes);
        let parts = self.streams.put_original(space, stream, bytes)?;
        self.put(space, stream, &OriginalEvent::OriginalKept { hash, parts })?;
        Ok(hash)
    }

    /// Notes where an original is that was brought to the relay. Returns its SHA-256.
    pub(crate) fn note_original(
        &mut self,
        space: &SpaceId,
        stream: &StreamId,
        sealed: Sealed,
    ) -> Result<Sha256Hash, AppError> {
        let (hash, parts) = sealed.into_parts();
        self.put(space, stream, &OriginalEvent::OriginalKept { hash, parts })?;
        Ok(hash)
    }

    /// The bytes of an original, from this device or the relay – `None` for one no space here names.
    pub(crate) fn original_bytes(&self, hash: &Sha256Hash) -> Result<Option<Vec<u8>>, AppError> {
        let Some((space, stream, parts)) = self.place_of(hash) else { return Ok(None) };
        if !self.courier.as_ref().is_some_and(|courier| courier.is_fetching()) {
            return Ok(Some(self.streams.original(space, stream, parts)?));
        }
        Ok(Some(self.each_part(space, stream, parts)?.concat()))
    }

    /// Parts of an original, each by itself, so that all that are missing are asked for at once.
    fn each_part(&self, space: &SpaceId, stream: &StreamId, parts: &[Sha256Hash]) -> Result<Vec<Vec<u8>>, SyncError> {
        let read: Vec<_> =
            parts.iter().map(|part| self.streams.original(space, stream, std::slice::from_ref(part))).collect();
        read.into_iter().collect()
    }

    /// Where an original is, if a space whoever asks sees names it.
    pub(crate) fn place_of(&self, hash: &Sha256Hash) -> Option<(&SpaceId, &StreamId, &[Sha256Hash])> {
        self.visible().find_map(|(space, view)| {
            let (stream, parts) = view.originals.get(hash)?.first()?;
            Some((space, stream, parts.as_slice()))
        })
    }

    // Spaces

    /// Every space on this device, in the order of their identities – that is, of when they were founded.
    pub fn spaces(&self) -> Result<Vec<SpaceInfo>, AppError> {
        let mut spaces = Vec::new();
        for (id, view) in self.visible() {
            let relay = self.streams.relay(id)?;
            let permissions = match &self.acting {
                None => self.permissions(id)?,
                Some(_) => Some(permissions_of(&view.access.rights_of(&self.me(id)?, None))),
            };
            spaces.push(SpaceInfo {
                id: id.clone(),
                name: view.name.clone(),
                documents: view.documents.active().count(),
                trashed: view.documents.trashed().count(),
                waiting: permissions.is_none(),
                queued: self.streams.queued(id)?,
                synced: self.synced.get(id).cloned(),
                held_back: self.held_back(id)?,
                relay,
                permissions,
            });
        }
        Ok(spaces)
    }

    /// Founds a space with a name, on this device only until it is brought to a relay ([`Workspace::start_sync`]).
    pub fn found_space(&mut self, name: &str) -> Result<SpaceId, AppError> {
        self.not_acting()?;
        let name = space_name(name)?;
        let device = self.device_name()?;
        let (space, code) = self.streams.found_local(device.as_deref(), None)?;
        self.streams.store().set_setting(Some(&space), RECOVERY, &code.to_string())?;
        self.refresh(&space)?;
        self.write_space(&space, &SpaceEvent::SpaceNamed { name })?;
        Ok(space)
    }

    /// Gives a space a new name.
    pub fn rename_space(&mut self, space: &SpaceId, name: &str) -> Result<(), AppError> {
        let name = space_name(name)?;
        if self.view(space)?.name.as_deref() == Some(name.as_str()) {
            return Ok(());
        }
        self.write_space(space, &SpaceEvent::SpaceNamed { name })
    }

    /// Events about documents in a space that could not be applied – reported, never resolved silently.
    pub fn problems(&self, space: &SpaceId) -> Result<&[Skipped], AppError> {
        Ok(&self.view(space)?.skipped)
    }

    /// Events about kinds in a space that could not be applied.
    pub fn kind_problems(&self, space: &SpaceId) -> Result<&[KindSkipped], AppError> {
        Ok(&self.view(space)?.kind_skipped)
    }

    // Kinds

    /// The kinds of documents a space has, by identity – none until someone defines or imports them.
    pub fn kinds(&self, space: &SpaceId) -> Result<Vec<Kind>, AppError> {
        Ok(self.view(space)?.kinds.to_vec())
    }

    /// The kind `id` of a space.
    pub fn kind(&self, space: &SpaceId, id: &str) -> Result<&Kind, AppError> {
        self.view(space)?.kinds.get(id).ok_or_else(|| AppError::NotFound(format!("no kind {id:?}")))
    }

    /// The template the kind `id` of a space was taken from – its source, its ID there, the SHA-256 of its file and
    /// the kind as the template defines it – or none for a kind defined in the space.
    pub fn kind_template(&self, space: &SpaceId, id: &str) -> Result<Option<&TemplateRef>, AppError> {
        Ok(self.view(space)?.kinds.template(id))
    }

    /// Adds a kind with a name and no fields; its identity is made from the name. Returns the identity.
    pub fn add_kind(&mut self, space: &SpaceId, name: &str) -> Result<String, AppError> {
        let view = self.view(space)?;
        let base = kind_id(name);
        let id = (1..)
            .map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") })
            .find(|id| view.kinds.get(id).is_none())
            .expect("a free identity");
        self.define_kind(space, Kind::new(&id, name, vec![]))?;
        Ok(id)
    }

    /// Defines a kind, or defines it anew: the whole definition replaces the one before. Documents of the kind keep
    /// their values, also of fields it no longer has.
    pub fn define_kind(&mut self, space: &SpaceId, mut kind: Kind) -> Result<(), AppError> {
        kind.name = kind.name.trim().to_owned();
        for field in &mut kind.fields {
            field.name = field.name.trim().to_owned();
        }
        kind.check()?;
        if self.view(space)?.kinds.get(&kind.id) == Some(&kind) {
            return Ok(());
        }
        self.write_kind(space, kind, None)
    }

    /// Writes a kind, with the template it was taken from, if it was.
    fn write_kind(&mut self, space: &SpaceId, kind: Kind, template: Option<TemplateRef>) -> Result<(), AppError> {
        self.write_space(space, &KindEvent::KindDefined { definition: kind, template })
    }

    /// Removes a kind. Documents keep it as their kind; defining it again brings it back.
    pub fn remove_kind(&mut self, space: &SpaceId, id: &str) -> Result<(), AppError> {
        self.kind(space, id)?;
        self.write_space(space, &KindEvent::KindRemoved { id: id.to_owned() })
    }

    /// Takes over kinds – a template, or the kinds of another space: each is defined in the space, replacing one
    /// with the same identity. All are checked before any is written. Returns how many changed.
    pub fn import_kinds(&mut self, space: &SpaceId, kinds: Vec<Kind>) -> Result<usize, AppError> {
        self.may_write(space)?;
        for kind in &kinds {
            kind.check()?;
        }
        let mut changed = 0;
        for kind in kinds {
            if self.view(space)?.kinds.get(&kind.id) != Some(&kind) {
                self.define_kind(space, kind)?;
                changed += 1;
            }
        }
        Ok(changed)
    }

    // Documents

    /// The documents of a space outside the bin, the newest first.
    pub fn documents(&self, space: &SpaceId) -> Result<Vec<&Document>, AppError> {
        let mut documents: Vec<&Document> = self.view(space)?.documents.active().collect();
        documents.sort_by(|a, b| b.added.cmp(&a.added));
        Ok(documents)
    }

    /// The documents of a space in the bin, the newest first.
    pub fn trashed(&self, space: &SpaceId) -> Result<Vec<&Document>, AppError> {
        let mut documents: Vec<&Document> = self.view(space)?.documents.trashed().collect();
        documents.sort_by(|a, b| b.added.cmp(&a.added));
        Ok(documents)
    }

    /// A document of a space, in the bin or not.
    pub fn document(&self, space: &SpaceId, id: &DocumentId) -> Result<&Document, AppError> {
        self.view(space)?.documents.get(id).ok_or_else(|| AppError::NotFound(format!("no document {id}")))
    }

    /// The bytes of an original – from this device, or fetched from the relay.
    pub fn original(&self, hash: &Sha256Hash) -> Result<Vec<u8>, AppError> {
        self.original_bytes(hash)?.ok_or_else(|| AppError::NotFound(format!("no original {hash}")))
    }

    /// Some of the bytes of an original, cut where it ends: only the parts they are in are read, or fetched from the
    /// relay – an original is sealed in parts of [`PART`] bytes, each of which opens only as a whole.
    pub fn original_range(&self, original: &Original, range: Range<u64>) -> Result<Vec<u8>, AppError> {
        let cut = |bytes: Vec<u8>, range: Range<u64>| {
            let at = |n: u64| usize::try_from(n).map_or(bytes.len(), |n| n.min(bytes.len()));
            let (start, end) = (at(range.start), at(range.end));
            bytes[start.min(end)..end].to_vec()
        };
        let part = PART as u64;
        let (start, end) = (range.start, range.end.min(original.size));
        if let Some((space, stream, parts)) = self.place_of(&original.hash)
            && start < end
            && parts.len() as u64 == original.size.div_ceil(part)
        {
            // Both below the number of parts, which is in memory.
            let (first, last) = ((start / part) as usize, ((end - 1) / part) as usize);
            let read = self.each_part(space, stream, &parts[first..=last])?;
            // Whether it is in parts as this program makes them, only the event of whoever brought it says.
            let as_made = |(n, bytes): (usize, &Vec<u8>)| {
                bytes.len() as u64 == part.min(original.size - (first + n) as u64 * part)
            };
            if read.iter().enumerate().all(as_made) {
                let before = first as u64 * part;
                return Ok(cut(read.concat(), start - before..end - before));
            }
        }
        Ok(cut(self.original(&original.hash)?, range))
    }

    /// Adds a file as a new document, titled after its name, as the space and its settings say. The same bytes twice
    /// in a space are one document: then nothing is written and that document is returned.
    pub fn add_document(&mut self, space: &SpaceId, file: NewFile<'_>) -> Result<Added, AppError> {
        self.add_document_as(space, file, Adding::default())
    }

    /// Adds a file as a new document – whose, shown to whom and into which folder as `adding` says, else as the space
    /// and the folder say.
    pub fn add_document_as(&mut self, space: &SpaceId, file: NewFile<'_>, adding: Adding) -> Result<Added, AppError> {
        let planned = match self.plan_document(space, &file, &adding)? {
            Planning::There(document) => return Ok(Added { document, new: false }),
            Planning::New(planned) => planned,
        };
        let stream = self.stream_for(space, &planned)?;
        self.keep_original(space, &stream, file.bytes)?;
        self.write_added(space, &stream, &file, planned, adding.folder)
    }

    /// Who a file belongs to that is to be added, and who sees it – or the document that has it already.
    fn plan_document(&self, space: &SpaceId, file: &NewFile<'_>, adding: &Adding) -> Result<Planning, AppError> {
        self.may_write(space)?;
        file.check()?;
        let hash = Sha256Hash::of(file.bytes);
        let view = self.view(space)?;
        if let Some(document) = view
            .documents
            .active()
            .chain(view.documents.trashed())
            .find(|d| d.versions.iter().any(|v| v.original.hash == hash))
        {
            return Ok(Planning::There(document.id.clone()));
        }
        let folder = match &adding.folder {
            Some(folder) => {
                Some(view.folders.get(folder).ok_or_else(|| AppError::NotFound(format!("no folder {folder}")))?)
            }
            None => None,
        };
        let settings = view.access.settings();
        let me = self.me(space)?;
        let owner = match (adding.owner.clone(), settings.owners) {
            (_, Owners::Space) => Owner::Space,
            (Some(owner), _) => owner,
            (None, Owners::Chosen { offer }) => match folder.and_then(|f| f.settings.default_owner).unwrap_or(offer) {
                Offer::Adder => Owner::Person(me.clone()),
                Offer::Space => Owner::Space,
            },
        };
        if let Owner::Person(person) = &owner
            && *person != me
        {
            return Err(AppError::NotAllowed("a document added belongs to the space or to you".into()));
        }
        let audience = adding.audience.clone().unwrap_or_else(|| settings.audience.clone());
        audience.check()?;
        sharing::check_audience(&settings, &owner, &audience)?;
        let today = aktujo_core::day_of(now_ms());
        if self.acting.is_some()
            && owner == Owner::Space
            && folder.is_none()
            && !view.shows(&me, &owner, &audience, &today)
        {
            // A device could still open what it added; a person a server acts for would lose sight of it.
            return Err(AppError::NotAllowed("a document you add to the space is shown to you as well".into()));
        }
        Ok(Planning::New(Belonging { owner, audience, skip_reading: adding.skip_reading }))
    }

    /// A stream of its own for a document, below what shows it first; the rest is linked once the document is there.
    fn stream_for(&mut self, space: &SpaceId, planned: &Belonging) -> Result<StreamId, AppError> {
        let today = aktujo_core::day_of(now_ms());
        let first = match (&planned.owner, planned.audience.shows_space(&today)) {
            (_, true) => Parent::Stream(self.streams.space_stream(space)?),
            (Owner::Person(person), false) => Parent::Person(person.clone()),
            (Owner::Space, false) => Parent::Person(self.me(space)?),
        };
        Ok(self.streams.new_stream(space, &first)?)
    }

    /// Writes that a document was added, whose original is in its stream.
    fn write_added(
        &mut self,
        space: &SpaceId,
        stream: &StreamId,
        file: &NewFile<'_>,
        planned: Belonging,
        folder: Option<StreamId>,
    ) -> Result<Added, AppError> {
        let document = DocumentId::generate(now_ms());
        let title = title_of_file(file.name);
        let Belonging { owner, audience, skip_reading } = planned;
        let event = DocumentEvent::DocumentAdded {
            document: document.clone(),
            title,
            original: file.original(),
            owner,
            audience,
            skip_reading,
        };
        self.put(space, stream, &event)?;
        self.refresh(space)?;
        self.relink(space, stream)?;
        if let Some(folder) = folder {
            self.file(space, &document, &folder)?;
        }
        Ok(Added { document, new: true })
    }

    /// Adds a file as the newest version of a document.
    pub fn add_version(&mut self, space: &SpaceId, id: &DocumentId, file: NewFile<'_>) -> Result<(), AppError> {
        let Some(stream) = self.stream_for_version(space, id, &file)? else { return Ok(()) };
        self.keep_original(space, &stream, file.bytes)?;
        self.write_document(space, &DocumentEvent::DocumentVersion { document: id.clone(), original: file.original() })
    }

    /// The stream of a document for a new version; none if the newest is the same file.
    fn stream_for_version(
        &self,
        space: &SpaceId,
        id: &DocumentId,
        file: &NewFile<'_>,
    ) -> Result<Option<StreamId>, AppError> {
        self.may_write(space)?;
        file.check()?;
        if self.document(space, id)?.current().original.hash == Sha256Hash::of(file.bytes) {
            return Ok(None);
        }
        Ok(Some(self.stream_of(space, id)?))
    }

    /// Gives a document a new title.
    pub fn set_title(&mut self, space: &SpaceId, id: &DocumentId, text: &str) -> Result<(), AppError> {
        self.change_one(space, id, Change::Title(text.to_owned()))
    }

    /// Confirms the kind of a document – or that it has none.
    pub fn set_kind(&mut self, space: &SpaceId, id: &DocumentId, kind: Option<&str>) -> Result<(), AppError> {
        self.change_one(space, id, Change::Kind(kind.map(str::to_owned)))
    }

    /// Confirms the value of a field; it must fit the field of the document's kind, if it has one.
    pub fn set_field(&mut self, space: &SpaceId, id: &DocumentId, key: &str, value: Value) -> Result<(), AppError> {
        self.change_one(space, id, Change::Field { key: key.to_owned(), value })
    }

    /// Empties a field: its confirmed value and its suggestion.
    pub fn clear_field(&mut self, space: &SpaceId, id: &DocumentId, key: &str) -> Result<(), AppError> {
        self.change_one(space, id, Change::ClearField(key.to_owned()))
    }

    /// Puts a document in the bin – nothing is deleted. Not while it is locked.
    pub fn trash(&mut self, space: &SpaceId, id: &DocumentId) -> Result<(), AppError> {
        self.change_one(space, id, Change::Trash)
    }

    /// Takes a document out of the bin.
    pub fn restore(&mut self, space: &SpaceId, id: &DocumentId) -> Result<(), AppError> {
        self.change_one(space, id, Change::Restore)
    }

    // Sync and sharing

    /// The name people read for this device, if it was given one.
    pub fn device_name(&self) -> Result<Option<String>, AppError> {
        Ok(self.streams.store().setting(None, DEVICE_NAME)?)
    }

    /// Gives this device a name people read – the other members of a space see it. It is used when this device
    /// founds a space, joins one or recovers one, not for spaces it is a member of already.
    pub fn set_device_name(&mut self, name: &str) -> Result<(), AppError> {
        self.not_acting()?;
        let name = device_name(name)?;
        Ok(self.streams.store().set_setting(None, DEVICE_NAME, &name)?)
    }

    /// The name given, or else this device's.
    fn name_or_own(&self, name: Option<&str>) -> Result<Option<String>, AppError> {
        Ok(match name {
            Some(name) => Some(device_name(name)?),
            None => self.device_name()?,
        })
    }

    /// Brings a space founded on this device to a relay: everything written so far goes there, and from then on it
    /// synchronises. Returns the recovery code made when the space was founded – shown this once: the person keeps it
    /// on paper; without it and without a device, the space is lost. `founding_key` is for a relay that lets only its
    /// holders found spaces, as `kernoid-relay` does unless told otherwise; it is sent this once and not kept.
    pub fn start_sync(&mut self, space: &SpaceId, relay: &str, founding_key: Option<&str>) -> Result<String, AppError> {
        self.not_acting()?;
        self.view(space)?;
        let store = self.streams.store();
        let code = store.setting(Some(space), RECOVERY)?.filter(|code| !code.is_empty()).ok_or_else(|| {
            AppError::NotAllowed("a space is brought to a relay by the device that founded it, once".into())
        })?;
        let founding_key = founding_key.map(str::trim).filter(|key| !key.is_empty());
        match self.streams.publish(space, relay.trim(), founding_key) {
            Ok(_) => {
                self.streams.store().set_setting(Some(space), RECOVERY, "")?;
                self.note_synced(space, None);
                // At a relay, what is dated far ahead is held back: no stream is another, but what is shown of it.
                self.streams.store().note_all(space);
                self.refresh(space)?;
                Ok(code)
            }
            Err(error) => {
                self.note_synced(space, Some(error.to_string()));
                Err(error.into())
            }
        }
    }

    /// An invitation, good for a day: for another device of this person, or for another person. Whoever joins
    /// with it may do `permissions` once this device takes it in – none: it reads. They stay on this device, never in
    /// the invitation, and are at most what this device may do; only a device that may manage the members invites
    /// another person.
    pub fn invite(
        &self,
        space: &SpaceId,
        another_person: bool,
        permissions: &[Permission],
    ) -> Result<String, AppError> {
        self.not_acting()?;
        self.view(space)?;
        let mine = self.permissions(space)?.unwrap_or_default();
        if let Some(more) = permissions.iter().find(|p| !mine.contains(p)) {
            return Err(AppError::NotAllowed(format!("this device may not give {more:?}: it has not got it")));
        }
        Ok(self.streams.invite_with(space, another_person, permissions)?)
    }

    /// Asks to join a space with an invitation; its documents arrive once a device of it took this one in, at a later
    /// synchronisation. If the relay cannot be reached now, the request is kept and sent with the next one; why is in
    /// [`Workspace::spaces`].
    pub fn join(&mut self, invitation: &str, name: Option<&str>) -> Result<SpaceId, AppError> {
        self.not_acting()?;
        let name = self.name_or_own(name)?;
        match self.streams.join(invitation.trim(), name.as_deref(), None) {
            Ok(space) => {
                self.refresh(&space)?;
                Ok(space)
            }
            Err(error) => {
                let kept = self.streams.waiting()?.into_iter().find(|space| !self.views.contains_key(space));
                let Some(space) = kept else { return Err(error.into()) };
                self.refresh(&space)?;
                self.note_synced(&space, Some(error.to_string()));
                Ok(space)
            }
        }
    }

    /// Brings a space back to this device with its recovery code, when no other device of it is left.
    pub fn recover(
        &mut self,
        relay: &str,
        space: &SpaceId,
        code: &str,
        name: Option<&str>,
    ) -> Result<SyncReport, AppError> {
        self.not_acting()?;
        let name = self.name_or_own(name)?;
        let code: RecoveryCode =
            code.trim().parse().map_err(|_| AppError::NotFound("this is not a recovery code".into()))?;
        let report = self.streams.recover(relay.trim(), space, &code, name.as_deref())?;
        self.note_synced(space, None);
        self.refresh(space)?;
        Ok(report)
    }

    /// The persons of a space with their devices, as the roster on this device says.
    pub fn members(&self, space: &SpaceId) -> Result<Vec<Member>, AppError> {
        self.view(space)?;
        let roster = self.streams.roster(space)?;
        let me = self.streams.device_id(space).ok();
        let whoever = self.me(space).ok();
        let view = self.view(space)?;
        let mut members: Vec<Member> = roster
            .persons()
            .map(|person| {
                let devices: Vec<MemberDevice> = roster
                    .devices_of(&person.id)
                    .map(|device| MemberDevice {
                        id: device.id.hex(),
                        device: device.device.as_str().to_owned(),
                        name: device.name.clone(),
                        permissions: device.permissions.clone(),
                        server: device.server,
                        this: me.as_ref() == Some(&device.id),
                    })
                    .collect();
                let role = view.access.role_of(&person.id, None);
                let own = view.names.get(&person.id).cloned();
                Member {
                    person: person.id.to_string(),
                    named: own.is_some(),
                    name: own.or_else(|| person.name.clone()),
                    rights: view.access.roles().get(&role).map(|r| r.rights.clone()).unwrap_or_default(),
                    role,
                    you: whoever.as_ref() == Some(&person.id),
                    devices,
                }
            })
            .collect();
        members.sort_by(|a, b| b.you.cmp(&a.you).then_with(|| a.name.cmp(&b.name)));
        Ok(members)
    }

    /// Removes a person – by name or identity – or a single device – by its name, device name or identity; they get
    /// nothing written after. A person's documents go as `leaving` says ([`Workspace::remove_person`]). Returns the
    /// name of who was removed.
    pub fn remove_member(&mut self, space: &SpaceId, who: &str, leaving: Leaving) -> Result<String, AppError> {
        let who = who.trim();
        let members = self.members(space)?;
        let roster = self.streams.roster(space)?;
        if let Some(member) = members.iter().find(|m| m.person == who || m.name.as_deref() == Some(who)) {
            if member.you {
                return Err(AppError::NotAllowed("a person does not remove themselves".into()));
            }
            let person = roster.persons().find(|p| p.id.to_string() == member.person).expect("listed").id.clone();
            self.remove_person(space, &person, leaving)?;
            return Ok(member.name.clone().unwrap_or_else(|| member.person.clone()));
        }
        let device = members
            .iter()
            .flat_map(|m| &m.devices)
            .find(|d| d.id == who || d.device == who || d.name.as_deref() == Some(who));
        let Some(device) = device else {
            return Err(AppError::NotFound(format!("no person or device {who:?} in this space")));
        };
        if device.this {
            return Err(AppError::NotAllowed("a device does not remove itself".into()));
        }
        let id = roster.devices().find(|d| d.id.hex() == device.id).expect("listed").id;
        self.streams.remove_device(space, &id)?;
        Ok(device.name.clone().unwrap_or_else(|| device.device.clone()))
    }

    fn note_synced(&mut self, space: &SpaceId, problem: Option<String>) {
        self.synced.insert(space.clone(), Synced { at: now_ms(), problem });
    }

    /// Synchronises a space with its relay – first what waits here; how it went is kept for [`Workspace::spaces`].
    pub fn sync(&mut self, space: &SpaceId) -> Result<SyncReport, AppError> {
        self.view(space)?;
        let report = self.streams.sync(space);
        self.note_sync(space, report)
    }

    /// Notes how a synchronisation went and takes in what came – also with one that failed, up to where it did.
    fn note_sync(&mut self, space: &SpaceId, report: Result<SyncReport, SyncError>) -> Result<SyncReport, AppError> {
        match report {
            Ok(report) => {
                self.note_synced(space, None);
                self.refresh(space)?;
                Ok(report)
            }
            Err(error) => {
                self.note_synced(space, Some(error.to_string()));
                if self.streams.store().has_changes(space) {
                    self.refresh(space)?;
                }
                Err(error.into())
            }
        }
    }

    /// The spaces that are kept at a relay.
    pub(crate) fn spaces_at_a_relay(&self) -> Result<Vec<SpaceId>, AppError> {
        let mut spaces = Vec::new();
        for space in self.views.keys() {
            if self.streams.relay(space)?.is_some() {
                spaces.push(space.clone());
            }
        }
        Ok(spaces)
    }

    /// Whether a space has something to bring to its relay, or has to try again, or did not hear from it yet.
    pub(crate) fn has_to_synchronise(&self, space: &SpaceId) -> bool {
        self.synced.get(space).is_none_or(|synced| synced.problem.is_some())
            || self.streams.queued(space).is_ok_and(|queued| queued > 0)
    }

    /// Synchronises every space kept at a relay, each on its own: one that fails does not stop the others.
    pub fn sync_all(&mut self) -> Result<BTreeMap<SpaceId, Result<SyncReport, AppError>>, AppError> {
        let mut reports = BTreeMap::new();
        for space in self.spaces_at_a_relay()? {
            let report = self.sync(&space);
            reports.insert(space, report);
        }
        Ok(reports)
    }
}

/// A relay for a test.
#[cfg(test)]
pub(crate) fn test_relay() -> String {
    kernoid_relay::testing::start(CRYPT_DOMAIN.scheme)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A folder of its own for a test, removed after it.
    pub(crate) struct Scratch(pub PathBuf);

    impl Scratch {
        pub(crate) fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("aktujo-service-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            Scratch(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pdf(bytes: &[u8]) -> NewFile<'_> {
        NewFile { name: "Lease 2026.pdf", media_type: "application/pdf", bytes }
    }

    fn money(amount: &str) -> Value {
        Value::Money { amount: amount.into(), currency: "EUR".into() }
    }

    #[test]
    fn a_folder_of_another_format_is_left_as_it_is() {
        let scratch = Scratch::new("format");
        let keys = MemoryKeys::default();
        drop(Workspace::open(&scratch.0, &keys).unwrap());
        let file = scratch.0.join(FOLDER);
        let mine = fs::read_to_string(&file).unwrap();
        for (other, whose) in [(FORMAT - 1, "older"), (FORMAT + 1, "newer")] {
            let theirs = mine.replace(&format!("\"format\": {FORMAT}"), &format!("\"format\": {other}"));
            assert_ne!(theirs, mine);
            fs::write(&file, &theirs).unwrap();
            let database = fs::read(scratch.0.join(DATABASE)).unwrap();
            let error = Workspace::open(&scratch.0, &keys).err().unwrap().to_string();
            assert!(error.contains(whose), "{error}");
            assert_eq!(fs::read(scratch.0.join(DATABASE)).unwrap(), database);
        }
    }

    #[test]
    fn spaces_are_founded_named_and_listed() {
        let mut workspace = Workspace::in_memory("laptop").unwrap();
        assert!(workspace.spaces().unwrap().is_empty());
        let home = workspace.found_space(" Home ").unwrap();
        let work = workspace.found_space("Business").unwrap();
        workspace.rename_space(&work, "Business Ltd").unwrap();
        let spaces = workspace.spaces().unwrap();
        // In the order of their identities – within the same millisecond, that order is random.
        assert!(spaces.windows(2).all(|pair| pair[0].id < pair[1].id));
        let mut names: Vec<&str> = spaces.iter().map(|s| s.name.as_deref().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["Business Ltd", "Home"]);
        assert!(spaces.iter().all(|s| s.relay.is_none() && !s.waiting && s.queued > 0));
        assert!(spaces.iter().all(|s| s.permissions.as_ref().is_some_and(|p| p.contains(&Permission::Members))));
        assert!(matches!(workspace.found_space("  "), Err(AppError::Invalid(DomainError::EmptySpaceName))));
        assert!(workspace.documents(&home).unwrap().is_empty());
        let unknown: SpaceId = "0192f1e4-0000-7000-8000-0000000000b1".parse().unwrap();
        assert!(matches!(workspace.documents(&unknown), Err(AppError::NotFound(_))));
    }

    #[test]
    fn a_document_is_added_filed_versioned_and_binned() {
        let mut workspace = Workspace::in_memory("laptop").unwrap();
        let space = workspace.found_space("Home").unwrap();
        let added = workspace.add_document(&space, pdf(b"%PDF-1.7 lease")).unwrap();
        assert!(added.new);
        let id = added.document;
        assert_eq!(
            workspace.add_document(&space, pdf(b"%PDF-1.7 lease")).unwrap(),
            Added { document: id.clone(), new: false }
        );

        let document = workspace.document(&space, &id).unwrap();
        assert_eq!(document.title, "Lease 2026");
        assert_eq!(workspace.original(&document.current().original.hash).unwrap(), b"%PDF-1.7 lease");

        workspace.set_title(&space, &id, "Lease of the flat").unwrap();
        let flat = workspace.make_folder(&space, " Flat ", Owner::Space, None).unwrap();
        workspace.file(&space, &id, &flat).unwrap();
        workspace.file(&space, &id, &flat).unwrap();
        // A space has no kinds until someone defines them.
        assert!(matches!(workspace.set_kind(&space, &id, Some("contract")), Err(AppError::NotFound(_))));
        let contract = Kind::new("contract", "Contract", vec![FieldDef::new("deposit", "Deposit", FieldType::Money)]);
        workspace.define_kind(&space, contract).unwrap();
        workspace.set_kind(&space, &id, Some("contract")).unwrap();
        assert!(matches!(workspace.set_kind(&space, &id, Some("spaceship")), Err(AppError::NotFound(_))));
        assert!(matches!(
            workspace.set_field(&space, &id, "deposit", Value::Text("much".into())),
            Err(AppError::Value(ValueError::Type { .. }))
        ));
        workspace.set_field(&space, &id, "deposit", money("1500.00")).unwrap();
        assert!(matches!(
            workspace.set_field(&space, &id, "total", Value::Date("2026-02-30".into())),
            Err(AppError::Value(_))
        ));
        workspace.add_version(&space, &id, pdf(b"%PDF-1.7 lease, signed")).unwrap();

        let document = workspace.document(&space, &id).unwrap();
        assert_eq!(document.title, "Lease of the flat");
        let folders: Vec<&str> = workspace.folders_of(&space, &id).unwrap().iter().map(|f| f.name.as_str()).collect();
        assert_eq!(folders, ["Flat"]);
        assert_eq!(document.owner, Owner::Person(workspace.me(&space).unwrap()), "the adder's, as a new space offers");
        assert_eq!(document.kind.as_deref(), Some("contract"));
        assert_eq!(document.fields["deposit"].value(), Some(&money("1500.00")));
        assert_eq!(document.versions.len(), 2);

        workspace.unfile(&space, &id, &flat).unwrap();
        workspace.clear_field(&space, &id, "deposit").unwrap();
        workspace.trash(&space, &id).unwrap();
        assert!(workspace.documents(&space).unwrap().is_empty());
        assert_eq!(workspace.trashed(&space).unwrap().len(), 1);
        assert_eq!(workspace.spaces().unwrap()[0].trashed, 1);
        // The same bytes again find the document in the bin.
        assert!(!workspace.add_document(&space, pdf(b"%PDF-1.7 lease")).unwrap().new);
        workspace.restore(&space, &id).unwrap();
        let document = workspace.document(&space, &id).unwrap();
        assert!(workspace.folders_of(&space, &id).unwrap().is_empty());
        assert!(!document.fields.contains_key("deposit") && !document.trashed);
        assert!(workspace.problems(&space).unwrap().is_empty());
    }

    #[test]
    fn kinds_are_defined_changed_imported_and_removed_in_a_space() {
        let mut workspace = Workspace::in_memory("laptop").unwrap();
        let home = workspace.found_space("Home").unwrap();
        let music = workspace.found_space("Music").unwrap();
        assert!(workspace.kinds(&home).unwrap().is_empty());

        let id = workspace.add_kind(&home, " Research paper ").unwrap();
        assert_eq!(id, "research-paper");
        assert_eq!(workspace.add_kind(&home, "Research paper").unwrap(), "research-paper-2");
        let mut paper = workspace.kind(&home, &id).unwrap().clone();
        assert_eq!((paper.name.as_str(), paper.fields.len()), ("Research paper", 0));
        paper.fields.push(FieldDef::new("doi", "DOI", FieldType::Text));
        paper.title = vec![vec!["doi".into()]];
        workspace.define_kind(&home, paper.clone()).unwrap();
        assert_eq!(workspace.kind(&home, &id).unwrap(), &paper);
        let mut bad = paper.clone();
        bad.title = vec![vec!["journal".into()]];
        assert!(matches!(workspace.define_kind(&home, bad), Err(AppError::Kind(_))));

        // Kinds belong to their space; another takes them over by import.
        assert!(workspace.kinds(&music).unwrap().is_empty());
        let kinds = workspace.kinds(&home).unwrap();
        assert_eq!(workspace.import_kinds(&music, kinds.clone()).unwrap(), 2);
        assert_eq!(workspace.import_kinds(&music, kinds).unwrap(), 0, "nothing changed");
        assert_eq!(workspace.kinds(&music).unwrap().len(), 2);

        workspace.remove_kind(&home, "research-paper-2").unwrap();
        assert_eq!(workspace.kinds(&home).unwrap(), vec![paper]);
        assert!(matches!(workspace.remove_kind(&home, "research-paper-2"), Err(AppError::NotFound(_))));
        assert!(workspace.kind_problems(&home).unwrap().is_empty());
    }

    #[test]
    fn a_data_folder_is_encrypted_and_opens_only_with_its_key() {
        let scratch = Scratch::new("folder");
        let keys = MemoryKeys::default();
        let (space, id) = {
            let mut workspace = Workspace::open(&scratch.0, &keys).unwrap();
            let space = workspace.found_space("Home").unwrap();
            let id = workspace.add_document(&space, pdf(b"%PDF-1.7 a secret lease")).unwrap().document;
            workspace.set_title(&space, &id, "Confidential lease").unwrap();
            (space, id)
        };
        let reopened = Workspace::open(&scratch.0, &keys).unwrap();
        assert_eq!(reopened.document(&space, &id).unwrap().title, "Confidential lease");
        assert!(reopened.device().starts_with("device-"));

        // Nothing in the folder reads as what was written.
        let mut files = vec![scratch.0.clone()];
        while let Some(path) = files.pop() {
            if path.is_dir() {
                files.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            } else {
                let bytes = fs::read(&path).unwrap();
                for word in [&b"Confidential"[..], b"secret lease", b"Home"] {
                    assert!(!bytes.windows(word.len()).any(|w| w == word), "{} holds {word:?}", path.display());
                }
            }
        }
        assert!(matches!(Workspace::open(&scratch.0, &MemoryKeys::default()), Err(AppError::KeyMissing(_))));
    }
}
