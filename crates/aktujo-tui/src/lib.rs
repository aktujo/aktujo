// SPDX-License-Identifier: AGPL-3.0-or-later
//! The terminal interface of aktujo: the archive with the keyboard, and with the mouse – a click does what the key or
//! the row under it does, the wheel moves like the arrow keys; `m` hands the mouse back to the terminal (to select
//! text). It works through the workspace of `aktujo-service` only, like every other interface, and speaks the language
//! of the environment where it has its texts (`aktujo-i18n`), English otherwise.

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use ratatui::{
    Frame,
    crossterm::{
        event::{
            self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, MouseButton,
            MouseEvent, MouseEventKind,
        },
        execute,
    },
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, ListState, Paragraph, Wrap},
};

use aktujo_service::{
    After, AppError, Audience, Bin, Document, DocumentId, Entry, FieldDef, FieldType, Kind, LinkTerms, NewFile,
    Permission, ReadState, Reader, Search, SpaceId, SpaceInfo, SpaceRules, Standing, Syncer, Target, TemplateOrigin,
    Value, Watcher, Weighted, Worker, Workspace, date_of, kind_id,
};

mod texts;

pub use texts::Texts;

/// Why the interface ended with an error.
#[derive(Debug, thiserror::Error)]
pub enum TuiError {
    /// The terminal.
    #[error("terminal: {0}")]
    Terminal(#[from] std::io::Error),
    /// The workspace.
    #[error(transparent)]
    Workspace(#[from] AppError),
}

/// The name of a field type as it is typed.
/// An invitation as typed: `d` (another device of mine) or `p` (another person), then what whoever joins may do –
/// `w` write, `m` manage members, `u` delete for good; nothing: write, `r`: only read.
fn invitation_choice(typed: &str) -> Option<(bool, Vec<Permission>)> {
    let mut letters = typed.chars().filter(|c| !c.is_whitespace());
    let another_person = match letters.next()? {
        'd' => false,
        'p' => true,
        _ => return None,
    };
    let rest: Vec<char> = letters.collect();
    if rest.is_empty() {
        return Some((another_person, vec![Permission::Write]));
    }
    if rest == ['r'] {
        return Some((another_person, Vec::new()));
    }
    let mut permissions = Vec::new();
    for letter in rest {
        let permission = match letter {
            'w' => Permission::Write,
            'm' => Permission::Members,
            'u' => Permission::Purge,
            _ => return None,
        };
        if !permissions.contains(&permission) {
            permissions.push(permission);
        }
    }
    Some((another_person, permissions))
}

/// What a device may do, in words: its permissions joined by commas.
fn permission_texts(texts: &Texts, permissions: &std::collections::BTreeSet<Permission>) -> String {
    let words: Vec<String> = permissions
        .iter()
        .map(|p| match p {
            Permission::Write => texts.get("permissions.write"),
            Permission::Members => texts.get("permissions.members"),
            Permission::Purge => texts.get("permissions.purge"),
        })
        .collect();
    if words.is_empty() { texts.get("sync.readOnly") } else { words.join(", ") }
}

fn type_name(field_type: FieldType) -> &'static str {
    match field_type {
        FieldType::Text => "text",
        FieldType::Date => "date",
        FieldType::Money => "money",
        FieldType::Number => "number",
        FieldType::Flag => "flag",
    }
}

/// Edits the kinds of a space by a line of text (`tui.kindsHelp`):
///
/// ```text
/// + Letter                     a new kind
/// - letter                     removes a kind
/// letter = Business letter     renames it
/// letter + sender text Sender  adds a field: key, type (text, date, money, number, flag), name
/// letter - sender              removes a field
/// letter ~ invoice 6           a word that speaks for the kind, with its weight (0 removes it)
/// ```
fn edit_kinds(
    workspace: &mut Workspace,
    space: &aktujo_service::SpaceId,
    line: &str,
    texts: &Texts,
) -> Result<String, AppError> {
    let line = line.trim();
    let invalid = || AppError::NotFound(texts.get("tui.kindsHelp"));
    if line.is_empty() {
        return Ok(String::new());
    }
    if let Some(name) = line.strip_prefix('+') {
        let id = workspace.add_kind(space, name.trim())?;
        return Ok(texts.fill("tui.kindAdded", &[("id", &id)]));
    }
    if let Some(id) = line.strip_prefix('-') {
        workspace.remove_kind(space, id.trim())?;
        return Ok(String::new());
    }
    let (id, rest) = line.split_once(' ').ok_or_else(invalid)?;
    let mut kind: Kind = workspace.kind(space, id)?.clone();
    let rest = rest.trim();
    if let Some(name) = rest.strip_prefix('=') {
        kind.name = name.trim().to_owned();
    } else if let Some(field) = rest.strip_prefix('+') {
        let mut parts = field.split_whitespace();
        let key = kind_id(parts.next().ok_or_else(invalid)?);
        let field_type = match parts.next().ok_or_else(invalid)? {
            "text" => FieldType::Text,
            "date" => FieldType::Date,
            "money" => FieldType::Money,
            "number" => FieldType::Number,
            "flag" => FieldType::Flag,
            _ => return Err(invalid()),
        };
        let name: Vec<&str> = parts.collect();
        let name = if name.is_empty() { key.clone() } else { name.join(" ") };
        kind.fields.retain(|f| f.key != key);
        kind.fields.push(FieldDef::new(&key, &name, field_type));
    } else if let Some(key) = rest.strip_prefix('-') {
        let key = key.trim();
        kind.fields.retain(|f| f.key != key);
        for title in &mut kind.title {
            title.retain(|k| k != key);
        }
        kind.title.retain(|t| !t.is_empty());
    } else if let Some(word) = rest.strip_prefix('~') {
        let word = word.trim();
        let (word, weight) = match word.rsplit_once(' ') {
            Some((word, weight)) if weight.parse::<u32>().is_ok() => (word.trim(), weight.parse().expect("a number")),
            _ => (word, 1),
        };
        let word = word.to_lowercase();
        kind.words.retain(|w| w.word != word);
        if weight > 0 {
            kind.words.push(Weighted { word, weight });
        }
    } else {
        return Err(invalid());
    }
    workspace.define_kind(space, kind)?;
    Ok(String::new())
}

/// The actions at the bottom, each with its key and the key of its text – clickable as well.
const ACTIONS: [(char, &str); 33] = [
    ('/', "tui.search"),
    ('a', "tui.add"),
    ('t', "tui.title"),
    ('T', "tui.takeTitle"),
    ('k', "tui.kind"),
    ('c', "tui.chooseKind"),
    ('f', "tui.fields"),
    ('l', "tui.file"),
    ('u', "tui.unfile"),
    ('v', "tui.private"),
    ('L', "tui.lock"),
    ('G', "tui.link"),
    ('d', "tui.trash"),
    ('r', "reading.again"),
    ('P', "tui.purge"),
    ('b', "tui.showBin"),
    ('s', "tui.space"),
    ('n', "tui.newSpace"),
    ('A', "tui.kinds"),
    ('K', "tui.importKinds"),
    ('C', "tui.catalog"),
    ('W', "tui.watch"),
    ('I', "tui.improve"),
    ('E', "tui.export"),
    ('y', "tui.sync"),
    ('S', "tui.startSync"),
    ('i', "tui.invite"),
    ('j', "tui.join"),
    ('M', "tui.members"),
    ('X', "tui.removeMember"),
    ('N', "tui.deviceName"),
    ('m', "tui.mouse"),
    ('q', "tui.quit"),
];

/// The accent of aktujo/brand on dark – sealing-wax red, for areas only: the chosen row, the space and the keys,
/// with white text on it.
const ACCENT: Style = Style::new().bg(Color::Rgb(0xB3, 0x26, 0x2B)).fg(Color::White);

/// The devices that dated something too far ahead, each with how much and until when.
fn held_by(texts: &Texts, held: &aktujo_service::HeldBack) -> String {
    let of = |by: &aktujo_service::HeldBy| {
        let (count, day) = (by.changes.to_string(), aktujo_service::day_of(by.until));
        let name = by.name.as_deref().unwrap_or(&by.device);
        texts.fill("held.by", &[("name", name), ("count", &count), ("day", &day)])
    };
    held.by.iter().map(of).collect::<Vec<_>>().join(", ")
}

/// What is being typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prompt {
    Search,
    Add,
    Title,
    File,
    Unfile,
    Lock,
    PurgeAnyway,
    NewSpace,
    StartSync,
    Invite,
    Join,
    RemoveMember,
    DeviceName,
    ChooseKind,
    ImportKinds,
    Kinds,
    TakeTemplate,
    Watch,
    Improve,
    Export,
}

impl Prompt {
    fn text(self) -> &'static str {
        match self {
            Prompt::Search => "search",
            Prompt::Add => "tui.path",
            Prompt::Title => "doc.title",
            Prompt::File => "doc.fileInto",
            Prompt::Unfile => "tui.unfilePrompt",
            Prompt::Lock => "doc.lockReason",
            Prompt::PurgeAnyway => "tui.purgeAnyway",
            Prompt::NewSpace => "space.name",
            Prompt::StartSync => "tui.relay",
            Prompt::Invite => "tui.rights",
            Prompt::Join => "sync.invitationField",
            Prompt::RemoveMember => "tui.removeMember",
            Prompt::DeviceName => "settings.deviceName",
            Prompt::ChooseKind => "tui.chooseKindPrompt",
            Prompt::ImportKinds => "tui.importKindsPrompt",
            Prompt::Kinds => "tui.kindsPrompt",
            Prompt::TakeTemplate => "tui.catalogPrompt",
            Prompt::Watch => "tui.watchPrompt",
            Prompt::Improve => "tui.improvePrompt",
            Prompt::Export => "tui.exportPrompt",
        }
    }
}

/// A document in the list.
#[derive(Debug, Clone)]
struct Row {
    id: DocumentId,
    title: String,
    date: String,
    /// The name of its kind, confirmed or suggested.
    kind: Option<String>,
    reading: ReadState,
}

/// The state of the interface; drawing it is [`draw`], changing it [`App::key`] and [`App::mouse`].
#[derive(Debug)]
pub struct App {
    workspace: Arc<Mutex<Workspace>>,
    worker: Option<Arc<Worker>>,
    syncer: Option<Arc<Syncer>>,
    watcher: Option<Arc<Watcher>>,
    /// What the right side shows instead of the document: the sync and the members of the space, read from its relay
    /// when asked for – not at every frame.
    members: Option<Vec<Line<'static>>>,
    /// The templates of the catalog view, by the number shown: their source and entry.
    templates: Vec<(String, Entry)>,
    /// For titles offered from what was read: the rules only.
    titles: Reader,
    texts: Texts,
    spaces: Vec<SpaceInfo>,
    space: usize,
    words: String,
    bin: bool,
    rows: Vec<Row>,
    selected: Option<usize>,
    input: Option<(Prompt, String)>,
    /// Whether `message` is what one has to know for the input: then it is shown while that is open.
    explained: bool,
    /// The document [`Prompt::PurgeAnyway`] asks about, whatever is selected by the time it is answered.
    purging: Option<(SpaceId, DocumentId)>,
    message: String,
    /// Whether the interface has the mouse.
    pub mouse: bool,
    /// Whether to end.
    pub quit: bool,
    /// Where the last frame put the list, the spaces and the actions, for clicks.
    list: Rect,
    tabs: Vec<(Rect, usize)>,
    actions: Vec<(Rect, char)>,
}

/// The media type of a file by its extension.
fn media_type(path: &Path) -> &'static str {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match extension.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "tif" | "tiff" => "image/tiff",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// A value as it is read.
fn shown(value: &Value, texts: &Texts) -> String {
    match value {
        Value::Text(text) | Value::Date(text) | Value::Number(text) => text.clone(),
        Value::Money { amount, currency } => format!("{amount} {currency}"),
        Value::Flag(true) => texts.get("value.yes"),
        Value::Flag(false) => texts.get("value.no"),
    }
}

fn reading_key(state: ReadState) -> &'static str {
    match state {
        ReadState::Waiting => "reading.waiting",
        ReadState::Reading => "reading.reading",
        ReadState::Done => "reading.done",
        ReadState::Failed => "reading.failed",
        ReadState::Skipped => "reading.skipped",
    }
}

impl App {
    /// The interface on a workspace, in the language of `texts`; `worker` is woken when files are added, `syncer`
    /// after every change.
    pub fn new(
        workspace: Arc<Mutex<Workspace>>,
        worker: Option<Arc<Worker>>,
        syncer: Option<Arc<Syncer>>,
        texts: Texts,
    ) -> Self {
        let mut app = App {
            workspace,
            worker,
            syncer,
            watcher: None,
            members: None,
            templates: Vec::new(),
            titles: Reader::text_layer(),
            texts,
            spaces: Vec::new(),
            space: 0,
            words: String::new(),
            bin: false,
            rows: Vec::new(),
            selected: None,
            input: None,
            explained: false,
            purging: None,
            message: String::new(),
            mouse: true,
            quit: false,
            list: Rect::default(),
            tabs: Vec::new(),
            actions: Vec::new(),
        };
        app.reload();
        if app.spaces.is_empty() {
            app.message = app.texts.get("space.first");
            app.explain(Prompt::NewSpace);
        }
        app
    }

    fn lock(&self) -> MutexGuard<'_, Workspace> {
        self.workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The interface looks at the watched folders through `watcher` as soon as one is added.
    pub fn with_watcher(mut self, watcher: Option<Arc<Watcher>>) -> Self {
        self.watcher = watcher;
        self
    }

    /// Reads the spaces and the documents of the chosen one again, keeping the selected document.
    pub fn reload(&mut self) {
        let chosen = self.selected.and_then(|i| self.rows.get(i)).map(|r| r.id.clone());
        let workspace = self.workspace.clone();
        let workspace = workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.spaces = workspace.spaces().unwrap_or_default();
        self.space = self.space.min(self.spaces.len().saturating_sub(1));
        self.rows.clear();
        if let Some(space) = self.spaces.get(self.space) {
            let kinds = workspace.kinds(&space.id).unwrap_or_default();
            let search = Search {
                words: self.words.clone(),
                spaces: vec![space.id.clone()],
                bin: if self.bin { Bin::Inside } else { Bin::Outside },
                ..Search::default()
            };
            match workspace.search(&search) {
                Ok(hits) => {
                    for hit in hits {
                        let Ok(document) = workspace.document(&hit.space, &hit.document) else { continue };
                        self.rows.push(Row {
                            id: document.id.clone(),
                            title: document.title.clone(),
                            date: date_of(document),
                            kind: document
                                .kind
                                .as_ref()
                                .or(document.kind_suggestion.as_ref().map(|s| &s.kind))
                                .map(|id| kind_name(&kinds, id, self.texts.language())),
                            reading: workspace.read_state(&hit.space, &hit.document).unwrap_or(ReadState::Done),
                        });
                    }
                }
                Err(error) => self.message = error.to_string(),
            }
        }
        self.selected = match chosen.and_then(|id| self.rows.iter().position(|r| r.id == id)) {
            Some(at) => Some(at),
            None if self.rows.is_empty() => None,
            None => Some(self.selected.unwrap_or(0).min(self.rows.len() - 1)),
        };
    }

    /// Runs a command on the selected document and reports what went wrong.
    fn on_document(&mut self, command: impl FnOnce(&mut Workspace, &SpaceInfo, &Document) -> Result<(), AppError>) {
        let (Some(space), Some(row)) = (self.spaces.get(self.space), self.selected.and_then(|i| self.rows.get(i)))
        else {
            return;
        };
        let (space, id) = (space.clone(), row.id.clone());
        let result = {
            let mut workspace = self.lock();
            match workspace.document(&space.id, &id).cloned() {
                Ok(document) => command(&mut workspace, &space, &document),
                Err(error) => Err(error),
            }
        };
        if let Err(error) = result {
            self.message = error.to_string();
        }
        self.changed();
        self.reload();
    }

    /// Asks for an input, with `text` in it already.
    fn ask(&mut self, prompt: Prompt, text: String) {
        self.input = Some((prompt, text));
        self.explained = false;
    }

    /// Asks for an input with the message on the screen: what there is to choose from, or what is asked.
    fn explain(&mut self, prompt: Prompt) {
        self.ask(prompt, String::new());
        self.explained = true;
    }

    /// Purges a document. While changes about it are not shown yet, they are shown and a person confirms with their code –
    /// again, if it is another by then.
    fn purge(&mut self, space: &SpaceId, document: &DocumentId, code: Option<&str>) {
        let (purged, title) = {
            let mut workspace = self.lock();
            let title = workspace.document(space, document).map(|document| document.title.clone()).unwrap_or_default();
            let purged = match code {
                Some(code) => workspace.purge_confirmed(space, document, code),
                None => workspace.purge(space, document),
            };
            (purged, title)
        };
        match purged {
            Ok(()) => self.wake(),
            Err(AppError::HeldBack(held)) => {
                let asked = [("by", held_by(&self.texts, &held)), ("title", title)];
                let asked =
                    self.texts.fill("held.confirm", &asked.each_ref().map(|(key, value)| (*key, value.as_str())));
                let how = self.texts.fill("held.confirmPrompt", &[("code", &held.code)]);
                self.message = format!("{asked} – {how}");
                self.purging = Some((space.clone(), document.clone()));
                self.explain(Prompt::PurgeAnyway);
            }
            Err(error) => self.message = error.to_string(),
        }
        self.reload();
    }

    fn wake(&self) {
        if let Some(worker) = &self.worker {
            worker.wake();
        }
        self.changed();
    }

    fn changed(&self) {
        if let Some(syncer) = &self.syncer {
            syncer.written();
        }
    }

    /// Runs a command on the chosen space and shows what it says, or what went wrong.
    fn on_space(&mut self, command: impl FnOnce(&mut Workspace, &SpaceInfo) -> Result<String, AppError>) {
        let Some(space) = self.spaces.get(self.space).cloned() else { return };
        let result = command(&mut self.lock(), &space);
        match result {
            Ok(message) => self.message = message,
            Err(error) => self.message = error.to_string(),
        }
        if let Some(worker) = &self.worker {
            worker.wake();
        }
        self.reload();
        if self.members.is_some() {
            self.members = Some(self.sharing());
        }
    }

    /// Adds a file, or every file in a folder, to the chosen space.
    fn add(&mut self, path: &str) {
        let Some(space) = self.spaces.get(self.space).map(|s| s.id.clone()) else { return };
        let path = Path::new(path.trim());
        let files: Vec<_> = if path.is_dir() {
            match fs::read_dir(path) {
                Ok(entries) => entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file()).collect(),
                Err(error) => {
                    self.message = format!("{}: {error}", path.display());
                    return;
                }
            }
        } else {
            vec![path.to_owned()]
        };
        let (mut added, mut known) = (0, 0);
        for file in files {
            let bytes = match fs::read(&file) {
                Ok(bytes) => bytes,
                Err(error) => {
                    self.message = format!("{}: {error}", file.display());
                    continue;
                }
            };
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let new_file = NewFile { name: &name, media_type: media_type(&file), bytes: &bytes };
            let result = self.lock().add_document(&space, new_file);
            match result {
                Ok(done) if done.new => added += 1,
                Ok(_) => known += 1,
                Err(error) => self.message = error.to_string(),
            }
        }
        if added + known > 0 {
            let mut message = self.texts.fill("doc.added", &[("n", &added.to_string())]);
            if known > 0 {
                message = format!("{message}, {}", self.texts.fill("doc.known", &[("n", &known.to_string())]));
            }
            self.message = message;
        }
        self.wake();
        self.reload();
    }

    fn enter(&mut self, prompt: Prompt, text: String) {
        match prompt {
            Prompt::Search => {
                self.words = text;
                self.selected = Some(0);
                self.reload();
            }
            Prompt::Add => self.add(&text),
            Prompt::Title => self.on_document(|w, s, d| w.set_title(&s.id, &d.id, &text)),
            Prompt::File => self.on_document(|w, s, d| {
                let folder = w.folder_named(&s.id, &text)?;
                w.file(&s.id, &d.id, &folder)
            }),
            Prompt::Unfile => self.on_document(|w, s, d| {
                let found =
                    w.folders_of(&s.id, &d.id)?.into_iter().find(|f| f.name == text.trim()).map(|f| f.id.clone());
                match found {
                    Some(folder) => w.unfile(&s.id, &d.id, &folder),
                    None => Err(AppError::NotFound(format!("no folder {:?} holds it", text.trim()))),
                }
            }),
            Prompt::Lock => self.on_document(|w, s, d| w.lock(&s.id, &d.id, &text, None).map(|_| ())),
            Prompt::PurgeAnyway => {
                if let Some((space, document)) = self.purging.take() {
                    self.purge(&space, &document, Some(text.trim()));
                }
            }
            Prompt::StartSync => {
                let texts = self.texts.clone();
                // The address, and after a space the founding key, if the relay asks for one.
                let (relay, key) = match text.trim().split_once(char::is_whitespace) {
                    Some((relay, key)) => (relay, Some(key)),
                    None => (text.trim(), None),
                };
                self.on_space(|w, s| {
                    let code = w.start_sync(&s.id, relay, key)?;
                    Ok(texts.fill("tui.codeShown", &[("code", &code)]))
                });
            }
            Prompt::Invite => {
                let Some((another_person, permissions)) = invitation_choice(text.trim()) else {
                    self.message = self.texts.get("tui.rights");
                    return;
                };
                let texts = self.texts.clone();
                self.on_space(|w, s| {
                    let invitation = w.invite(&s.id, another_person, &permissions)?;
                    Ok(texts.fill("tui.invitationShown", &[("invitation", &invitation)]))
                });
            }
            Prompt::Join => {
                let result = self.lock().join(&text, None);
                match result {
                    Ok(id) => {
                        self.message = self.texts.get("sync.waiting");
                        self.reload();
                        self.space = self.spaces.iter().position(|s| s.id == id).unwrap_or(0);
                        self.reload();
                    }
                    Err(error) => self.message = error.to_string(),
                }
            }
            Prompt::RemoveMember => {
                self.on_space(|w, s| w.remove_member(&s.id, text.trim(), aktujo_service::Leaving::ToSpace))
            }
            Prompt::ChooseKind => {
                let language = self.texts.language().to_owned();
                self.on_document(|w, s, d| {
                    let wanted = text.trim().to_lowercase();
                    if wanted.is_empty() {
                        return w.set_kind(&s.id, &d.id, None);
                    }
                    let kinds = w.kinds(&s.id)?;
                    let kind = kinds
                        .iter()
                        .find(|k| k.id == wanted || k.name_in(&language).to_lowercase() == wanted)
                        .ok_or_else(|| AppError::NotFound(format!("no kind {:?}", text.trim())))?;
                    w.set_kind(&s.id, &d.id, Some(&kind.id))
                });
            }
            Prompt::Improve => self.improve(&text),
            Prompt::Export => {
                let Some(space) = self.spaces.get(self.space).cloned() else { return };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64);
                let folder =
                    std::path::Path::new(text.trim()).join(aktujo_service::export_name(space.name.as_deref(), now));
                let result = aktujo_service::Folder::create(&folder)
                    .map_err(AppError::from)
                    .and_then(|mut sink| aktujo_service::export(&self.workspace, &space.id, &mut sink));
                self.message = match result {
                    Ok(exported) => self.texts.fill(
                        "tui.exported",
                        &[("folder", &folder.display().to_string()), ("n", &exported.documents.to_string())],
                    ),
                    Err(error) => error.to_string(),
                };
            }
            Prompt::Watch => {
                let texts = self.texts.clone();
                self.on_space(|w, s| {
                    let folder = text.trim();
                    if folder.is_empty() {
                        for watch in w.watches()?.into_iter().filter(|watch| watch.space == s.id) {
                            w.remove_watch(&s.id, &watch.folder)?;
                        }
                        return Ok(texts.get("tui.watchNone"));
                    }
                    // `…/**`: with the subfolders.
                    let (folder, subfolders) = match folder.strip_suffix("**") {
                        Some(folder) => (folder.trim_end_matches(['/', '\\']), true),
                        None => (folder, false),
                    };
                    let folder = w.add_watch(&s.id, std::path::Path::new(folder), After::Leave, subfolders)?;
                    Ok(texts.fill("tui.watching", &[("folders", &folder.display().to_string())]))
                });
                if let Some(watcher) = &self.watcher {
                    watcher.wake();
                }
            }
            Prompt::TakeTemplate => {
                let chosen = text.trim().parse::<usize>().ok().and_then(|n| self.templates.get(n.wrapping_sub(1)));
                let Some((source, entry)) = chosen.cloned() else {
                    self.message = self.texts.get("tui.catalogNone");
                    return;
                };
                let texts = self.texts.clone();
                let template = aktujo_service::fetch_template(&source, &entry);
                self.on_space(|w, s| {
                    let origin = TemplateOrigin { source: Some(source.clone()), id: Some(entry.id.clone()) };
                    let plan = w.plan(&s.id, origin, &template?)?;
                    let changed = w.apply(&s.id, &plan, &Default::default())?;
                    let conflicts: usize = plan.kinds.iter().map(|k| k.conflicts.len()).sum();
                    let values = [("n", changed.to_string()), ("conflicts", conflicts.to_string())];
                    let values: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
                    Ok(texts.fill("tui.catalogTaken", &values))
                });
                self.members = None;
            }
            Prompt::Kinds => {
                let texts = self.texts.clone();
                self.on_space(|w, s| edit_kinds(w, &s.id, &text, &texts));
                self.members = Some(self.kinds_panel());
                self.explain(Prompt::Kinds);
            }
            Prompt::ImportKinds => {
                let texts = self.texts.clone();
                self.on_space(|w, s| {
                    let path = text.trim();
                    let bytes = std::fs::read(path).map_err(|e| AppError::NotFound(format!("{path}: {e}")))?;
                    let changed = w.import_file(&s.id, &bytes)?;
                    Ok(texts.fill("kinds.imported", &[("n", &changed.to_string())]))
                });
            }
            Prompt::DeviceName => {
                let result = self.lock().set_device_name(&text);
                self.message = match result {
                    Ok(()) => String::new(),
                    Err(error) => error.to_string(),
                };
            }
            Prompt::NewSpace => {
                let result = self.lock().found_space(&text);
                match result {
                    Ok(id) => {
                        self.message.clear();
                        self.reload();
                        self.space = self.spaces.iter().position(|s| s.id == id).unwrap_or(0);
                        self.reload();
                    }
                    Err(error) => self.message = error.to_string(),
                }
            }
        }
    }

    /// Handles a key.
    pub fn key(&mut self, key: KeyEvent) {
        if let Some((prompt, input)) = &mut self.input {
            match key.code {
                KeyCode::Enter => {
                    let (prompt, text) = (*prompt, std::mem::take(input));
                    self.input = None;
                    self.enter(prompt, text);
                }
                KeyCode::Esc => {
                    self.input = None;
                    if std::mem::take(&mut self.explained) {
                        self.message.clear();
                    }
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(c) => input.push(c),
                _ => {}
            }
            return;
        }
        let count = self.rows.len();
        let prompt = App::ask;
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('m') => self.mouse = !self.mouse,
            KeyCode::Char('n') => prompt(self, Prompt::NewSpace, String::new()),
            KeyCode::Char('j') => prompt(self, Prompt::Join, String::new()),
            KeyCode::Char('N') => {
                let name = self.lock().device_name().ok().flatten().unwrap_or_default();
                prompt(self, Prompt::DeviceName, name);
            }
            KeyCode::Char('s') if !self.spaces.is_empty() => {
                self.space = (self.space + 1) % self.spaces.len();
                self.selected = Some(0);
                self.reload();
            }
            _ if self.spaces.is_empty() => self.message = self.texts.get("tui.noSpace"),
            KeyCode::Char('/') => prompt(self, Prompt::Search, self.words.clone()),
            KeyCode::Char('y') => {
                let texts = self.texts.clone();
                self.on_space(|w, s| {
                    let report = w.sync(&s.id)?;
                    let (received, sent) = (report.received.to_string(), report.sent.to_string());
                    let mut message = texts.fill("sync.report", &[("received", &received), ("sent", &sent)]);
                    if !report.added.is_empty() {
                        let count = report.added.len().to_string();
                        message = format!("{message} – {}", texts.fill("sync.added", &[("count", &count)]));
                    }
                    if report.queued > 0 {
                        let count = report.queued.to_string();
                        message = format!("{message} – {}", texts.fill("sync.queued", &[("count", &count)]));
                    }
                    if report.waiting {
                        message = texts.get("sync.waiting");
                    }
                    Ok(message)
                });
            }
            KeyCode::Char('S') => prompt(self, Prompt::StartSync, String::new()),
            KeyCode::Char('i') => prompt(self, Prompt::Invite, String::new()),
            KeyCode::Char('X') => prompt(self, Prompt::RemoveMember, String::new()),
            KeyCode::Char('M') => {
                self.members = match self.members {
                    Some(_) => None,
                    None => Some(self.sharing()),
                }
            }
            KeyCode::Char('a') => prompt(self, Prompt::Add, String::new()),
            KeyCode::Char('K') => prompt(self, Prompt::ImportKinds, String::new()),
            KeyCode::Char('A') if !self.spaces.is_empty() => {
                self.members = Some(self.kinds_panel());
                self.message = self.texts.get("tui.kindsHelp");
                self.explain(Prompt::Kinds);
            }
            KeyCode::Char('E') => prompt(self, Prompt::Export, ".".into()),
            KeyCode::Char('W') => {
                let space = self.spaces.get(self.space).map(|s| s.id.clone());
                let watched: Vec<String> = self
                    .lock()
                    .watches()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|w| Some(&w.space) == space.as_ref())
                    .map(|w| w.folder.display().to_string())
                    .collect();
                self.message = match watched.is_empty() {
                    true => String::new(),
                    false => self.texts.fill("tui.watching", &[("folders", &watched.join(", "))]),
                };
                self.explain(Prompt::Watch);
            }
            KeyCode::Char('C') => {
                // Read now, when asked – the sources of this device that are on.
                let lines = self.catalog();
                self.members = Some(lines);
                if !self.templates.is_empty() {
                    prompt(self, Prompt::TakeTemplate, String::new());
                }
            }
            KeyCode::Char('b') => {
                self.bin = !self.bin;
                self.selected = Some(0);
                self.reload();
            }
            KeyCode::Down if count > 0 => self.selected = Some(self.selected.map_or(0, |s| (s + 1).min(count - 1))),
            KeyCode::Up if count > 0 => self.selected = Some(self.selected.map_or(0, |s| s.saturating_sub(1))),
            _ if self.selected.is_none() => {}
            KeyCode::Char('t') => {
                let title = self.selected.and_then(|i| self.rows.get(i)).map(|r| r.title.clone()).unwrap_or_default();
                prompt(self, Prompt::Title, title);
            }
            KeyCode::Char('l') => prompt(self, Prompt::File, String::new()),
            KeyCode::Char('L') => {
                let held =
                    self.spaces.get(self.space).zip(self.selected.and_then(|i| self.rows.get(i))).and_then(|(s, r)| {
                        let workspace = self.lock();
                        let document = workspace.document(&s.id, &r.id).ok()?;
                        document.locks.values().max_by_key(|h| h.at.clone()).map(|h| h.lock.id.clone())
                    });
                match held {
                    // Locked: the newest lock is lifted; else a reason is asked for.
                    Some(lock) => self.on_document(|w, s, d| w.unlock(&s.id, &d.id, &lock)),
                    None => prompt(self, Prompt::Lock, String::new()),
                }
            }
            KeyCode::Char('v') => self.on_document(|w, s, d| {
                let audience = if d.audience.is_private() { w.settings(&s.id)?.audience } else { Audience::private() };
                w.set_audience(&s.id, &d.id, audience)
            }),
            KeyCode::Char('G') => {
                let mut made = None;
                self.on_document(|w, s, d| {
                    let link =
                        w.make_link(&s.id, &Target::Document(d.id.clone()), LinkTerms::default(), &SpaceRules::none())?;
                    made = Some(link.path());
                    Ok(())
                });
                if let Some(path) = made {
                    self.message = self.texts.fill("tui.linkMade", &[("path", &path)]);
                }
            }
            KeyCode::Char('P') => {
                let chosen = self.spaces.get(self.space).zip(self.selected.and_then(|i| self.rows.get(i)));
                if let Some((space, document)) = chosen.map(|(space, row)| (space.id.clone(), row.id.clone())) {
                    self.purge(&space, &document, None);
                }
            }
            KeyCode::Char('I') => prompt(self, Prompt::Improve, String::new()),
            KeyCode::Char('c') => {
                let kinds = self.spaces.get(self.space).and_then(|s| self.lock().kinds(&s.id).ok()).unwrap_or_default();
                let language = self.texts.language().to_owned();
                let names: Vec<&str> = kinds.iter().map(|k| k.name_in(&language)).collect();
                self.message = if names.is_empty() { self.texts.get("kinds.none") } else { names.join(", ") };
                self.explain(Prompt::ChooseKind);
            }
            KeyCode::Char('u') => {
                let names =
                    self.spaces.get(self.space).zip(self.selected.and_then(|i| self.rows.get(i))).map(|(s, r)| {
                        let workspace = self.lock();
                        let folders = workspace.folders_of(&s.id, &r.id).unwrap_or_default();
                        folders.iter().map(|f| f.name.clone()).collect::<Vec<_>>().join(", ")
                    });
                self.message = names.unwrap_or_default();
                self.explain(Prompt::Unfile);
            }
            KeyCode::Char('T') => {
                let titles = Reader::text_layer();
                let language = self.texts.language().to_owned();
                self.on_document(|w, s, d| match w.suggested_title(&s.id, &d.id, &titles, &language)? {
                    Some(title) => w.set_title(&s.id, &d.id, &title),
                    None => Ok(()),
                });
            }
            KeyCode::Char('k') => self.on_document(|w, s, d| match &d.kind_suggestion {
                Some(suggestion) if d.kind.is_none() => w.set_kind(&s.id, &d.id, Some(&suggestion.kind)),
                _ => Ok(()),
            }),
            KeyCode::Char('f') => self.on_document(|w, s, d| {
                for (key, field) in &d.fields {
                    if let Some(suggestion) = &field.suggestion {
                        w.set_field(&s.id, &d.id, key, suggestion.value.clone())?;
                    }
                }
                Ok(())
            }),
            KeyCode::Char('r') => {
                self.on_document(|w, s, d| w.read_again(&s.id, &d.id));
                self.wake();
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                self.on_document(|w, s, d| if d.trashed { w.restore(&s.id, &d.id) } else { w.trash(&s.id, &d.id) });
                self.wake();
            }
            _ => {}
        }
    }

    /// Handles the mouse.
    pub fn mouse(&mut self, event: MouseEvent) {
        let at = Position::new(event.column, event.row);
        match event.kind {
            MouseEventKind::ScrollDown => self.key(KeyCode::Down.into()),
            MouseEventKind::ScrollUp => self.key(KeyCode::Up.into()),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(&(_, key)) = self.actions.iter().find(|(area, _)| area.contains(at)) {
                    self.key(KeyCode::Char(key).into());
                } else if let Some(&(_, space)) = self.tabs.iter().find(|(area, _)| area.contains(at)) {
                    self.space = space;
                    self.selected = Some(0);
                    self.reload();
                } else if self.input.is_none() && self.list.contains(at) {
                    let row = usize::from(at.y - self.list.y).checked_sub(1);
                    if let Some(row) = row.filter(|row| *row < self.rows.len()) {
                        self.selected = Some(row);
                    }
                }
            }
            _ => {}
        }
    }

    /// The lines that describe the sync of the chosen space and its members.
    /// Improves the newest version of the chosen document by letters: `p` find the sheet and correct its
    /// perspective, `d` straighten, `g` grey, `s` black and
    /// white, each `r` a quarter turn of every page clockwise.
    #[cfg(feature = "scan")]
    fn improve(&mut self, letters: &str) {
        let improve = aktujo_service::Improve {
            find_corners: letters.contains('p'),
            deskew: letters.contains('d'),
            colour: if letters.contains('s') {
                aktujo_service::Colour::BlackWhite
            } else if letters.contains('g') {
                aktujo_service::Colour::Grey
            } else {
                aktujo_service::Colour::Keep
            },
            turns: vec![(letters.matches('r').count() % 4) as u8; 1000],
            ..aktujo_service::Improve::default()
        };
        let texts = self.texts.clone();
        self.message.clear();
        self.on_document(|w, s, d| {
            let file = w.version_file(&s.id, &d.id, None)?;
            let written = aktujo_service::improved(&file, &improve)?;
            w.add_improved(&s.id, &d.id, &file.name, &written)
        });
        if self.message.is_empty() {
            self.message = texts.get("tui.improved");
        }
        if let Some(worker) = &self.worker {
            worker.wake();
        }
    }

    #[cfg(not(feature = "scan"))]
    fn improve(&mut self, _: &str) {
        self.message = self.texts.get("tui.noImprove");
    }

    /// The templates of the sources that are on, numbered, with how each stands in the space.
    fn catalog(&mut self) -> Vec<Line<'static>> {
        let texts = self.texts.clone();
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let mut lines = vec![Line::styled(texts.get("catalog.title"), bold)];
        self.templates.clear();
        let Some(space) = self.spaces.get(self.space).map(|s| s.id.clone()) else { return lines };
        let sources = self.lock().sources().unwrap_or_default();
        // Read without the workspace.
        let read: Vec<_> =
            sources.into_iter().filter(|s| s.on).map(|s| (aktujo_service::fetch_catalog(&s.url), s)).collect();
        let language = texts.language().to_owned();
        for (catalog, source) in read {
            let catalog = match catalog {
                Ok(catalog) => catalog,
                Err(error) => {
                    let problem = error.to_string();
                    lines.push(Line::from(
                        texts.fill("catalog.unreadable", &[("source", &source.url), ("problem", &problem)]),
                    ));
                    continue;
                }
            };
            for entry in catalog.templates {
                let standing = self.lock().standing(&space, &source.url, &entry).unwrap_or(Standing::New);
                let mark = match standing {
                    Standing::New => String::new(),
                    Standing::Taken => format!(" ({})", texts.get("catalog.standing.taken")),
                    Standing::Update => format!(" ({})", texts.get("catalog.standing.update")),
                };
                let official = source.is_default() && entry.author == aktujo_service::OFFICIAL_AUTHOR;
                let by = if official { texts.get("catalog.official") } else { entry.author.clone() };
                let name = entry.names.get(&language).unwrap_or(&entry.name).clone();
                let kinds: Vec<&str> =
                    entry.kinds.iter().map(|k| k.names.get(&language).unwrap_or(&k.name).as_str()).collect();
                let number = self.templates.len() + 1;
                lines.push(Line::from(format!("{number}. {name}{mark} – {by}")));
                lines.push(Line::from(format!("   {}", kinds.join(", "))));
                self.templates.push((source.url.clone(), entry));
            }
        }
        if self.templates.is_empty() {
            lines.push(Line::from(texts.get("catalog.empty")));
        }
        lines
    }

    /// The kinds of the space, with their fields and words – beside the list while they are edited.
    fn kinds_panel(&self) -> Vec<Line<'static>> {
        let texts = &self.texts;
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let mut lines = vec![Line::styled(texts.get("kinds.title"), bold)];
        let Some(space) = self.spaces.get(self.space) else { return lines };
        let kinds = self.lock().kinds(&space.id).unwrap_or_default();
        if kinds.is_empty() {
            lines.push(Line::from(texts.get("kinds.none")));
        }
        let language = texts.language().to_owned();
        for kind in kinds {
            lines.push(Line::styled(format!("{} ({})", kind.name_in(&language), kind.id), bold));
            for field in &kind.fields {
                lines.push(Line::from(format!(
                    "  {} – {}, {}",
                    field.key,
                    field.name_in(&language),
                    type_name(field.field_type)
                )));
            }
            if !kind.words.is_empty() {
                let words: Vec<String> = kind.words.iter().map(|w| format!("{} {}", w.word, w.weight)).collect();
                lines.push(Line::from(format!("  ≈ {}", words.join(", "))));
            }
        }
        lines
    }

    fn sharing(&self) -> Vec<Line<'static>> {
        let texts = &self.texts;
        let Some(space) = self.spaces.get(self.space) else { return Vec::new() };
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let mut lines = vec![Line::styled(texts.get("sync.title"), bold)];
        let Some(relay) = &space.relay else {
            lines.push(Line::from(texts.get("sync.notYet")));
            if space.queued > 0 {
                lines.push(Line::from(texts.fill("sync.queued", &[("count", &space.queued.to_string())])));
            }
            return lines;
        };
        lines.push(Line::from(texts.fill("sync.via", &[("relay", relay)])));
        if let Some(permissions) = &space.permissions {
            lines.push(Line::from(permission_texts(texts, permissions)));
        }
        if space.queued > 0 {
            lines.push(Line::from(texts.fill("sync.queued", &[("count", &space.queued.to_string())])));
        }
        if space.waiting {
            lines.push(Line::from(texts.get("sync.waiting")));
            return lines;
        }
        if let Some(problem) = space.synced.as_ref().and_then(|s| s.problem.as_ref()) {
            lines.push(Line::from(texts.fill("sync.problem", &[("problem", problem)])));
        }
        if let Some(held) = &space.held_back {
            let by = held_by(texts, held);
            let (count, day) = (held.changes.to_string(), aktujo_service::day_of(held.until));
            lines.push(Line::from(texts.fill("held.back", &[("count", &count), ("day", &day), ("by", &by)])));
        }
        lines.push(Line::default());
        lines.push(Line::styled(texts.get("sync.members"), bold));
        let members = self.lock().members(&space.id);
        match members {
            Ok(members) => {
                for member in members {
                    lines.push(Line::from(member.name.clone().unwrap_or_else(|| member.person.clone())));
                    for device in &member.devices {
                        let name = device.name.clone().unwrap_or_else(|| device.device.clone());
                        let me =
                            if device.this { format!(" ({})", texts.get("sync.thisDevice")) } else { String::new() };
                        let may = permission_texts(texts, &device.permissions);
                        lines.push(Line::from(format!("  {name}{me} – {may}")));
                    }
                }
            }
            Err(error) => lines.push(Line::from(error.to_string())),
        }
        lines
    }

    /// The lines that describe the selected document.
    fn details(&self) -> Vec<Line<'static>> {
        if let Some(lines) = &self.members {
            return lines.clone();
        }
        let texts = &self.texts;
        let (Some(space), Some(row)) = (self.spaces.get(self.space), self.selected.and_then(|i| self.rows.get(i)))
        else {
            return vec![Line::from(texts.get("doc.none"))];
        };
        let workspace = self.lock();
        let Ok(document) = workspace.document(&space.id, &row.id) else { return Vec::new() };
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let dim = Style::default().add_modifier(Modifier::DIM);
        let suggested = format!(" ({})", texts.get("doc.suggested"));
        let mut lines = vec![Line::styled(document.title.clone(), bold)];
        if let Ok(Some(title)) = workspace.suggested_title(&space.id, &row.id, &self.titles, texts.language()) {
            lines.push(Line::styled(texts.fill("doc.titleSuggestion", &[("title", &title)]), dim));
        }
        if document.trashed {
            lines.push(Line::from(texts.get("doc.inBin")));
        }
        lines.push(Line::from(format!("{}: {}", texts.get("doc.date"), row.date)));
        let kinds = workspace.kinds(&space.id).unwrap_or_default();
        let language = texts.language();
        let kind = match (&document.kind, &document.kind_suggestion) {
            (Some(kind), _) => kind_name(&kinds, kind, language),
            (None, Some(suggestion)) => format!("{}{suggested}", kind_name(&kinds, &suggestion.kind, language)),
            (None, None) => texts.get("doc.noKind"),
        };
        let of_kind = document.kind.as_ref().or(document.kind_suggestion.as_ref().map(|s| &s.kind));
        let of_kind = of_kind.and_then(|id| kinds.iter().find(|k| &k.id == id));
        lines.push(Line::from(format!("{}: {kind}", texts.get("doc.kind"))));
        let mut reading = texts.get(reading_key(row.reading));
        if let Some(read) = &document.current().read {
            if read.ocr {
                reading = format!("{reading}, {}", texts.get("reading.ocr"));
            }
            if read.unread > 0 {
                let values = [("unread", read.unread.to_string()), ("pages", read.pages.to_string())];
                let values: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
                reading = format!("{reading} – {}", texts.fill("reading.unread", &values));
            }
            if let Some(error) = &read.error {
                reading = format!("{reading}: {error}");
            }
        }
        lines.push(Line::styled(reading, dim));
        if !document.fields.is_empty() {
            lines.push(Line::default());
            lines.push(Line::styled(texts.get("doc.fields"), bold));
            for (key, field) in &document.fields {
                let name = of_kind.and_then(|k| k.field(key)).map_or(key.as_str(), |f| f.name_in(language));
                let value = match (&field.confirmed, &field.suggestion) {
                    (_, Some(suggestion)) => format!("{}{suggested}", shown(&suggestion.value, texts)),
                    (Some(confirmed), None) => shown(&confirmed.value, texts),
                    (None, None) => continue,
                };
                lines.push(Line::from(format!("{name}: {value}")));
            }
        }
        let folders: Vec<String> =
            workspace.folders_of(&space.id, &row.id).unwrap_or_default().iter().map(|f| f.name.clone()).collect();
        lines.push(Line::default());
        if !folders.is_empty() {
            lines.push(Line::from(format!("{}: {}", texts.get("doc.folders"), folders.join(", "))));
        }
        let owner = match document.owner.person() {
            None => texts.get("doc.ownerSpace"),
            Some(person) if workspace.me(&space.id).ok().as_ref() == Some(person) => texts.get("doc.ownerYou"),
            Some(person) => person.to_string(),
        };
        lines.push(Line::from(format!("{}: {owner}", texts.get("doc.owner"))));
        if document.audience.is_private() {
            lines.push(Line::from(texts.get("doc.private")));
        }
        for held in document.locks.values() {
            lines.push(Line::from(texts.fill("doc.lockedBecause", &[("reason", &held.lock.reason)])));
        }
        lines.push(Line::default());
        lines.push(Line::styled(texts.get("doc.versions"), bold));
        for (i, version) in document.versions.iter().enumerate() {
            let number = texts.fill("doc.version", &[("n", &(i + 1).to_string())]);
            let kb = version.original.size.div_ceil(1024);
            lines.push(Line::from(format!("{number}: {} ({kb} KB)", version.original.name)));
        }
        lines
    }
}

/// The name of the kind `id` in `language`, from the kinds of its space; the identity if the space has no such kind.
fn kind_name(kinds: &[Kind], id: &str, language: &str) -> String {
    kinds.iter().find(|k| k.id == id).map_or(id, |k| k.name_in(language)).to_owned()
}

/// Draws the interface and remembers where the clickable parts are.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let [tabs, body, input, bar] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(3), Constraint::Length(3), Constraint::Length(1)])
            .areas(frame.area());
    let [list, detail] = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(body);
    let highlight = ACCENT;

    app.tabs.clear();
    let mut spans = vec![Span::raw(" aktujo  ")];
    let mut x = tabs.x + 9;
    for (i, space) in app.spaces.iter().enumerate() {
        let marker = match (&space.relay, &space.synced) {
            (None, _) => "",
            _ if space.waiting => " …",
            (Some(_), Some(synced)) if synced.problem.is_some() => " !",
            _ if space.held_back.is_some() => " !",
            (Some(_), _) => " ⇅",
        };
        let text = format!(" {}{marker} ", space.name.as_deref().unwrap_or("…"));
        let width = text.chars().count() as u16;
        app.tabs.push((Rect::new(x, tabs.y, width, 1), i));
        spans.push(if i == app.space { Span::styled(text, highlight) } else { Span::raw(text) });
        spans.push(Span::raw(" "));
        x += width + 1;
    }
    frame.render_widget(Line::from(spans), tabs);

    let rows: Vec<ListItem> = app
        .rows
        .iter()
        .map(|row| {
            let marker = match row.reading {
                ReadState::Waiting | ReadState::Reading => "… ",
                ReadState::Failed => "! ",
                ReadState::Done | ReadState::Skipped => "  ",
            };
            let kind = row.kind.as_deref().map(|k| format!(" · {k}")).unwrap_or_default();
            ListItem::new(format!("{marker}{}  {}{kind}", row.date, row.title))
        })
        .collect();
    let mut title = app.texts.get(if app.bin { "bin.inside" } else { "bin.outside" });
    if !app.words.is_empty() {
        title = format!("{title} – {}: {}", app.texts.get("search"), app.words);
    }
    let mut state = ListState::default().with_selected(app.selected);
    frame.render_stateful_widget(
        List::new(rows).block(Block::bordered().title(format!(" {title} "))).highlight_style(highlight),
        list,
        &mut state,
    );
    app.list = list;
    // The line below has the input: what it is about is above the details meanwhile.
    let mut detailed = app.details();
    if app.input.is_some() && app.explained && !app.message.is_empty() {
        detailed.splice(0..0, [Line::styled(app.message.clone(), highlight), Line::default()]);
    }
    frame.render_widget(Paragraph::new(detailed).wrap(Wrap { trim: false }).block(Block::bordered()), detail);

    let text = match &app.input {
        Some((prompt, input)) => {
            format!("{}: {input}▏ ({})", app.texts.get(prompt.text()), app.texts.get("tui.enter"))
        }
        None => app.message.clone(),
    };
    frame.render_widget(Paragraph::new(text).block(Block::bordered()), input);

    app.actions.clear();
    let mut spans = Vec::new();
    let mut x = bar.x;
    for (key, label) in ACTIONS {
        let label = match key {
            'm' if !app.mouse => "tui.mouseOff",
            'b' if app.bin => "tui.showDocuments",
            _ => label,
        };
        let text = format!(" {key} {} ", app.texts.get(label));
        let width = text.chars().count() as u16;
        app.actions.push((Rect::new(x, bar.y, width, 1), key));
        spans.push(Span::styled(text, highlight));
        spans.push(Span::raw(" "));
        x += width + 1;
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).wrap(Wrap { trim: false }), bar);
}

/// Runs the terminal interface on a workspace until it is left, in the language of the environment.
pub fn run(
    workspace: Arc<Mutex<Workspace>>,
    worker: Option<Arc<Worker>>,
    syncer: Option<Arc<Syncer>>,
    watcher: Option<Arc<Watcher>>,
) -> Result<(), TuiError> {
    let mut app = App::new(workspace, worker, syncer, Texts::from_environment()).with_watcher(watcher);
    let mut terminal = ratatui::try_init()?;
    let mut mouse = false;
    let result = (|| -> Result<(), TuiError> {
        while !app.quit {
            if app.mouse != mouse {
                mouse = app.mouse;
                if mouse {
                    execute!(std::io::stdout(), EnableMouseCapture)?;
                } else {
                    execute!(std::io::stdout(), DisableMouseCapture)?;
                }
            }
            terminal.draw(|frame| draw(frame, &mut app))?;
            // Without input, the list is read again each second – so that reading in the background shows.
            if !event::poll(Duration::from_secs(1))? {
                app.reload();
                continue;
            }
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => app.key(key),
                Event::Mouse(event) if app.mouse => app.mouse(event),
                _ => {}
            }
        }
        Ok(())
    })();
    if mouse {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyModifiers};

    use super::*;

    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column, row, modifiers: KeyModifiers::NONE }
    }

    #[test]
    fn invitations_say_what_whoever_joins_may_do() {
        assert_eq!(invitation_choice("d"), Some((false, vec![Permission::Write])));
        assert_eq!(invitation_choice("p r"), Some((true, vec![])));
        assert_eq!(invitation_choice("pwmw"), Some((true, vec![Permission::Write, Permission::Members])));
        assert_eq!(invitation_choice("du"), Some((false, vec![Permission::Purge])));
        assert_eq!(invitation_choice("x"), None);
        assert_eq!(invitation_choice("dq"), None);
        assert_eq!(invitation_choice(""), None);
    }

    fn typed(app: &mut App, text: &str) {
        for c in text.chars() {
            app.key(KeyCode::Char(c).into());
        }
        app.key(KeyCode::Enter.into());
    }

    fn screen(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(buffer.area.width as usize)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>() + "\n")
            .collect()
    }

    #[test]
    fn the_archive_with_keys_and_clicks() {
        let folder = std::env::temp_dir().join(format!("aktujo-tui-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("Mietvertrag.pdf"), b"%PDF-1.7 lease").unwrap();
        fs::write(folder.join("Stromrechnung.pdf"), b"%PDF-1.7 bill").unwrap();

        let workspace = Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()));
        let mut app = App::new(workspace.clone(), None, None, Texts::of("de"));
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        // The first start asks for a space.
        assert_eq!(app.input.as_ref().map(|(p, _)| *p), Some(Prompt::NewSpace));
        typed(&mut app, "Zuhause");
        app.key(KeyCode::Char('a').into());
        typed(&mut app, folder.to_str().unwrap());
        assert_eq!(app.rows.len(), 2);
        assert_eq!(app.message, "2 hinzugefügt");
        app.key(KeyCode::Char('a').into());
        typed(&mut app, folder.join("Mietvertrag.pdf").to_str().unwrap());
        assert_eq!(app.message, "0 hinzugefügt, 1 waren schon da");

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("Zuhause"), "{}", screen(&terminal));
        // Search, label and rename the hit.
        app.key(KeyCode::Char('/').into());
        typed(&mut app, "miet");
        assert_eq!(app.rows.len(), 1);
        app.key(KeyCode::Char('l').into());
        typed(&mut app, "Wohnung");
        app.key(KeyCode::Char('L').into());
        typed(&mut app, "Signed");
        assert!(app.lock().document(&app.spaces[0].id, &app.rows[0].id).unwrap().is_locked());
        app.key(KeyCode::Char('L').into());
        assert!(!app.lock().document(&app.spaces[0].id, &app.rows[0].id).unwrap().is_locked(), "{}", app.message);
        app.key(KeyCode::Char('t').into());
        for _ in 0.."Mietvertrag".len() {
            app.key(KeyCode::Backspace.into());
        }
        typed(&mut app, "Lease");
        assert!(app.rows.is_empty(), "the search finds the old title no more");
        app.key(KeyCode::Char('/').into());
        for _ in 0..4 {
            app.key(KeyCode::Backspace.into());
        }
        typed(&mut app, "wohnung");
        assert_eq!(app.rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Lease"]);

        // Into the bin with a key, and the bin shown with a click on its action.
        app.key(KeyCode::Char('d').into());
        assert!(app.rows.is_empty());
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let (area, _) = *app.actions.iter().find(|(_, key)| *key == 'b').unwrap();
        app.mouse(click(area.x, area.y));
        assert!(app.bin);
        assert_eq!(app.rows.len(), 1);
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("Im Papierkorb"), "{}", screen(&terminal));

        // A second space, chosen by a click on its tab.
        app.key(KeyCode::Char('n').into());
        typed(&mut app, "Firma");
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let (area, first) =
            app.tabs.iter().copied().find(|(_, i)| app.spaces[*i].name.as_deref() == Some("Zuhause")).unwrap();
        app.mouse(click(area.x, area.y));
        assert_eq!(app.space, first);
        let (area, _) = *app.actions.iter().find(|(_, key)| *key == 'q').unwrap();
        app.mouse(click(area.x + 1, area.y));
        assert!(app.quit);
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn kinds_are_edited_by_lines() {
        let workspace = Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()));
        let mut app = App::new(workspace.clone(), None, None, Texts::of("en"));
        typed(&mut app, "Home");
        app.key(KeyCode::Char('A').into());
        assert_eq!(app.input.as_ref().map(|(p, _)| *p), Some(Prompt::Kinds));
        typed(&mut app, "+ Letter");
        assert_eq!(app.message, "Kind letter added");
        typed(&mut app, "letter = Business letter");
        typed(&mut app, "letter + sender text Sender");
        typed(&mut app, "letter + due day Due");
        assert!(app.message.starts_with("+ Name adds a kind"), "an unknown type: the help, {}", app.message);
        typed(&mut app, "letter + due date Due");
        typed(&mut app, "letter ~ dear sir 4");
        typed(&mut app, "letter ~ invoice");
        typed(&mut app, "letter ~ invoice 0");
        let space = app.spaces[0].id.clone();
        let kind = workspace.lock().unwrap().kind(&space, "letter").unwrap().clone();
        assert_eq!(kind.name, "Business letter");
        assert_eq!(
            kind.fields.iter().map(|f| (f.key.as_str(), f.field_type)).collect::<Vec<_>>(),
            [("sender", FieldType::Text), ("due", FieldType::Date)]
        );
        assert_eq!(kind.words, [Weighted { word: "dear sir".into(), weight: 4 }]);
        typed(&mut app, "letter - sender");
        assert_eq!(workspace.lock().unwrap().kind(&space, "letter").unwrap().fields.len(), 1);
        let panel: Vec<String> = app.members.clone().unwrap().iter().map(|l| l.to_string()).collect();
        assert!(panel.contains(&"Business letter (letter)".to_owned()), "{panel:?}");
        typed(&mut app, "- letter");
        assert!(workspace.lock().unwrap().kinds(&space).unwrap().is_empty());
        app.key(KeyCode::Esc.into());
        assert!(app.input.is_none());
    }

    #[test]
    fn what_there_is_to_choose_from_is_shown_while_it_is_typed() {
        let workspace = Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()));
        let mut app = App::new(workspace.clone(), None, None, Texts::of("en"));
        let mut terminal = Terminal::new(TestBackend::new(160, 24)).unwrap();
        let mut seen = |app: &mut App| {
            terminal.draw(|frame| draw(frame, app)).unwrap();
            screen(&terminal)
        };
        assert!(seen(&mut app).contains("Name your first space"), "the first start says what is asked");
        typed(&mut app, "Home");
        let space = app.spaces[0].id.clone();
        {
            let mut w = workspace.lock().unwrap();
            let file = NewFile { name: "Lease", media_type: "text/plain", bytes: b"Lease" };
            let document = w.add_document(&space, file).unwrap().document;
            let folder = w.make_folder(&space, "Flat", aktujo_service::Owner::Space, None).unwrap();
            w.file(&space, &document, &folder).unwrap();
        }
        app.reload();
        app.selected = Some(0);

        app.key(KeyCode::Char('c').into());
        assert!(seen(&mut app).contains("No kinds yet."));
        app.key(KeyCode::Esc.into());

        // How kinds are edited, then what became of each line, while the next is typed.
        app.key(KeyCode::Char('A').into());
        assert!(seen(&mut app).contains("+ Name adds a kind"));
        typed(&mut app, "+ Contract");
        typed(&mut app, "- nothing-like-it");
        let refused = app.message.clone();
        assert!(!refused.is_empty() && seen(&mut app).contains(&refused), "{refused}");
        app.key(KeyCode::Esc.into());
        app.members = None;

        // The names are nowhere else on the screen.
        assert!(!seen(&mut app).contains("Contract"));
        app.key(KeyCode::Char('c').into());
        assert!(seen(&mut app).contains("Contract"));
        app.key(KeyCode::Char('C').into());
        assert!(seen(&mut app).contains("Contract"), "also while it is typed");
        app.key(KeyCode::Esc.into());
        assert!(!seen(&mut app).contains("Contract"), "nothing is asked any more");

        app.key(KeyCode::Char('u').into());
        assert!(app.explained && app.message == "Flat");
        let lines = |screen: &str| screen.lines().filter(|line| line.contains("Flat")).count();
        let with = lines(&seen(&mut app));
        app.key(KeyCode::Esc.into());
        assert_eq!(with, lines(&seen(&mut app)) + 1);

        // What was said before is not about another input.
        app.message = "An old error".into();
        app.key(KeyCode::Char('t').into());
        assert!(!seen(&mut app).contains("An old error"));
        app.key(KeyCode::Esc.into());
        app.key(KeyCode::Char('W').into());
        assert!(!seen(&mut app).contains("An old error"), "no folder is watched");
    }

    #[test]
    fn what_is_not_shown_yet_is_shown_and_confirmed_before_it_is_deleted() {
        let year = 365 * 24 * 60 * 60 * 1000;
        let workspace = Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()));
        let mut app = App::new(workspace.clone(), None, None, Texts::of("en"));
        typed(&mut app, "Home");
        let space = app.spaces[0].id.clone();
        let [lease, bill] = ["Lease", "Bill"].map(|name| {
            let mut w = workspace.lock().unwrap();
            let file = NewFile { name, media_type: "text/plain", bytes: name.as_bytes() };
            let document = w.add_document(&space, file).unwrap().document;
            w.trash(&space, &document).unwrap();
            document
        });
        let url = kernoid_relay::testing::start(aktujo_service::CRYPT_DOMAIN.scheme);
        workspace.lock().unwrap().start_sync(&space, &url, None).unwrap();
        workspace.lock().unwrap().arrives_ahead(&space, Some(&lease), year).unwrap();
        let code = || workspace.lock().unwrap().document_held_back(&space, &lease).unwrap().unwrap().code;
        app.key(KeyCode::Char('b').into());
        app.selected = app.rows.iter().position(|row| row.id == lease);

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut seen = |app: &mut App| {
            terminal.draw(|frame| draw(frame, app)).unwrap();
            screen(&terminal)
        };
        app.key(KeyCode::Char('P').into());
        let (first, asked) = (code(), seen(&mut app));
        assert!(asked.contains("laptop: 1 until") && asked.contains(&first), "{asked}");
        // Another change came in meanwhile: it is asked anew.
        workspace.lock().unwrap().arrives_ahead(&space, Some(&lease), year).unwrap();
        typed(&mut app, &first);
        let (second, asked) = (code(), seen(&mut app));
        assert!(second != first && asked.contains("laptop: 2 until") && asked.contains(&second), "{asked}");
        app.key(KeyCode::Esc.into());
        assert!(workspace.lock().unwrap().document(&space, &lease).is_ok());

        // Another device takes the document out of the bin: the answer is about that one, not the one now in its place.
        app.key(KeyCode::Char('P').into());
        workspace.lock().unwrap().restore(&space, &lease).unwrap();
        app.reload();
        assert_eq!(app.rows[app.selected.unwrap()].id, bill);
        typed(&mut app, &second);
        assert!(workspace.lock().unwrap().document(&space, &bill).is_ok(), "nobody asked about it");
        assert!(workspace.lock().unwrap().document(&space, &lease).is_ok(), "{}", app.message);

        workspace.lock().unwrap().trash(&space, &lease).unwrap();
        app.reload();
        app.selected = app.rows.iter().position(|row| row.id == lease);
        app.key(KeyCode::Char('P').into());
        typed(&mut app, &code());
        assert!(workspace.lock().unwrap().document(&space, &lease).is_err(), "{}", app.message);
        assert_eq!(app.rows.len(), 1);
    }

    #[test]
    fn a_space_is_synchronised_and_shared() {
        let url = kernoid_relay::testing::start_with_key(aktujo_service::CRYPT_DOMAIN.scheme, "krf1.example");
        let workspace = Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()));
        let mut app = App::new(workspace.clone(), None, None, Texts::of("en"));
        typed(&mut app, "Home");
        app.key(KeyCode::Char('N').into());
        typed(&mut app, "Laptop");
        app.key(KeyCode::Char('S').into());
        typed(&mut app, &url);
        assert!(!app.message.starts_with("Recovery code"), "the relay asks for its key");
        app.key(KeyCode::Char('S').into());
        typed(&mut app, &format!("{url} krf1.example"));
        assert!(app.message.starts_with("Recovery code"), "{}", app.message);
        app.key(KeyCode::Char('i').into());
        typed(&mut app, "x");
        assert!(app.message.starts_with("Invite: d another device of mine, p another person;"), "{}", app.message);
        app.key(KeyCode::Char('i').into());
        typed(&mut app, "pr");
        assert!(app.message.starts_with(&format!("Invitation: {url}#streams=")), "{}", app.message);
        app.key(KeyCode::Char('y').into());
        assert_eq!(app.message, "0 received, 0 sent");
        app.key(KeyCode::Char('M').into());
        let shown: Vec<String> = app.details().iter().map(|l| l.to_string()).collect();
        let me = "  laptop (this device) – May write, May manage members, May delete for good";
        assert!(shown.contains(&me.to_owned()), "{shown:?}");
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("Home ⇅"), "{}", screen(&terminal));
    }
}
