// SPDX-License-Identifier: MIT
//! Reading in the background (`docs/rfc/0004-archive-0.1.md`, decisions 3, 4 and 6): the text of each document's
//! newest version is read with `aktujo-extract`, kept as an original of its own by hash – the positioned lines as JSON
//! – and linked to the version by a `document_read` event; then `aktujo-rules` suggests the kind and the fields.
//!
//! The queue is the state itself: a version waits while it has no reading, unless its document is not to be read – or, for a reader that can use OCR, while
//! its reading was made without OCR and left pages unread. So nothing is lost when the program stops, and a version
//! read by `aktujo-minimal` is read again by the full build where that helps. Reading happens outside the lock of the
//! workspace: [`Workspace::next_to_read`] hands out a [`Job`], [`Reader::read`] reads it, and
//! [`Workspace::finish_reading`] writes what came of it. [`Worker`] does this on a thread of its own.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use aktujo_core::doc::{Document, DocumentEvent, Original};
use aktujo_extract::{Extraction, Extractor, Method, Options, Page, Pure};
use aktujo_rules::{Recogniser, Rules};
use serde::{Deserialize, Serialize};

use crate::{
    AppError, DocumentId, Sha256Hash, SpaceId, StreamId, Workspace,
    apart::{Failed, Request, ask_until, works_apart},
    background::Threads,
    courier, fetching,
};

/// The format of the text that was read, as it is kept.
const TEXT_FORMAT: u32 = 1;

/// What was read, as it is kept: the pages with their positioned lines.
#[derive(Debug, Serialize, Deserialize)]
struct StoredText {
    format: u32,
    pages: Vec<Page>,
}

/// The most bytes of texts kept at hand.
const TEXTS: usize = 64 * 1024 * 1024;
/// How many texts are fetched before the search index is brought up to date with them.
const FETCHED: usize = 50;
/// After so many texts in a row that could not be fetched, the others are not tried: the relay's storage is away.
const FAILED: usize = 5;

/// Texts read from documents, at hand: those used last, as many as [`TEXTS`] allows. Not all at a server are: what is
/// missing is fetched ([`fetch_texts`]).
#[derive(Default)]
pub(crate) struct Texts {
    held: BTreeMap<Sha256Hash, (usize, Arc<Extraction>)>,
    /// The one used last at the end.
    order: VecDeque<Sha256Hash>,
    size: usize,
}

impl Texts {
    fn get(&mut self, hash: &Sha256Hash) -> Option<Arc<Extraction>> {
        let (_, text) = self.held.get(hash)?;
        let text = text.clone();
        self.order.retain(|other| other != hash);
        self.order.push_back(*hash);
        Some(text)
    }

    /// Keeps a text of `size` bytes – the last one always, however large it is.
    fn keep(&mut self, hash: Sha256Hash, size: usize, text: Arc<Extraction>) {
        if self.held.insert(hash, (size, text)).is_some() {
            return;
        }
        self.order.push_back(hash);
        self.size += size;
        while self.size > TEXTS && self.order.len() > 1 {
            let oldest = self.order.pop_front().expect("more than one");
            self.size -= self.held.remove(&oldest).map_or(0, |(size, _)| size);
        }
    }
}

/// Where a document is in reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadState {
    /// Its newest version waits to be read.
    Waiting,
    /// It is being read now.
    Reading,
    /// It was read.
    Done,
    /// Reading failed.
    Failed,
    /// It is not to be read ([`Adding::skip_reading`](crate::Adding::skip_reading)).
    Skipped,
}

/// A version to read, with its bytes.
#[derive(Clone)]
pub struct Job {
    /// The space.
    pub space: SpaceId,
    /// The document.
    pub document: DocumentId,
    /// The hash of the version's original.
    pub version: Sha256Hash,
    /// Its media type.
    pub media_type: String,
    bytes: Vec<u8>,
    whose: u64,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job").field("document", &self.document).field("version", &self.version).finish_non_exhaustive()
    }
}

/// After so many attempts at a version during which the program ended, it counts as one that cannot be read. More than
/// one, since a phone ends programs in the background for reasons of its own.
const ATTEMPTS: u32 = 3;
/// The device setting that holds the version being read, and how often it was begun.
const ATTEMPT: &str = "reading.attempt";

/// How text is read.
enum Reads {
    /// Where the program runs.
    Here(Box<dyn Extractor>),
    /// In a process of its own for each file ([`work_apart`](crate::work_apart)).
    Apart { ocr: bool },
}

/// What reads text and recognises documents.
pub struct Reader {
    reads: Reads,
    recogniser: Box<dyn Recogniser>,
    options: Options,
}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader").field("ocr", &self.ocr()).finish_non_exhaustive()
    }
}

impl Reader {
    /// A reader of the given extractor and recogniser.
    pub fn new(extractor: Box<dyn Extractor>, recogniser: Box<dyn Recogniser>) -> Self {
        Reader { reads: Reads::Here(extractor), recogniser, options: Options::default() }
    }

    /// The reader of this build: the backend `pure` with the models built in, if the build has OCR, and the rules
    /// of the kinds of each space. It reads in a process of its own for each file, so the program has to call
    /// [`work_apart`](crate::work_apart) before; it is an error if it did not.
    pub fn builtin() -> Result<Self, AppError> {
        if !works_apart() {
            return Err(AppError::Reading("the program has to call aktujo_service::work_apart() first in main".into()));
        }
        Reader::in_process()
    }

    /// The same for a program that cannot start itself again, as in tests or on iOS: without
    /// [`work_apart`](crate::work_apart) it reads where the program runs, and **a file made for it can take the
    /// program down**.
    pub fn in_process() -> Result<Self, AppError> {
        Reader::of(cfg!(feature = "ocr")).map_err(AppError::Reading)
    }

    fn of(ocr: bool) -> Result<Self, String> {
        let recogniser = Box::new(Rules::default());
        Ok(if works_apart() {
            Reader { reads: Reads::Apart { ocr }, recogniser, options: Options::default() }
        } else {
            Reader::new(Box::new(pure(ocr)?), recogniser)
        })
    }

    /// A reader of text layers only, with the rules of the kinds – what `aktujo-minimal` reads with.
    pub fn text_layer() -> Self {
        Reader::of(false).expect("no models to load")
    }

    /// The same, recognising documents with `recogniser` – a program's own code, after the rules of the kinds with
    /// `aktujo_rules::Chain`.
    pub fn with_recogniser(self, recogniser: Box<dyn Recogniser>) -> Self {
        Reader { recogniser, ..self }
    }

    /// Whether this reader can use OCR.
    pub fn ocr(&self) -> bool {
        match &self.reads {
            Reads::Here(extractor) => extractor.abilities().ocr,
            Reads::Apart { ocr } => *ocr,
        }
    }

    /// Reads a job – the slow part, outside the workspace.
    pub fn read(&self, job: &Job) -> Result<Extraction, String> {
        let going = AtomicBool::new(false);
        let read = match self.try_read(job, false, &going) {
            Err(Failed::Slow) => self.try_read(job, true, &going),
            read => read,
        };
        read.map_err(|failed| match failed {
            Failed::File(why) => why,
            failed => AppError::from(failed).to_string(),
        })
    }

    /// As [`read`](Self::read), only what is done soon or all of it (`patient`), and given up when `stop` is set.
    fn try_read(&self, job: &Job, patient: bool, stop: &AtomicBool) -> Result<Extraction, Failed> {
        match &self.reads {
            Reads::Here(extractor) => {
                let read = || extractor.extract(&job.bytes, &job.media_type, &self.options);
                let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(read));
                let read =
                    read.map_or_else(|_| Err("the file cannot be read".into()), |r| r.map_err(|e| e.to_string()));
                read.map_err(Failed::File)
            }
            Reads::Apart { ocr } => {
                let request = Request::Read { media_type: job.media_type.clone(), ocr: *ocr, patient };
                let answer = ask_until(&request, &[&job.bytes], job.whose, stop)?;
                serde_json::from_slice(&answer).map_err(|e| Failed::File(e.to_string()))
            }
        }
    }
}

/// What the process of its own does with a file.
pub(crate) fn answer(bytes: Vec<u8>, media_type: &str, ocr: bool, page: impl FnMut()) -> Result<Vec<u8>, String> {
    let read = pure(ocr)?.extract_with(bytes, media_type, &Options::default(), page).map_err(|e| e.to_string())?;
    Ok(serde_json::to_vec(&read).expect("text as JSON"))
}

/// The backend of this build, with the models built in if it is to use OCR.
fn pure(ocr: bool) -> Result<Pure, String> {
    #[cfg(feature = "ocr")]
    if ocr {
        return Pure::with_models(crate::models::MODELS).map_err(|e| e.to_string());
    }
    debug_assert!(!ocr, "no OCR in this build");
    Ok(Pure::new())
}

/// Whether the newest version of a document waits for a reader that can (`ocr`) or cannot use OCR.
fn waits(document: &Document, ocr: bool) -> bool {
    match &document.current().read {
        None => !document.skip_reading,
        Some(reading) => ocr && !reading.ocr && (reading.unread > 0 || reading.error.is_some()),
    }
}

impl Workspace {
    /// Where a document is in reading, as a reader of this build sees it.
    pub fn read_state(&self, space: &SpaceId, id: &DocumentId) -> Result<ReadState, AppError> {
        let document = self.document(space, id)?;
        if self.reading.contains(&(space.clone(), id.clone())) {
            return Ok(ReadState::Reading);
        }
        Ok(match &document.current().read {
            _ if self.waits(space, document, cfg!(feature = "ocr")) => ReadState::Waiting,
            Some(reading) if reading.error.is_some() => ReadState::Failed,
            None => ReadState::Skipped,
            _ => ReadState::Done,
        })
    }

    /// Lets a document that could not be read wait once more – read by a newer version, or with more memory, it may
    /// work – or one that was not to be read. One that was read is left as it is. Whoever asks wakes the [`Worker`].
    pub fn read_again(&mut self, space: &SpaceId, id: &DocumentId) -> Result<(), AppError> {
        self.may_write(space)?;
        let document = self.document(space, id)?;
        let unread = match &document.current().read {
            None => document.skip_reading,
            Some(reading) => reading.error.is_some(),
        };
        if unread {
            self.again.insert((space.clone(), id.clone()));
        }
        Ok(())
    }

    /// Whether a document waits to be read, also because somebody asked for it.
    fn waits(&self, space: &SpaceId, document: &Document, ocr: bool) -> bool {
        waits(document, ocr) || (!self.again.is_empty() && self.again.contains(&(space.clone(), document.id.clone())))
    }

    /// The next version to read, the documents added first first: of documents outside the bin, in spaces this
    /// device may write in, whose original is here. It counts as being read until [`Workspace::finish_reading`].
    pub fn next_to_read(&mut self, ocr: bool) -> Result<Option<Job>, AppError> {
        for (space, document, original) in self.waiting_to_read(ocr) {
            // Not here and the relay out of reach: another time.
            if let Some(bytes) = self.original_bytes(&original.hash).ok().flatten()
                && let Some(job) = self.begin_reading(space, document, original, bytes, ocr, false)?
            {
                return Ok(Some(job));
            }
        }
        Ok(None)
    }

    /// What waits to be read, the documents added first first.
    fn waiting_to_read(&self, ocr: bool) -> Vec<(SpaceId, DocumentId, Original)> {
        let mut waiting: Vec<(&SpaceId, &Document)> = Vec::new();
        for (space, view) in &self.views {
            if self.may_write(space).is_ok() {
                waiting.extend(view.documents.active().filter(|d| self.waits(space, d, ocr)).map(|d| (space, d)));
            }
        }
        waiting.sort_by(|a, b| a.1.added.cmp(&b.1.added));
        waiting.into_iter().map(|(s, d)| (s.clone(), d.id.clone(), d.current().original.clone())).collect()
    }

    /// Hands out a version that waits, with its bytes – unless it does no more. Read `apart`, it cannot end the program;
    /// otherwise it is noted, and one at which the program ended [`ATTEMPTS`] times is not tried again.
    fn begin_reading(
        &mut self,
        space: SpaceId,
        id: DocumentId,
        original: Original,
        bytes: Vec<u8>,
        ocr: bool,
        apart: bool,
    ) -> Result<Option<Job>, AppError> {
        let Ok(document) = self.document(&space, &id) else { return Ok(None) };
        if document.trashed || document.current().original.hash != original.hash || !self.waits(&space, document, ocr) {
            return Ok(None);
        }
        let (version, media_type, whose) = (original.hash, original.media_type, self.whose);
        let job = Job { space, document: id, version, media_type, bytes, whose };
        if !apart {
            let noted = self.streams.store().setting(None, ATTEMPT)?.unwrap_or_default();
            let before = noted.split_once(' ').filter(|(version, _)| *version == job.version.to_string());
            let before = before.and_then(|(_, times)| times.parse().ok()).unwrap_or(0);
            if before >= ATTEMPTS {
                self.write_failure(job, ocr, "the program ended while reading it")?;
                return Ok(None);
            }
            self.streams.store().set_setting(None, ATTEMPT, &format!("{} {}", job.version, before + 1))?;
        }
        self.reading.insert((job.space.clone(), job.document.clone()));
        Ok(Some(job))
    }

    /// Writes what reading a job gave: the text as an original, the `document_read` event, and – for the newest
    /// version – the suggestions of the reader's rules.
    pub fn finish_reading(
        &mut self,
        job: Job,
        result: Result<Extraction, String>,
        reader: &Reader,
    ) -> Result<(), AppError> {
        self.reading.remove(&(job.space.clone(), job.document.clone()));
        let Some(stream) = self.stream_of_reading(&job)? else { return Ok(()) };
        let text = match &result {
            Ok(extraction) => Some(self.keep_original(&job.space, &stream, &text_bytes(extraction))?),
            Err(_) => None,
        };
        self.write_reading(job, result, text, reader)
    }

    /// The stream of the document of a job; none if the version is gone.
    fn stream_of_reading(&self, job: &Job) -> Result<Option<StreamId>, AppError> {
        let document = self.document(&job.space, &job.document)?;
        if !document.versions.iter().any(|v| v.original.hash == job.version) {
            return Ok(None);
        }
        Ok(Some(self.stream_of(&job.space, &job.document)?))
    }

    fn write_reading(
        &mut self,
        job: Job,
        result: Result<Extraction, String>,
        text: Option<Sha256Hash>,
        reader: &Reader,
    ) -> Result<(), AppError> {
        self.streams.store().set_setting(None, ATTEMPT, "")?;
        self.again.remove(&(job.space.clone(), job.document.clone()));
        let ocr = reader.ocr();
        let extraction = match result {
            Ok(extraction) => extraction,
            Err(error) => return self.write_failure(job, ocr, &error),
        };
        let event = DocumentEvent::DocumentRead {
            document: job.document.clone(),
            version: job.version,
            text,
            ocr,
            pages: extraction.pages.len() as u32,
            unread: extraction.pages.iter().filter(|p| p.method == Method::None).count() as u32,
            error: None,
        };
        self.write_document(&job.space, &event)?;
        let document = self.document(&job.space, &job.document)?;
        if document.current().original.hash != job.version {
            return Ok(());
        }
        let suggestions = reader.recogniser.suggest(&self.kinds(&job.space)?, document, &extraction);
        for suggestion in suggestions {
            self.write_document(&job.space, &suggestion)?;
        }
        Ok(())
    }

    /// Writes that a version could not be read.
    fn write_failure(&mut self, job: Job, ocr: bool, error: &str) -> Result<(), AppError> {
        self.again.remove(&(job.space.clone(), job.document.clone()));
        let event = DocumentEvent::DocumentRead {
            document: job.document,
            version: job.version,
            text: None,
            ocr,
            pages: 0,
            unread: 0,
            error: Some(error.into()),
        };
        self.write_document(&job.space, &event)?;
        self.streams.store().set_setting(None, ATTEMPT, "")?;
        Ok(())
    }

    /// The text read from the newest version of a document, if it was read.
    pub fn read_text(&self, space: &SpaceId, id: &DocumentId) -> Result<Option<Extraction>, AppError> {
        let document = self.document(space, id)?;
        let Some(hash) = document.current().read.as_ref().and_then(|r| r.text) else {
            return Ok(None);
        };
        Ok(self.stored_text(&hash)?.map(Arc::unwrap_or_clone))
    }

    fn texts(&self) -> MutexGuard<'_, Texts> {
        self.texts.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The text kept under `hash`, if it is at hand and a space whoever asks sees names it.
    pub(crate) fn text_at_hand(&self, hash: &Sha256Hash) -> Option<Arc<Extraction>> {
        self.place_of(hash)?;
        self.texts().get(hash)
    }

    /// The text kept under `hash`: at hand, from this device or from the relay.
    pub(crate) fn stored_text(&self, hash: &Sha256Hash) -> Result<Option<Arc<Extraction>>, AppError> {
        if let Some(text) = self.text_at_hand(hash) {
            return Ok(Some(text));
        }
        let Some(bytes) = self.original_bytes(hash)? else {
            return Ok(None);
        };
        let stored: StoredText =
            serde_json::from_slice(&bytes).map_err(|e| AppError::Reading(format!("the text {hash}: {e}")))?;
        if stored.format != TEXT_FORMAT {
            return Err(AppError::Reading(format!("format {} of the text {hash} is not known", stored.format)));
        }
        let text = Arc::new(Extraction { pages: stored.pages });
        if self.courier.is_some() {
            self.texts().keep(*hash, bytes.len(), text.clone());
        }
        Ok(Some(text))
    }

    /// A better title than the file name, from the kind's name (in `language`, if it has one) and the fields its
    /// title is made of – offered while the title is still the file's; a person takes it with
    /// [`Workspace::set_title`].
    pub fn suggested_title(
        &self,
        space: &SpaceId,
        id: &DocumentId,
        reader: &Reader,
        language: &str,
    ) -> Result<Option<String>, AppError> {
        let document = self.document(space, id)?;
        if document.title != aktujo_core::title_of_file(&document.versions[0].original.name) {
            return Ok(None);
        }
        let Some(extraction) = self.read_text(space, id)? else {
            return Ok(None);
        };
        let kinds = self.kinds(space)?;
        let kind = document.kind.as_deref().or(document.kind_suggestion.as_ref().map(|s| s.kind.as_str()));
        let title = reader.recogniser.recognise(&kinds, &extraction, kind).title(&kinds, language);
        Ok(title.and_then(|t| aktujo_core::title(&t).ok()).filter(|t| *t != document.title))
    }
}

fn text_bytes(extraction: &Extraction) -> Vec<u8> {
    let stored = StoredText { format: TEXT_FORMAT, pages: extraction.pages.clone() };
    serde_json::to_vec(&stored).expect("text as JSON")
}

/// Reads every version that waits, one after the other – those that take long after the others. The workspace is locked
/// only between them, and not while a file is fetched from the relay of a server or a text brought there. Returns how
/// many were read.
pub fn read_all(workspace: &Mutex<Workspace>, reader: &Reader) -> Result<usize, AppError> {
    let going = AtomicBool::new(false);
    Ok(read_waiting(workspace, reader, false, &going, || {})? + read_waiting(workspace, reader, true, &going, || {})?)
}

/// Reads every version that waits: those that are done soon – of one that is not, `found_long` hears –, or those that
/// were not (`long`).
fn read_waiting(
    workspace: &Mutex<Workspace>,
    reader: &Reader,
    long: bool,
    stop: &AtomicBool,
    found_long: impl Fn(),
) -> Result<usize, AppError> {
    let lock = || workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let ocr = reader.ocr();
    let apart = matches!(reader.reads, Reads::Apart { .. });
    let mut count = 0;
    // Not here and the relay out of reach: another time.
    let mut missing = BTreeSet::new();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(count);
        }
        let next = {
            let workspace = lock();
            let mut waiting = workspace.waiting_to_read(ocr).into_iter();
            waiting.find(|(_, _, o)| !missing.contains(&o.hash) && workspace.long.contains(&o.hash) == long)
        };
        let Some((space, id, original)) = next else { return Ok(count) };
        let hash = original.hash;
        let Some(bytes) = fetching(lock, |w| w.original_bytes(&hash)).ok().flatten() else {
            missing.insert(hash);
            continue;
        };
        let job = lock().begin_reading(space, id, original, bytes, ocr, apart)?;
        let Some(job) = job else { continue };
        let result = reader.try_read(&job, long, stop);
        let stream = {
            let mut workspace = lock();
            workspace.reading.remove(&(job.space.clone(), job.document.clone()));
            if matches!(result, Err(Failed::Slow)) {
                workspace.long.insert(job.version);
                found_long();
                continue;
            }
            workspace.stream_of_reading(&job)?
        };
        let result = match result {
            Ok(extraction) => Ok(extraction),
            Err(Failed::File(why)) => Err(why),
            Err(failed) => return Err(failed.into()),
        };
        let Some(stream) = stream else { continue };
        let sealed = match &result {
            Ok(extraction) => {
                let bytes = text_bytes(extraction);
                Some((bytes.len(), courier::bring(lock, &job.space, &stream, &bytes)?))
            }
            Err(_) => None,
        };
        let mut workspace = lock();
        let text = match sealed {
            Some((size, sealed)) => {
                let text = workspace.note_original(&job.space, &stream, sealed)?;
                if let (Ok(extraction), true) = (&result, workspace.courier.is_some()) {
                    workspace.texts().keep(text, size, Arc::new(extraction.clone()));
                }
                Some(text)
            }
            None => None,
        };
        workspace.write_reading(job, result, text, reader)?;
        count += 1;
    }
}

/// Fetches the texts the search index of a server waits for, and brings it up to date with them. What cannot be fetched
/// now is tried again the next time, after the others.
fn fetch_texts(workspace: &Mutex<Workspace>, missing: &mut BTreeSet<Sha256Hash>) {
    let lock = || workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut wanted: Vec<(SpaceId, Sha256Hash)> = {
        let workspace = lock();
        workspace.wanted.iter().flat_map(|(space, texts)| texts.iter().map(|t| (space.clone(), *t))).collect()
    };
    wanted.sort_by_key(|(_, text)| missing.contains(text));
    let mut failed = 0;
    for some in wanted.chunks(FETCHED) {
        let mut spaces = BTreeSet::new();
        for (space, text) in some {
            if failed == FAILED {
                break;
            }
            match fetching(lock, |w| w.stored_text(text)) {
                Ok(_) => {
                    failed = 0;
                    missing.remove(text);
                    spaces.insert(space);
                }
                Err(_) => {
                    failed += 1;
                    missing.insert(*text);
                }
            }
        }
        for space in spaces {
            // One that is gone meanwhile has no index.
            let _ = lock().index_only(space, BTreeSet::new());
        }
    }
}

/// Reading on a thread of its own: it reads what waits when it starts and whenever it is woken – after adding, after
/// a sync. What takes long is read on another, so that the others need not wait for it. It stops when told to or
/// dropped, where files are read apart in the middle of one, otherwise after it. Dropped where a runtime of tokio runs,
/// that is not waited for.
#[derive(Debug)]
pub struct Worker {
    threads: Threads<()>,
    problem: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
}

impl Worker {
    /// Starts reading for `workspace` with `reader` – shared with other workspaces, it holds its models once.
    pub fn start(workspace: Arc<Mutex<Workspace>>, reader: impl Into<Arc<Reader>>) -> Self {
        let reader = reader.into();
        let (wake, woken) = mpsc::channel::<()>();
        let (wake_long, woken_long) = mpsc::channel::<()>();
        let problem = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let long = {
            let (workspace, reader, stop) = (workspace.clone(), reader.clone(), stop.clone());
            move || {
                while woken_long.recv().is_ok() {
                    while woken_long.try_recv().is_ok() {}
                    // What stops it – no process to be had, the storage away – stops the other, too, which says so; and
                    // it is woken again with it.
                    let _ = read_waiting(&workspace, &reader, true, &stop, || {});
                }
            }
        };
        let long = thread::Builder::new().name("aktujo-reading-long".into()).spawn(long).expect("a thread starts");
        let (seen, stopped) = (problem.clone(), stop.clone());
        let thread = thread::Builder::new()
            .name("aktujo-reading".into())
            .spawn(move || {
                let mut missing = BTreeSet::new();
                let read_long = || {
                    let _ = wake_long.send(());
                };
                loop {
                    fetch_texts(&workspace, &mut missing);
                    read_long();
                    let result = read_waiting(&workspace, &reader, false, &stopped, read_long);
                    *seen.lock().expect("not poisoned") = result.err().map(|e| e.to_string());
                    if woken.recv().is_err() {
                        return;
                    }
                    while woken.try_recv().is_ok() {}
                }
            })
            .expect("a thread starts");
        Worker { threads: Threads::new(wake, vec![thread, long]), problem, stop }
    }

    /// Reads what waits now.
    pub fn wake(&self) {
        self.threads.wake(());
    }

    /// Ends it, and waits until it has.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.threads.stop();
    }

    /// Why the last round of reading stopped, if it failed.
    pub fn problem(&self) -> Option<String> {
        self.problem.lock().expect("not poisoned").clone()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // The threads are told to stop as they are dropped.
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, NewFile, Value};

    /// A one-page PDF; `lines` in Helvetica from the top, or a grey box without text if there are none.
    fn pdf(lines: &[&str]) -> Vec<u8> {
        let content = if lines.is_empty() {
            "0.5 g 100 100 200 200 re f".to_owned()
        } else {
            let shown: Vec<String> = lines.iter().map(|l| format!("({l}) Tj 0 -30 Td")).collect();
            format!("BT /F1 18 Tf 72 720 Td {} ET", shown.join(" "))
        };
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R \
             >> >> >>"
                .to_owned(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![];
        for (i, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{object}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for offset in offsets {
            out.extend(format!("{offset:010} 00000 n \n").bytes());
        }
        out.extend(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes(),
        );
        out
    }

    fn file<'a>(name: &'a str, bytes: &'a [u8]) -> NewFile<'a> {
        NewFile { name, media_type: "application/pdf", bytes }
    }

    const INVOICE: [&str; 6] = [
        "Stadtwerke Musterstadt GmbH",
        "Invoice",
        "Invoice number: RE-2026-0042",
        "Invoice date: 05.11.2026",
        "Total amount: 119.00 EUR",
        "Thank you for your order.",
    ];

    /// A kind as a person or a template defines it – a space has none of its own.
    fn invoice() -> Kind {
        serde_json::from_value(serde_json::json!({
            "id": "invoice", "name": "Invoice", "names": {"de": "Rechnung"},
            "fields": [
                {"key": "issuer", "name": "Issuer", "type": "text", "find": [{"way": "sender", "markers": ["gmbh"]}]},
                {"key": "number", "name": "Number", "type": "text", "code": true,
                 "find": [{"way": "label", "labels": ["invoice number"]}]},
                {"key": "date", "name": "Date", "type": "date", "find": [{"way": "label", "labels": ["invoice date"]}]},
                {"key": "total", "name": "Total", "type": "money",
                 "find": [{"way": "largest", "labels": ["total amount"]}]}
            ],
            "words": [{"word": "invoice", "weight": 6}, {"word": "invoice number", "weight": 4}],
            "title": [["issuer"], ["date"]]
        }))
        .unwrap()
    }

    #[test]
    fn without_kinds_nothing_is_suggested() {
        let workspace = Mutex::new(Workspace::in_memory("laptop").unwrap());
        let (space, id) = {
            let mut w = workspace.lock().unwrap();
            let space = w.found_space("Home").unwrap();
            (space.clone(), w.add_document(&space, file("scan.pdf", &pdf(&INVOICE))).unwrap().document)
        };
        assert_eq!(read_all(&workspace, &Reader::text_layer()).unwrap(), 1);
        let w = workspace.lock().unwrap();
        let document = w.document(&space, &id).unwrap();
        assert_eq!((&document.kind_suggestion, document.fields.len()), (&None, 0));
    }

    #[test]
    fn a_document_is_read_and_its_kind_and_fields_suggested() {
        let workspace = Mutex::new(Workspace::in_memory("laptop").unwrap());
        let reader = Reader::text_layer();
        let (space, id) = {
            let mut w = workspace.lock().unwrap();
            let space = w.found_space("Home").unwrap();
            assert_eq!(w.import_kinds(&space, vec![invoice()]).unwrap(), 1);
            let id = w.add_document(&space, file("scan_0001.pdf", &pdf(&INVOICE))).unwrap().document;
            assert_eq!(w.read_state(&space, &id).unwrap(), ReadState::Waiting);
            (space, id)
        };
        assert_eq!(read_all(&workspace, &reader).unwrap(), 1);
        assert_eq!(read_all(&workspace, &reader).unwrap(), 0, "nothing is read twice");

        let w = workspace.lock().unwrap();
        assert_eq!(w.read_state(&space, &id).unwrap(), ReadState::Done);
        let document = w.document(&space, &id).unwrap();
        let reading = document.current().read.clone().unwrap();
        assert_eq!((reading.pages, reading.unread, reading.ocr, reading.error), (1, 0, false, None));
        let text = w.read_text(&space, &id).unwrap().unwrap();
        assert_eq!(text.pages[0].method, Method::TextLayer);
        assert!(text.text().contains("Total amount: 119.00 EUR"), "{}", text.text());
        // The text is kept as an original by its hash, so that it synchronises.
        assert!(w.original(&reading.text.unwrap()).is_ok());

        assert_eq!(document.kind_suggestion.as_ref().map(|s| s.kind.as_str()), Some("invoice"));
        let total = document.fields.get("total").and_then(|f| f.suggestion.as_ref()).map(|s| &s.value);
        assert_eq!(total, Some(&Value::Money { amount: "119.00".into(), currency: "EUR".into() }));
        assert_eq!(document.kind, None, "suggested, not confirmed");
        let title = w.suggested_title(&space, &id, &reader, "en").unwrap().unwrap();
        assert_eq!(title, "Invoice · Stadtwerke Musterstadt GmbH · 2026-11-05");
        let title = w.suggested_title(&space, &id, &reader, "de").unwrap().unwrap();
        assert!(title.starts_with("Rechnung · "), "{title}");

        // What was read is found, with the words around it.
        let search = crate::Search { words: "RE-2026-0042".into(), ..crate::Search::default() };
        let hits = w.search(&search).unwrap();
        assert_eq!(hits.iter().map(|h| &h.document).collect::<Vec<_>>(), [&id]);
        assert!(hits[0].excerpt.iter().any(|p| p.hit && p.text == "RE-2026-0042"), "{:?}", hits[0].excerpt);
        let search = crate::Search { words: "thank order".into(), ..crate::Search::default() };
        assert_eq!(w.search(&search).unwrap().len(), 1);
    }

    #[test]
    fn a_page_without_text_waits_for_ocr_and_failures_are_kept() {
        let workspace = Mutex::new(Workspace::in_memory("laptop").unwrap());
        let (space, scan, broken) = {
            let mut w = workspace.lock().unwrap();
            let space = w.found_space("Home").unwrap();
            let scan = w.add_document(&space, file("scan.pdf", &pdf(&[]))).unwrap().document;
            let broken = w.add_document(&space, file("broken.pdf", b"not a PDF")).unwrap().document;
            (space, scan, broken)
        };
        assert_eq!(read_all(&workspace, &Reader::text_layer()).unwrap(), 2);
        {
            let w = workspace.lock().unwrap();
            let reading = w.document(&space, &scan).unwrap().current().read.clone().unwrap();
            assert_eq!((reading.pages, reading.unread, reading.ocr), (1, 1, false));
            let failed = w.document(&space, &broken).unwrap().current().read.clone().unwrap();
            assert!(failed.error.is_some() && failed.text.is_none());
            if !cfg!(feature = "ocr") {
                assert_eq!(w.read_state(&space, &broken).unwrap(), ReadState::Failed);
            }
        }
        // A reader with OCR reads both again: the page without text and the one that failed.
        #[cfg(feature = "ocr")]
        {
            assert!(matches!(Reader::builtin(), Err(AppError::Reading(_))), "nobody called work_apart");
            let reader = Reader::in_process().unwrap();
            assert!(reader.ocr());
            assert_eq!(read_all(&workspace, &reader).unwrap(), 2);
            assert_eq!(read_all(&workspace, &reader).unwrap(), 0);
            let w = workspace.lock().unwrap();
            assert!(w.document(&space, &scan).unwrap().current().read.as_ref().unwrap().ocr);
            assert_eq!(w.read_state(&space, &scan).unwrap(), ReadState::Done);
            assert_eq!(w.read_state(&space, &broken).unwrap(), ReadState::Failed);
        }
    }

    #[test]
    fn what_failed_is_read_again_once_somebody_asks() {
        let workspace = Mutex::new(Workspace::in_memory("laptop").unwrap());
        let reader = Reader::text_layer();
        let (space, broken, good) = {
            let mut w = workspace.lock().unwrap();
            let space = w.found_space("Home").unwrap();
            let broken = w.add_document(&space, file("broken.pdf", b"not a PDF")).unwrap().document;
            let good = w.add_document(&space, file("good.pdf", &pdf(&["good"]))).unwrap().document;
            (space, broken, good)
        };
        assert_eq!(read_all(&workspace, &reader).unwrap(), 2);
        for id in [&broken, &good] {
            workspace.lock().unwrap().read_again(&space, id).unwrap();
        }
        assert_eq!(workspace.lock().unwrap().read_state(&space, &broken).unwrap(), ReadState::Waiting);
        assert_eq!(read_all(&workspace, &reader).unwrap(), 1, "the one that was read is left");
        assert_eq!(read_all(&workspace, &reader).unwrap(), 0, "once, not again and again");
        let nothing = workspace.lock().unwrap().read_again(&space, &DocumentId::generate(1));
        assert!(matches!(nothing, Err(AppError::NotFound(_))));
    }

    #[test]
    fn what_nobody_is_to_read_is_read_only_when_somebody_asks() {
        let workspace = Mutex::new(Workspace::in_memory("laptop").unwrap());
        let reader = Reader::text_layer();
        let (space, part) = {
            let mut w = workspace.lock().unwrap();
            let space = w.found_space("Home").unwrap();
            let adding = crate::Adding { skip_reading: true, ..crate::Adding::default() };
            let part = w.add_document_as(&space, file("flute.pdf", &pdf(&["andante"])), adding).unwrap().document;
            (space, part)
        };
        let lock = || workspace.lock().unwrap();
        let found =
            |words: &str| lock().search(&crate::Search { words: words.into(), ..Default::default() }).unwrap().len();
        assert_eq!(lock().read_state(&space, &part).unwrap(), ReadState::Skipped);
        assert_eq!(read_all(&workspace, &reader).unwrap(), 0);
        lock().add_version(&space, &part, file("flute.pdf", &pdf(&["allegro"]))).unwrap();
        assert_eq!(read_all(&workspace, &reader).unwrap(), 0, "nor is a newer version");
        assert_eq!((found("flute"), found("allegro")), (1, 0));

        // An export says it as well, so that what is imported is not read either.
        let folder = crate::tests::Scratch::new("not-read");
        crate::export(&workspace, &space, &mut crate::Folder::create(&folder.0).unwrap()).unwrap();
        let copy =
            crate::import(&workspace, &mut crate::FolderFiles::open(&folder.0).unwrap(), Some("Copy")).unwrap().space;
        let copied = lock().documents(&copy).unwrap()[0].id.clone();
        assert_eq!(lock().read_state(&copy, &copied).unwrap(), ReadState::Skipped);

        lock().read_again(&space, &part).unwrap();
        assert_eq!(lock().read_state(&space, &part).unwrap(), ReadState::Waiting);
        assert_eq!(read_all(&workspace, &reader).unwrap(), 1);
        assert_eq!(lock().read_state(&space, &part).unwrap(), ReadState::Done);
        assert_eq!(found("allegro"), 1);
    }

    #[test]
    fn a_new_version_is_read_and_the_bin_is_not() {
        let workspace = Mutex::new(Workspace::in_memory("laptop").unwrap());
        let reader = Reader::text_layer();
        let (space, id) = {
            let mut w = workspace.lock().unwrap();
            let space = w.found_space("Home").unwrap();
            let id = w.add_document(&space, file("a.pdf", &pdf(&["first"]))).unwrap().document;
            let binned = w.add_document(&space, file("b.pdf", &pdf(&["binned"]))).unwrap().document;
            w.trash(&space, &binned).unwrap();
            (space, id)
        };
        assert_eq!(read_all(&workspace, &reader).unwrap(), 1);
        workspace.lock().unwrap().add_version(&space, &id, file("a2.pdf", &pdf(&["second"]))).unwrap();
        assert_eq!(read_all(&workspace, &reader).unwrap(), 1);
        let w = workspace.lock().unwrap();
        assert_eq!(w.read_text(&space, &id).unwrap().unwrap().text(), "second");
        assert!(w.document(&space, &id).unwrap().versions[0].read.is_some());
    }

    #[test]
    fn the_worker_reads_in_the_background() {
        let workspace = Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()));
        let worker = Worker::start(workspace.clone(), Reader::text_layer());
        let (space, id) = {
            let mut w = workspace.lock().unwrap();
            let space = w.found_space("Home").unwrap();
            (space.clone(), w.add_document(&space, file("a.pdf", &pdf(&INVOICE))).unwrap().document)
        };
        worker.wake();
        let start = std::time::Instant::now();
        while workspace.lock().unwrap().read_state(&space, &id).unwrap() != ReadState::Done {
            assert!(start.elapsed().as_secs() < 30, "read in time");
            thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(worker.problem(), None);
        drop(worker);
    }

    #[test]
    fn a_version_at_which_the_program_ends_again_and_again_is_given_up() {
        let folder = std::env::temp_dir().join(format!("aktujo-attempts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let keys = crate::MemoryKeys::default();
        let (space, bad, good) = {
            let mut w = Workspace::open(&folder, &keys).unwrap();
            let space = w.found_space("Home").unwrap();
            let bad = w.add_document(&space, file("bad.pdf", &pdf(&["bad"]))).unwrap().document;
            let good = w.add_document(&space, file("good.pdf", &pdf(&["good"]))).unwrap().document;
            (space, bad, good)
        };
        for _ in 0..ATTEMPTS {
            // The program ends while it reads: nothing is finished.
            let job = Workspace::open(&folder, &keys).unwrap().next_to_read(false).unwrap().unwrap();
            assert_eq!(job.document, bad);
        }
        let workspace = Mutex::new(Workspace::open(&folder, &keys).unwrap());
        assert_eq!(read_all(&workspace, &Reader::text_layer()).unwrap(), 1);
        let w = workspace.into_inner().unwrap();
        let error = |id| w.document(&space, id).unwrap().current().read.clone().unwrap().error;
        assert_eq!(error(&bad).as_deref(), Some("the program ended while reading it"));
        assert_eq!(error(&good), None);
        drop(w);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn what_takes_long_is_read_after_the_others() {
        let mut workspace = Workspace::in_memory("laptop").unwrap();
        let space = workspace.found_space("Home").unwrap();
        let long = workspace.add_document(&space, file("long.pdf", &pdf(&["Many pages"]))).unwrap().document;
        let other = workspace.add_document(&space, file("other.pdf", &pdf(&["One page"]))).unwrap().document;
        // It was not done soon.
        let version = workspace.document(&space, &long).unwrap().current().original.hash;
        workspace.long.insert(version);
        let workspace = Mutex::new(workspace);
        let (reader, going) = (Reader::text_layer(), AtomicBool::new(false));

        assert_eq!(read_waiting(&workspace, &reader, false, &AtomicBool::new(true), || {}).unwrap(), 0, "it stops");
        assert_eq!(read_waiting(&workspace, &reader, false, &going, || {}).unwrap(), 1);
        let state = |document| workspace.lock().unwrap().read_state(&space, document).unwrap();
        assert_eq!((state(&long), state(&other)), (ReadState::Waiting, ReadState::Done));
        assert_eq!(read_waiting(&workspace, &reader, true, &going, || {}).unwrap(), 1);
        assert_eq!(state(&long), ReadState::Done);
    }

    #[test]
    fn a_reader_that_panics_ends_nothing() {
        struct Panics;
        impl Extractor for Panics {
            fn abilities(&self) -> aktujo_extract::Abilities {
                aktujo_extract::Abilities { text_layer: true, ocr: false }
            }
            fn extract(&self, _: &[u8], _: &str, _: &Options) -> Result<Extraction, aktujo_extract::ExtractError> {
                panic!("at this file")
            }
        }
        let workspace = Mutex::new(Workspace::in_memory("laptop").unwrap());
        let space = workspace.lock().unwrap().found_space("Home").unwrap();
        workspace.lock().unwrap().add_document(&space, file("a.pdf", &pdf(&["a"]))).unwrap();
        let reader = Reader::new(Box::new(Panics), Box::new(Rules::default()));
        assert_eq!(read_all(&workspace, &reader).unwrap(), 1);
        assert_eq!(read_all(&workspace, &reader).unwrap(), 0, "it is not tried again");
    }
}
