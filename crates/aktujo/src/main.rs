// SPDX-License-Identifier: AGPL-3.0-or-later
//! The command line of aktujo: the terminal interface, the API with the web app, the API's description, and spaces,
//! templates, export and import without an interface. A relay is kernoid's (`docs/rfc/0012-on-kernoid.md`).

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use aktujo_service::{FileKeys, KeyStore, Reader, Syncer, SystemKeys, Watcher, Worker, Workspace, default_folder};
use kernoid_runtime::{
    bail,
    error::{Context, Result},
    format_err,
};

/// The licences of what others made and is in the program (`scripts/licenses.py`); the web app brings its own.
#[cfg(any(feature = "ocr", feature = "server"))]
const LICENSES: &str = include_str!("../licenses.txt");
#[cfg(not(any(feature = "ocr", feature = "server")))]
const LICENSES: &str = include_str!("../licenses-minimal.txt");

/// How often synchronised spaces are synchronised, besides after every change.
const SYNC_EVERY: Duration = Duration::from_secs(60);
/// How often the watched folders are looked at; a file is taken at the second look that finds it unchanged.
const LOOK_EVERY: Duration = Duration::from_secs(5);

kernoid_runtime::commands! {
    /// Your documents, kept safe – end to end.
    struct Cli {
        #[arg(command)]
        command: Command,
    }
}

kernoid_runtime::commands! {
    /// Where the documents are.
    struct Data {
        /// The data folder; by default `aktujo` in the folder for application data of this user. Its key is kept in the
        /// key store of the operating system.
        #[arg(long, conflicts = "memory")]
        data: Option<PathBuf>,
        /// A workspace in memory, gone when the program ends – to try it out.
        #[arg(long)]
        memory: bool,
        /// Keeps the data folder's key in this file instead of the key store of the operating system – for a server or
        /// a container. Made with a new key if it is not there; keep it apart from the data folder.
        #[arg(long, env = "AKTUJO_KEY_FILE", conflicts = "memory")]
        key_file: Option<PathBuf>,
    }
}

impl Data {
    /// The workspace, and reading and synchronising in the background on it.
    fn open(&self) -> Result<(Arc<Mutex<Workspace>>, aktujo_api::Background)> {
        let workspace = Arc::new(Mutex::new(self.workspace()?));
        let reader = Reader::builtin()?;
        let ocr = reader.ocr();
        let worker = Arc::new(Worker::start(workspace.clone(), reader));
        let syncer = Arc::new(Syncer::start(workspace.clone(), Some(worker.clone()), SYNC_EVERY));
        let watcher = Arc::new(Watcher::start(workspace.clone(), Some(worker.clone()), LOOK_EVERY));
        let background =
            aktujo_api::Background { worker: Some(worker), syncer: Some(syncer), watcher: Some(watcher), ocr };
        Ok((workspace, background))
    }

    /// The workspace alone.
    fn workspace(&self) -> Result<Workspace> {
        Ok(if self.memory {
            // A device name of its own, as a data folder gets: two trials can then share a space.
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.subsec_nanos();
            Workspace::in_memory(&format!("memory-{:08x}", nanos ^ std::process::id()))?
        } else {
            let folder = match &self.data {
                Some(folder) => folder.clone(),
                None => {
                    default_folder().context("no folder for application data is known here – give one with --data")?
                }
            };
            let keys: Box<dyn KeyStore> = match &self.key_file {
                Some(file) => Box::new(FileKeys::new(file)),
                None => Box::new(SystemKeys),
            };
            Workspace::open(&folder, keys.as_ref()).with_context(|| format!("the data folder {}", folder.display()))?
        })
    }
}

/// Exports one space or all, each into a folder or a ZIP of its own in `to`.
fn export(space: Option<&str>, to: &std::path::Path, zip: bool, data: &Data) -> Result<()> {
    let workspace = Mutex::new(data.workspace()?);
    let spaces = workspace.lock().map_err(|_| format_err!("the workspace"))?.spaces()?;
    let chosen: Vec<_> = spaces
        .into_iter()
        .filter(|s| space.is_none_or(|wanted| s.id.as_str() == wanted || s.name.as_deref() == Some(wanted)))
        .collect();
    if chosen.is_empty() {
        match space {
            Some(wanted) => bail!("no space {wanted:?}"),
            None => bail!("there is no space to export"),
        }
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64;
    for info in chosen {
        let name = aktujo_service::export_name(info.name.as_deref(), now);
        let exported = if zip {
            let path = to.join(format!("{name}.zip"));
            let file = std::fs::File::create_new(&path).with_context(|| format!("{}", path.display()))?;
            let mut sink = aktujo_service::Zip::new(std::io::BufWriter::new(file), &name);
            let exported = aktujo_service::export(&workspace, &info.id, &mut sink)?;
            println!("{}", path.display());
            exported
        } else {
            let path = to.join(&name);
            let mut sink = aktujo_service::Folder::create(&path).with_context(|| format!("{}", path.display()))?;
            let exported = aktujo_service::export(&workspace, &info.id, &mut sink)?;
            println!("{}", path.display());
            exported
        };
        print!("  {} documents, {} files", exported.documents, exported.files);
        if exported.missing > 0 {
            print!(", {} originals not on this device", exported.missing);
        }
        println!();
    }
    Ok(())
}

/// Lists the spaces – after founding one, if asked to.
fn spaces(found: Option<&str>, data: &Data) -> Result<()> {
    let mut workspace = data.workspace()?;
    if let Some(name) = found {
        let id = workspace.found_space(name)?;
        println!("founded {id}");
    }
    for space in workspace.spaces()? {
        let name = space.name.as_deref().unwrap_or("–");
        println!("{}  {name}  {} documents, {} in the bin", space.id, space.documents, space.trashed);
    }
    Ok(())
}

/// Reads an export back in, as a new space.
fn import(from: &std::path::Path, name: Option<&str>, data: &Data) -> Result<()> {
    let workspace = Mutex::new(data.workspace()?);
    let imported = if from.is_dir() {
        let mut files = aktujo_service::FolderFiles::open(from).with_context(|| format!("{}", from.display()))?;
        aktujo_service::import(&workspace, &mut files, name)?
    } else {
        let file = std::fs::File::open(from).with_context(|| format!("{}", from.display()))?;
        let mut files = aktujo_service::ZipFiles::open(std::io::BufReader::new(file))
            .with_context(|| format!("{}", from.display()))?;
        aktujo_service::import(&workspace, &mut files, name)?
    };
    println!("{}  {} kinds, {} documents", imported.space, imported.kinds, imported.documents);
    if imported.missing > 0 {
        println!("  {} versions were not in the export", imported.missing);
    }
    for skipped in &imported.skipped {
        println!("  not taken over: {skipped}");
    }
    Ok(())
}

/// The licences of the program and of the web app in it.
fn licenses() -> String {
    // Without a build of web/ there is nothing of it in the program either.
    let web = aktujo_web::WEB_APP.get("licenses.txt").and_then(|file| std::str::from_utf8(file.data()).ok());
    web.map_or(LICENSES.to_owned(), |web| format!("{LICENSES}{}\n{web}", "-".repeat(80)))
}

/// Lists the templates of a catalog – read now.
fn list_templates(source: &str) -> Result<()> {
    let catalog = aktujo_service::fetch_catalog(source)?;
    println!("{} – {}", catalog.source.name, catalog.source.description);
    for entry in &catalog.templates {
        let kinds: Vec<&str> = entry.kinds.iter().map(|k| k.name.as_str()).collect();
        println!("{:<24} {} – {}", entry.id, entry.name, kinds.join(", "));
    }
    Ok(())
}

/// Takes a template over and says what happened to each kind.
fn take_template(id: &str, space: &str, source: &str, data: &Data) -> Result<()> {
    let source = aktujo_service::source_url(source)?;
    let catalog = aktujo_service::fetch_catalog(&source)?;
    let entry =
        catalog.templates.iter().find(|t| t.id == id).with_context(|| format!("no template {id} in {source}"))?;
    let template = aktujo_service::fetch_template(&source, entry)?;
    let mut workspace = data.workspace()?;
    let space = space.parse().map_err(|_| format_err!("{space:?} is not the identity of a space"))?;
    let origin = aktujo_service::TemplateOrigin { source: Some(source), id: Some(id.to_owned()) };
    let plan = workspace.plan(&space, origin, &template)?;
    let changed = workspace.apply(&space, &plan, &Default::default())?;
    for kind in &plan.kinds {
        let conflicts = if kind.conflicts.is_empty() {
            String::new()
        } else {
            let items: Vec<&str> = kind.conflicts.iter().map(|c| c.item.as_str()).collect();
            format!(" – kept here: {}", items.join(", "))
        };
        println!("{:<16} {:?}{conflicts}", kind.id, kind.step);
    }
    println!("{changed} kinds changed");
    Ok(())
}

kernoid_runtime::commands! {
    enum Command {
        /// The terminal interface.
        Tui {
            #[arg(flatten)]
            data: Data,
        },
        /// The API and the web app: on this device, for whoever is at it – or, with `--config`, a server for
        /// organisations with accounts.
        Serve {
            /// The settings of a server for many people; without them, the server is this device's.
            #[arg(long, conflicts = "port", conflicts = "guests", conflicts = "guest_files", conflicts = "data", conflicts = "memory")]
            config: Option<PathBuf>,
            /// The port on 127.0.0.1.
            #[arg(long, default = "8071")]
            port: u16,
            /// Also serves the pages of guest links – and nothing else – at this address, e.g. `0.0.0.0:8073`; put a
            /// proxy with TLS in front of it.
            #[arg(long)]
            guests: Option<std::net::SocketAddr>,
            /// What guest links that do not allow downloading do with files that are neither PDFs nor pictures: `refuse`
            /// them; `download` – for these files the link then does not keep guests from it; or `show` them, without
            /// scripts – the guest's browser may then connect to other servers, and a file, perhaps of somebody else, can
            /// look like a page the guest knows.
            #[arg(long, default = "refuse")]
            guest_files: aktujo_api::OtherFiles,
            #[arg(flatten)]
            data: Data,
        },
        /// Makes the first organisation of a server and its administrator, and prints the link at which they choose a
        /// password – once: where it is made already, nothing changes.
        SetUp {
            /// The settings of the server.
            #[arg(long)]
            config: PathBuf,
            /// The organisation's name.
            #[arg(long)]
            organisation: String,
            /// The administrator's address; its domain becomes the organisation's.
            #[arg(long)]
            administrator: String,
            /// The administrator's name.
            #[arg(long)]
            name: Option<String>,
        },
        /// Prints the API's description in OpenAPI – what api/openapi.json holds.
        Openapi {
            /// That of a server for many people.
            #[arg(long)]
            server: bool,
        },
        /// Prints the licences of what others made and is in the program and its web app.
        Licenses,
        /// Exports a space – or every space – in aktujo's own open form: the state of every document as JSON, every
        /// version as it was added, what was read, and the events as they are. Nothing in it is encrypted.
        Export {
            /// The space, by its identity or name; every space if not given.
            #[arg(long)]
            space: Option<String>,
            /// The folder the export goes into, as a folder of its own named after the space and the day.
            #[arg(long, default = ".")]
            to: PathBuf,
            /// A ZIP instead of a folder.
            #[arg(long)]
            zip: bool,
            #[arg(flatten)]
            data: Data,
        },
        /// Lists the spaces of the data folder; with `--found`, founds one first.
        Spaces {
            /// The name of a space to found.
            #[arg(long)]
            found: Option<String>,
            #[arg(flatten)]
            data: Data,
        },
        /// Reads an export – a folder or a ZIP – back in, as a new space: the kinds, the documents with their versions,
        /// titles, confirmed kinds and fields, folders and the bin. The history starts anew; the text is read again.
        Import {
            /// The export: its folder, the folder it is in, or the ZIP.
            from: PathBuf,
            /// The name of the new space; by default the exported one's.
            #[arg(long)]
            name: Option<String>,
            #[arg(flatten)]
            data: Data,
        },
        /// Lists the templates of kinds in a catalog, read now – or, as `templates take <id> --space <space>`, takes one
        /// over into a space: kinds new there are added, kinds a person changed are merged with their changes kept, kinds
        /// gone from the template are kept – what the web app proposes without a choice.
        Templates {
            /// `take` to take a template over.
            #[arg(values = &["take"], requires = "id")]
            action: Option<String>,
            /// The template's ID, e.g. `aktujo.paperwork`.
            #[arg(requires = "space")]
            id: Option<String>,
            /// The space it is taken into, by its identity.
            #[arg(long, requires = "id")]
            space: Option<String>,
            /// The catalog; by default the official one.
            #[arg(long, default = aktujo_service::DEFAULT_SOURCE)]
            source: String,
            #[arg(flatten)]
            data: Data,
        },
    }
}

/// The server mode.
#[cfg(feature = "server")]
mod server {
    use std::path::Path;

    use kernoid_runtime::error::Result;
    use tokio::runtime::Runtime;

    pub fn run(config: &Path) -> Result<()> {
        Ok(Runtime::new()?.block_on(aktujo_server::run(config))?)
    }

    pub fn set_up(config: &Path, organisation: String, administrator: String, name: Option<String>) -> Result<()> {
        let settings = aktujo_server::Settings::load(config)?;
        let first = aktujo_server::First { organisation, administrator, name };
        let made = Runtime::new()?.block_on(aktujo_server::set_up(&settings, first))?;
        match made.link {
            Some(link) => println!("The administrator chooses a password here, once:\n{link}"),
            None if made.created => println!("made"),
            None => println!("The server is set up already; nothing was changed."),
        }
        Ok(())
    }

    pub fn openapi() -> Result<String> {
        Ok(aktujo_server::openapi())
    }
}

/// Without the server mode: what it is asked for is said to be elsewhere.
#[cfg(not(feature = "server"))]
mod server {
    use std::path::Path;

    use kernoid_runtime::{bail, error::Result};

    const NOT_HERE: &str = "this is aktujo-minimal – the server for many people is in aktujo";

    pub fn run(_: &Path) -> Result<()> {
        bail!("{NOT_HERE}")
    }

    pub fn set_up(_: &Path, _: String, _: String, _: Option<String>) -> Result<()> {
        bail!("{NOT_HERE}")
    }

    pub fn openapi() -> Result<String> {
        bail!("{NOT_HERE}")
    }
}

fn main() -> Result<()> {
    // First: files are read and drawn in processes of their own.
    aktujo_service::work_apart();
    match kernoid_runtime::cli::parse::<Cli>("aktujo", env!("CARGO_PKG_VERSION")).command {
        Command::Tui { data } => {
            let (workspace, background) = data.open()?;
            aktujo_tui::run(workspace, background.worker, background.syncer, background.watcher)?;
        }
        Command::Serve { config: Some(config), .. } => server::run(&config)?,
        Command::SetUp { config, organisation, administrator, name } => {
            server::set_up(&config, organisation, administrator, name)?
        }
        Command::Serve { config: None, port, guests, guest_files, data } => {
            if let Some((memory, needs)) = aktujo_service::short_of_memory() {
                let [memory, needs] = [memory, needs].map(|bytes| bytes >> 20);
                eprintln!("aktujo: {memory} MiB of memory are little to read files with; there should be {needs} MiB");
            }
            let (workspace, background) = data.open()?;
            let ready = |address: std::net::SocketAddr| println!("aktujo at http://{address} – Ctrl-C ends");
            let guest_pages = aktujo_api::guest_routes_with(workspace.clone(), guest_files);
            let app = aktujo_web::around(aktujo_api::routes(workspace, background.clone()));
            let served = tokio::runtime::Runtime::new()?.block_on(async {
                let api = aktujo_api::serve(app, port, ready);
                match guests {
                    None => api.await,
                    Some(address) => {
                        let ready = |address: std::net::SocketAddr| println!("guest links at http://{address}");
                        let (api, guests) = tokio::join!(api, aktujo_api::serve_guests(guest_pages, address, ready));
                        api.and(guests)
                    }
                }
            });
            background.stop();
            served?;
        }
        Command::Openapi { server: false } => println!("{}", aktujo_api::openapi()),
        Command::Openapi { server: true } => println!("{}", server::openapi()?),
        Command::Licenses => kernoid_runtime::cli::print_text(&licenses()),
        Command::Export { space, to, zip, data } => export(space.as_deref(), &to, zip, &data)?,
        Command::Spaces { found, data } => spaces(found.as_deref(), &data)?,
        Command::Import { from, name, data } => import(&from, name.as_deref(), &data)?,
        Command::Templates { action: _, id: Some(id), space: Some(space), source, data } => {
            take_template(&id, &space, &source, &data)?
        }
        Command::Templates { source, .. } => list_templates(&source)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Cli, Command, licenses};

    #[test]
    fn it_brings_the_licences_of_what_is_in_it() {
        let all = licenses();
        let has = |name: &str| all.lines().any(|line| line == name);
        assert!(has("Rust's standard library") && has("pdf.js (in hayro)") && has("tokio"));
        assert_eq!(has("tract-core"), cfg!(any(feature = "ocr", feature = "server")));
        // Its font: only aktujo's own web app has it, while kernoid's pages in the server are made with Svelte, too.
        assert_eq!(has("Space Mono"), aktujo_web::WEB_APP.get("index.html").is_some());
    }

    fn read(line: &str) -> Result<Command, u8> {
        kernoid_runtime::cli::read::<Cli>("aktujo", "0", line.split_whitespace(), |_| None)
            .map(|cli| cli.command)
            .map_err(|stop| stop.code)
    }

    #[test]
    fn commands_read_as_they_always_did() {
        assert!(matches!(read("serve --memory"), Ok(Command::Serve { port: 8071, guests: None, .. })));
        assert!(matches!(
            read("serve --guests 0.0.0.0:8073 --port 1"),
            Ok(Command::Serve { port: 1, guests: Some(_), guest_files: aktujo_api::OtherFiles::Refuse, .. })
        ));
        assert!(matches!(read("serve --config server.toml"), Ok(Command::Serve { config: Some(_), .. })));
        assert_eq!(read("serve --config server.toml --port 1").unwrap_err(), 2, "the settings say where");
        assert_eq!(read("serve --config server.toml --data d").unwrap_err(), 2);
        assert!(matches!(
            read("set-up --config s --organisation One --administrator ada@one.example"),
            Ok(Command::SetUp { name: None, .. })
        ));
        assert!(matches!(read("export --space Home --zip"), Ok(Command::Export { zip: true, .. })));
        assert!(matches!(read("templates"), Ok(Command::Templates { id: None, .. })));
        let take = read("templates take aktujo.paperwork --space s --data d").unwrap();
        assert!(matches!(take, Command::Templates { id: Some(_), space: Some(_), .. }));
        assert_eq!(read("templates take aktujo.paperwork").unwrap_err(), 2, "it needs a space");
        assert_eq!(read("templates give x --space s").unwrap_err(), 2);
        assert_eq!(read("tui --memory --data x").unwrap_err(), 2, "one or the other");
        assert_eq!(read("--version").unwrap_err(), 0);
    }
}
