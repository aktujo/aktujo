// SPDX-License-Identifier: MIT
//! Finding documents (`docs/rfc/0004-archive-0.1.md`, decisions 2 and 3): a full-text index over the title, the names
//! of its folders, the kind, the field values and the text read from the newest version – kernoid's
//! (`kernoid-search`), with its query language – and filters by space, kind, folder, date and the bin over the state in
//! memory.
//!
//! The index is a view in the database of the data folder, encrypted with it. It is brought up to date for each space
//! whenever its state is folded – on opening and after every change or synchronisation – by a stamp of what was
//! indexed; a change of [`FORMAT`] builds it anew. Nothing in it is needed to rebuild it: it is made from the events
//! and the text kept by hash.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use aktujo_core::days_of;
use aktujo_core::doc::{Document, Value};
use aktujo_extract::Extraction;
use kernoid_search::{
    Change, Changes, Document as Indexed, Field, Index, IndexError, Indexer, Language, Query, SearchOptions, Snippet,
    Source, SourceError, Weight, query::ClauseKind,
};
use kernoid_spaces::store::rusqlite;

pub(crate) use aktujo_core::day_of;

use crate::{AppError, DocumentId, Sha256Hash, SpaceId, Workspace};

/// The version of what is indexed; an index of another one is built anew.
const FORMAT: u32 = 3;
/// The name of the index in the database.
const INDEX: &str = "documents";
/// The field that holds the text read from a document, a page each.
const TEXT: &str = "text";
/// How many documents are indexed in one transaction.
const ROUND: usize = 200;

/// Where in the bin to look.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Bin {
    /// Documents outside the bin.
    #[default]
    Outside,
    /// Documents in the bin.
    Inside,
    /// Both.
    Both,
}

/// What to look for. The default finds every document outside the bin.
#[derive(Debug, Clone, Default)]
pub struct Search {
    /// What to find in the title, the names of its folders, the kind, the field values or the text, in kernoid's query
    /// language: words, each at the start of a word or with the same stem (German, English), all of them needed;
    /// `"two words"` as a phrase; `-word` without it; `one OR other`, grouped by parentheses; `kind:invoice`,
    /// `folder:taxes`, `date:2026-07` or a field as `issuer:city`. Case and accents do not count. Empty: no words.
    pub words: String,
    /// The spaces to look in; empty: all.
    pub spaces: Vec<SpaceId>,
    /// The kind – confirmed, or else suggested.
    pub kind: Option<String>,
    /// Folders a document must all be in – directly or in a folder below each.
    pub folders: Vec<crate::StreamId>,
    /// The first day, `YYYY-MM-DD`, of the document's date ([`date_of`]).
    pub from: Option<String>,
    /// The last day, `YYYY-MM-DD`, of the document's date.
    pub to: Option<String>,
    /// Where in the bin to look.
    pub bin: Bin,
    /// At most this many hits; `None`: all.
    pub limit: Option<usize>,
}

/// A part of an excerpt: text, and whether it is what was looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// The text.
    pub text: String,
    /// Whether it matched a word looked for.
    pub hit: bool,
}

/// A document found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Its space.
    pub space: SpaceId,
    /// The document.
    pub document: DocumentId,
    /// Where the words were found, a few words around them – empty when no words were given.
    pub excerpt: Vec<Part>,
}

/// The date of a document: the value of its field `date` – confirmed, or else suggested – or else the day it was
/// added (UTC), `YYYY-MM-DD`.
pub fn date_of(document: &Document) -> String {
    match document.fields.get("date").and_then(|f| f.value()) {
        Some(Value::Date(day)) => day.clone(),
        _ => day_of(document.added.wall_ms),
    }
}

/// What a person typed as a query of kernoid's language. A word shorter than four letters finds the words that begin
/// with it too, as longer ones do by themselves, so that results come while typing. What the language refuses – a
/// parenthesis left open while typing – is searched for as words.
fn query_of(words: &str) -> Result<Query, AppError> {
    fn widen(query: &mut Query) {
        for clause in query.alternatives.iter_mut().flatten() {
            match &mut clause.kind {
                ClauseKind::Term { text, prefix } if text.chars().count() < 4 => *prefix = true,
                ClauseKind::Group(inner) => widen(inner),
                _ => {}
            }
        }
    }
    let mut query = Query::parse(words)
        .or_else(|_| Query::parse(&words.replace(['(', ')'], " ")))
        .map_err(|error| AppError::Search(error.to_string()))?;
    widen(&mut query);
    Ok(query)
}

/// The excerpt of a hit: of the text read, if the words are in it, else of the field that weighs most.
fn excerpt(snippets: &[Snippet]) -> Vec<Part> {
    let Some(snippet) = snippets.iter().find(|s| s.field == TEXT).or(snippets.first()) else { return Vec::new() };
    let mut parts = Vec::new();
    let mut push = |text: &str, hit: bool| {
        if !text.is_empty() {
            parts.push(Part { text: text.replace(['\n', '\u{c}'], " "), hit });
        }
    };
    if snippet.cut_before {
        push("…", false);
    }
    // What is written as one word – a number with dashes – is marked as one, not in pieces.
    let mut marks: Vec<(usize, usize)> = Vec::new();
    for &(from, to) in &snippet.marks {
        match marks.last_mut() {
            Some(last)
                if from >= last.1
                    && !snippet.text[last.1..from].contains(|c: char| c.is_whitespace() || c.is_alphanumeric()) =>
            {
                last.1 = to;
            }
            _ => marks.push((from, to)),
        }
    }
    let mut at = 0;
    for (from, to) in marks {
        push(&snippet.text[at..from], false);
        push(&snippet.text[from..to], true);
        at = to;
    }
    push(&snippet.text[at..], false);
    if snippet.cut_after {
        push("…", false);
    }
    parts
}

/// What is indexed of a document, but its text.
struct Entry {
    document: Indexed,
    text: Option<Sha256Hash>,
}

impl Entry {
    fn of(space: &SpaceId, document: &Document, folders: Vec<String>, kinds: &[aktujo_core::doc::Kind]) -> Self {
        let mut fields = vec![Field::new("title", document.title.clone(), Weight::High, None)];
        let mut facets = Vec::new();
        for folder in folders {
            fields.push(Field::new("folders", folder.clone(), Weight::Normal, None));
            facets.push(("folder".to_owned(), folder));
        }
        if let Some(id) = document.kind.as_ref().or(document.kind_suggestion.as_ref().map(|s| &s.kind)) {
            let mut names = vec![id.clone()];
            if let Some(kind) = kinds.iter().find(|k| &k.id == id) {
                names.push(kind.name.clone());
                names.extend(kind.names.values().cloned());
            }
            fields.push(Field::new("kinds", names.join("\n"), Weight::Normal, None));
            facets.extend(names.into_iter().map(|name| ("kind".to_owned(), name)));
        }
        for (key, field) in &document.fields {
            let text = match field.value() {
                Some(Value::Text(text) | Value::Date(text) | Value::Number(text)) => text.clone(),
                Some(Value::Money { amount, currency }) => format!("{amount} {currency}"),
                Some(Value::Flag(_)) | None => continue,
            };
            fields.push(Field::new(key, text, Weight::Normal, None));
        }
        Entry {
            document: Indexed {
                id: id_of(space, &document.id),
                scope: space.as_str().to_owned(),
                fields,
                facets,
                date: days_of(&date_of(document)).map(|day| day * 86_400),
            },
            text: document.current().read.as_ref().and_then(|r| r.text),
        }
    }

    fn stamp(&self) -> String {
        let all = serde_json::to_vec(&(&self.document, self.text.map(|t| t.to_string()))).expect("JSON");
        Sha256Hash::of(&all).to_string()
    }
}

/// The identity of a document in the index.
fn id_of(space: &SpaceId, document: &DocumentId) -> String {
    format!("{}/{}", space.as_str(), document.as_str())
}

/// The space and the document of an identity in the index.
fn parse_id(id: &str) -> Option<(SpaceId, DocumentId)> {
    let (space, document) = id.split_once('/')?;
    Some((space.parse().ok()?, document.parse().ok()?))
}

/// The index in the database of the data folder.
fn index(workspace: &Workspace) -> Result<Index<'_>, AppError> {
    Ok(Index::open(workspace.streams.store().connection(), INDEX, FORMAT, &Language::ALL)?)
}

impl From<rusqlite::Error> for AppError {
    fn from(error: rusqlite::Error) -> Self {
        AppError::Database(error.into())
    }
}

impl From<IndexError> for AppError {
    fn from(error: IndexError) -> Self {
        match error {
            IndexError::Store(error) => error.into(),
            error => AppError::Search(error.to_string()),
        }
    }
}

/// The documents of a space as they are now, for the index to compare with what it holds.
struct Now<'a> {
    workspace: &'a Workspace,
    index: &'a Index<'a>,
    space: &'a SpaceId,
    /// Those to compare, by their identity in the index; without an entry, one that is gone.
    entries: BTreeMap<String, Option<Entry>>,
    /// Whether these are all documents of the space.
    all: bool,
    /// The documents whose text has not arrived.
    waiting: RefCell<BTreeSet<DocumentId>>,
    /// Texts a server has to fetch first.
    wanted: RefCell<BTreeSet<Sha256Hash>>,
}

impl Now<'_> {
    /// The text of a document. A server takes only what is at hand: this is done after every change, with the workspace
    /// held.
    fn text(&self, hash: &Sha256Hash) -> Option<Arc<Extraction>> {
        match self.workspace.courier {
            Some(_) => self.workspace.text_at_hand(hash),
            None => self.workspace.stored_text(hash).ok().flatten(),
        }
    }
}

impl Source for Now<'_> {
    type Cursor = ();

    fn changes(&self, _cursor: Option<&()>, _limit: usize) -> Result<Changes<()>, SourceError> {
        // A text whose bytes have not arrived yet has a stamp of its own, so that it is indexed again once they have.
        let mut changes = Vec::new();
        for (id, entry) in &self.entries {
            let Some(entry) = entry else {
                changes.push(Change { id: id.clone(), stamp: None });
                continue;
            };
            let stamp = entry.stamp();
            let waits = match entry.text {
                None => false,
                // Indexed with its text, which need not be read again to say so.
                Some(_)
                    if self.index.stamp(id).map_err(|error| SourceError(error.to_string()))?.as_ref()
                        == Some(&stamp) =>
                {
                    false
                }
                Some(hash) if self.workspace.courier.is_some() => {
                    let waits = self.workspace.text_at_hand(&hash).is_none();
                    if waits {
                        self.wanted.borrow_mut().insert(hash);
                    }
                    waits
                }
                Some(hash) => matches!(self.workspace.stored_text(&hash), Ok(None)),
            };
            if waits && let Some((_, document)) = parse_id(id) {
                self.waiting.borrow_mut().insert(document);
            }
            changes
                .push(Change { id: id.clone(), stamp: Some(if waits { format!("{stamp} waiting") } else { stamp }) });
        }
        let complete = if self.all { vec![self.space.as_str().to_owned()] } else { Vec::new() };
        Ok(Changes { changes, cursor: (), more: false, complete })
    }
}

impl Indexer for Now<'_> {
    fn document(&self, id: &str) -> Result<Option<Indexed>, IndexError> {
        let Some(Some(entry)) = self.entries.get(id) else { return Ok(None) };
        let mut document = entry.document.clone();
        // A text that is not readable is left out. Each page is a field, so that long documents are indexed whole.
        if let Some(read) = entry.text.and_then(|hash| self.text(&hash)) {
            document.fields.extend(read.pages.iter().map(|page| Field::new(TEXT, page.text(), Weight::Low, None)));
        }
        Ok(Some(document))
    }
}

impl Workspace {
    /// Brings the index of a space up to date with its state.
    pub(crate) fn index(&mut self, space: &SpaceId) -> Result<(), AppError> {
        let view = self.view(space)?;
        let documents = view.documents.active().chain(view.documents.trashed()).map(|d| d.id.clone()).collect();
        self.index_these(space, documents, true)
    }

    /// Brings the index up to date with some documents of a space, and with those whose text had not arrived.
    pub(crate) fn index_only(&mut self, space: &SpaceId, mut documents: BTreeSet<DocumentId>) -> Result<(), AppError> {
        documents.extend(self.waiting.get(space).into_iter().flatten().cloned());
        if documents.is_empty() {
            return Ok(());
        }
        self.index_these(space, documents, false)
    }

    fn index_these(&mut self, space: &SpaceId, documents: BTreeSet<DocumentId>, all: bool) -> Result<(), AppError> {
        let view = self.view(space)?;
        let kinds = view.kinds.to_vec();
        let mut entries = BTreeMap::new();
        for id in &documents {
            let entry = match view.documents.get(id) {
                Some(document) => {
                    let folders = self.folders_of(space, id)?.into_iter().map(|f| f.name.clone()).collect();
                    Some(Entry::of(space, document, folders, &kinds))
                }
                None => None,
            };
            entries.insert(id_of(space, id), entry);
        }
        let index = index(self)?;
        let (wanted, waiting) = (RefCell::default(), RefCell::default());
        let now = Now { workspace: self, index: &index, space, entries, all, waiting, wanted };
        while index.update(&now, &now, ROUND)?.more {}
        let (wanted, waiting) = (now.wanted.into_inner(), now.waiting.into_inner());
        drop(index);
        if waiting.is_empty() {
            self.waiting.remove(space);
        } else {
            self.waiting.insert(space.clone(), waiting);
        }
        if wanted.is_empty() {
            self.wanted.remove(space);
        } else {
            self.wanted.insert(space.clone(), wanted);
        }
        Ok(())
    }

    /// Finds documents: with words, the best hits first; without, the newest first.
    pub fn search(&self, search: &Search) -> Result<Vec<Hit>, AppError> {
        for day in [&search.from, &search.to].into_iter().flatten() {
            Value::Date(day.clone()).check()?;
        }
        for space in &search.spaces {
            self.view(space)?;
        }
        let wanted = |space: &SpaceId, document: &Document| {
            (search.spaces.is_empty() || search.spaces.contains(space))
                && match search.bin {
                    Bin::Outside => !document.trashed,
                    Bin::Inside => document.trashed,
                    Bin::Both => true,
                }
                && search.kind.as_ref().is_none_or(|kind| {
                    document.kind.as_ref().or(document.kind_suggestion.as_ref().map(|s| &s.kind)) == Some(kind)
                })
                && search.folders.iter().all(|folder| {
                    self.documents_in(space, folder, true).is_ok_and(|held| held.iter().any(|d| d.id == document.id))
                })
                && (search.from.is_none() && search.to.is_none() || {
                    let date = date_of(document);
                    search.from.as_ref().is_none_or(|from| date >= *from)
                        && search.to.as_ref().is_none_or(|to| date <= *to)
                })
        };
        let limit = search.limit.unwrap_or(usize::MAX);
        let query = query_of(&search.words)?;
        if query.is_empty() {
            let mut found: Vec<(&SpaceId, &Document)> = Vec::new();
            for (space, view) in self.visible() {
                found.extend(
                    view.documents
                        .active()
                        .chain(view.documents.trashed())
                        .filter(|d| wanted(space, d))
                        .map(|d| (space, d)),
                );
            }
            found.sort_by(|a, b| b.1.added.cmp(&a.1.added));
            return Ok(found
                .into_iter()
                .take(limit)
                .map(|(space, d)| Hit { space: space.clone(), document: d.id.clone(), excerpt: Vec::new() })
                .collect());
        }
        let options = SearchOptions {
            scopes: search.spaces.iter().map(|space| space.as_str().to_owned()).collect(),
            limit,
            ..SearchOptions::default()
        };
        let results = index(self)?.search_filtered(&query, &options, |hit| {
            parse_id(&hit.id).is_some_and(|(space, id)| {
                self.view(&space).ok().and_then(|v| v.documents.get(&id)).is_some_and(|found| wanted(&space, found))
            })
        })?;
        Ok(results
            .hits
            .iter()
            .filter_map(|hit| {
                let (space, document) = parse_id(&hit.id)?;
                Some(Hit { space, document, excerpt: excerpt(&hit.snippets) })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewFile, tests::Scratch};

    #[test]
    fn whatever_is_typed_is_a_query() {
        assert!(query_of("  ").unwrap().is_empty());
        for typed in ["(", ")", "a (b", "\"open", "NOT * ( )", "-", "kind:", "OR"] {
            assert!(query_of(typed).is_ok(), "{typed}");
        }
        assert!(matches!(query_of(&"word ".repeat(100)), Err(AppError::Search(_))));
    }

    #[test]
    fn excerpts_mark_the_hits() {
        let snippet = |field: &str, text: &str, marks: Vec<(usize, usize)>| Snippet {
            field: field.into(),
            text: text.into(),
            marks,
            cut_before: true,
            cut_after: false,
        };
        let parts = excerpt(&[
            snippet("title", "Rent", vec![(0, 4)]),
            snippet(TEXT, "the rent\nfor July", vec![(4, 8), (13, 17)]),
        ]);
        let marked: Vec<(&str, bool)> = parts.iter().map(|p| (p.text.as_str(), p.hit)).collect();
        assert_eq!(marked, [("…", false), ("the ", false), ("rent", true), (" for ", false), ("July", true)]);
        let parts = excerpt(&[snippet(TEXT, "no. RE-2026-7 x", vec![(4, 6), (7, 11), (12, 13)])]);
        assert_eq!(parts[2], Part { text: "RE-2026-7".into(), hit: true });
        assert!(excerpt(&[]).is_empty());
    }

    fn file<'a>(name: &'a str, bytes: &'a [u8]) -> NewFile<'a> {
        NewFile { name, media_type: "application/pdf", bytes }
    }

    fn found(workspace: &Workspace, search: Search) -> Vec<DocumentId> {
        workspace.search(&search).unwrap().into_iter().map(|h| h.document).collect()
    }

    fn words(workspace: &Workspace, words: &str) -> Vec<DocumentId> {
        found(workspace, Search { words: words.into(), ..Search::default() })
    }

    #[test]
    fn titles_folders_kinds_and_fields_are_found_and_filtered() {
        let mut workspace = Workspace::in_memory("laptop").unwrap();
        let home = workspace.found_space("Home").unwrap();
        let work = workspace.found_space("Business").unwrap();
        let lease = workspace.add_document(&home, file("Mietvertrag Wohnung.pdf", b"1")).unwrap().document;
        let bill = workspace.add_document(&home, file("Stromrechnung.pdf", b"2")).unwrap().document;
        let tax = workspace.add_document(&work, file("Steuerbescheid.pdf", b"3")).unwrap().document;

        let flat = workspace.make_folder(&home, "Wohnung", crate::Owner::Space, None).unwrap();
        let power = workspace.make_folder(&home, "Strom", crate::Owner::Space, None).unwrap();
        workspace.file(&home, &lease, &flat).unwrap();
        workspace.file(&home, &bill, &flat).unwrap();
        workspace.file(&home, &bill, &power).unwrap();
        let mut invoice = crate::Kind::new("invoice", "Invoice", vec![]);
        invoice.names.insert("de".into(), "Rechnung".into());
        workspace.define_kind(&home, invoice).unwrap();
        workspace.set_kind(&home, &bill, Some("invoice")).unwrap();
        workspace.set_field(&home, &bill, "date", Value::Date("2026-07-01".into())).unwrap();
        workspace.set_field(&home, &bill, "issuer", Value::Text("Stadtwerke Köln".into())).unwrap();

        // Prefixes, case and accents do not count; every word is needed.
        assert_eq!(words(&workspace, "miet"), vec![lease.clone()]);
        assert_eq!(words(&workspace, "koln"), vec![bill.clone()]);
        assert_eq!(words(&workspace, "INVOICE stadt"), vec![bill.clone()]);
        assert_eq!(words(&workspace, "invoice miete"), Vec::<DocumentId>::new());
        // The kind is found by its names in every language.
        assert_eq!(words(&workspace, "rechnung"), vec![bill.clone()]);
        // The title weighs more than a folder.
        assert_eq!(words(&workspace, "wohnung"), [lease.clone(), bill.clone()]);

        // Short words while typing, stems, other spellings, and kernoid's query language.
        assert_eq!(words(&workspace, "mi"), vec![lease.clone()]);
        assert_eq!(words(&workspace, "Rechnungen"), vec![bill.clone()]);
        assert_eq!(words(&workspace, "wohnung -rechnung"), vec![lease.clone()]);
        assert_eq!(words(&workspace, "mietvertrag OR stadtwerke").len(), 2);
        assert_eq!(words(&workspace, "kind:rechnung"), vec![bill.clone()]);
        assert_eq!(words(&workspace, "folder:strom"), vec![bill.clone()]);
        assert_eq!(words(&workspace, "issuer:stadtwerke date:2026-07"), vec![bill.clone()]);
        assert!(words(&workspace, "date:2026-08").is_empty());

        let all = workspace.search(&Search::default()).unwrap();
        assert_eq!(all.iter().map(|h| &h.document).collect::<Vec<_>>(), [&tax, &bill, &lease]);
        assert_eq!(found(&workspace, Search { spaces: vec![work.clone()], ..Search::default() }), vec![tax.clone()]);
        assert_eq!(found(&workspace, Search { kind: Some("invoice".into()), ..Search::default() }), vec![bill.clone()]);
        assert_eq!(
            found(&workspace, Search { folders: vec![flat.clone(), power.clone()], ..Search::default() }),
            vec![bill.clone()]
        );
        let july = Search { from: Some("2026-07-01".into()), to: Some("2026-07-31".into()), ..Search::default() };
        assert_eq!(found(&workspace, july), vec![bill.clone()]);
        assert_eq!(found(&workspace, Search { limit: Some(1), ..Search::default() }), vec![tax.clone()]);
        assert!(matches!(
            workspace.search(&Search { from: Some("July".into()), ..Search::default() }),
            Err(AppError::Value(_))
        ));

        // A change is found at once; the bin is looked in only when asked.
        workspace.set_title(&home, &lease, "Lease of the flat").unwrap();
        assert!(words(&workspace, "miet").is_empty());
        workspace.trash(&home, &lease).unwrap();
        assert!(words(&workspace, "lease").is_empty());
        let in_bin = Search { words: "lease".into(), bin: Bin::Inside, ..Search::default() };
        assert_eq!(found(&workspace, in_bin), vec![lease.clone()]);
        assert_eq!(found(&workspace, Search { bin: Bin::Both, ..Search::default() }).len(), 3);
    }

    #[test]
    fn the_index_follows_a_data_folder_and_is_built_anew() {
        let scratch = Scratch::new("search");
        let keys = crate::MemoryKeys::default();
        let id = {
            let mut workspace = Workspace::open(&scratch.0, &keys).unwrap();
            let space = workspace.found_space("Home").unwrap();
            workspace.add_document(&space, file("Kaufvertrag.pdf", b"1")).unwrap().document
        };
        let workspace = Workspace::open(&scratch.0, &keys).unwrap();
        assert_eq!(words(&workspace, "kaufvertrag"), vec![id.clone()]);
        // An index that lost its documents is built again from the state.
        index(&workspace).unwrap().rebuild().unwrap();
        assert!(words(&workspace, "kaufvertrag").is_empty());
        drop(workspace);
        let workspace = Workspace::open(&scratch.0, &keys).unwrap();
        assert_eq!(words(&workspace, "kaufvertrag"), [id]);
    }
}
