// SPDX-License-Identifier: MIT
//! Exporting a space (`docs/rfc/0004-archive-0.1.md`, "Export"): everything, at any time, in aktujo's own open form –
//! readable without aktujo:
//!
//! ```text
//! README.txt                                    what this is
//! space.json                                    the space, its kinds, every document's state (format 1)
//! documents/0001 <title>/v1 <file name>         every version of every document, as it was added
//! documents/0001 <title>/v1 text.txt            what was read from it, pages split by a form feed
//! events.jsonl                                  the events of the space as they are, one per line, in their order
//! ```
//!
//! Written to a folder or as a ZIP ([`Folder`], [`Zip`]). Nothing secret is in it: no keys, no member list, no
//! recovery code – and nothing in it is encrypted: whoever has the export can read it.
//!
//! The workspace is locked to read the state, then once for each original, so that a large space does not hold it.

use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    ops::Deref,
    path::{Path, PathBuf},
    sync::Mutex,
};

use kernoid_codec::zip::ZipWriter;
use kernoid_core::{Sha256Hash, log::Event};
use kernoid_crypt::stream::PersonId;
use serde_json::{Value as Json, json};

use crate::{AppError, SpaceId, Workspace, fetching, search::day_of};

/// The form of `space.json`: 2 since aktujo 0.5, whose `events.jsonl` holds the events of every stream of the space;
/// an export of aktujo 0.4 (form 1) is not read (`docs/rfc/0012-on-kernoid.md`, decision 8).
pub const FORMAT: u32 = 2;

/// Where an export is written: file by file, by its path inside the export (`/` between folders).
pub trait Sink {
    /// Writes one file.
    fn file(&mut self, path: &str, bytes: &[u8]) -> io::Result<()>;
    /// Ends the export.
    fn finish(&mut self) -> io::Result<()>;
}

/// An export into a folder that must not exist yet.
#[derive(Debug)]
pub struct Folder {
    root: PathBuf,
}

impl Folder {
    /// The export into `root`, made now; a folder that is there already is refused, so that nothing is overwritten.
    pub fn create(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root.parent().unwrap_or(Path::new(".")))?;
        fs::create_dir(root)?;
        Ok(Folder { root: root.to_path_buf() })
    }
}

impl Sink for Folder {
    fn file(&mut self, path: &str, bytes: &[u8]) -> io::Result<()> {
        let target = path.split('/').fold(self.root.clone(), |p, part| p.join(part));
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, bytes)
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// An export as a ZIP, its files under `prefix/` – kernoid's writer: deflated where that makes them smaller, stored as
/// they are otherwise, as most documents are compressed already. Beyond 4 GiB or 65,535 files it is a ZIP64, which
/// every current unzip reads.
#[derive(Debug)]
pub struct Zip<W: Write> {
    state: ZipState<W>,
    prefix: String,
}

#[derive(Debug)]
enum ZipState<W: Write> {
    Open(Box<ZipWriter<W>>),
    Finished(W),
    /// Ending it failed.
    Broken,
}

impl<W: Write> Zip<W> {
    /// A ZIP written to `out`, its files in the folder `prefix`.
    pub fn new(out: W, prefix: &str) -> Self {
        Zip { state: ZipState::Open(Box::new(ZipWriter::new(out, jiff::Timestamp::now()))), prefix: prefix.to_owned() }
    }

    /// What was written to, once the export is finished; an error before, or when finishing failed.
    pub fn into_inner(self) -> io::Result<W> {
        match self.state {
            ZipState::Finished(out) => Ok(out),
            _ => Err(io::Error::other("the ZIP is not finished")),
        }
    }
}

impl<W: Write> Sink for Zip<W> {
    fn file(&mut self, path: &str, bytes: &[u8]) -> io::Result<()> {
        match &mut self.state {
            ZipState::Open(zip) => zip.add(&format!("{}/{path}", self.prefix), bytes),
            _ => Err(io::Error::other("the ZIP is finished")),
        }
    }

    fn finish(&mut self) -> io::Result<()> {
        match std::mem::replace(&mut self.state, ZipState::Broken) {
            ZipState::Open(zip) => {
                let mut out = zip.finish()?;
                out.flush()?;
                self.state = ZipState::Finished(out);
                Ok(())
            }
            _ => Err(io::Error::other("the ZIP is finished")),
        }
    }
}

/// A name for a file or folder on any system: without the characters some forbid, at most 80 characters.
fn safe(name: &str) -> String {
    let cleaned: String =
        name.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '_' } else { c }).take(80).collect();
    let cleaned = cleaned.trim().trim_matches('.').trim().to_owned();
    if cleaned.is_empty() { "_".into() } else { cleaned }
}

/// The name of an export of a space: `aktujo <space> <day>`.
pub fn export_name(space: Option<&str>, unix_ms: u64) -> String {
    format!("aktujo {} {}", safe(space.unwrap_or("space")), day_of(unix_ms))
}

const README: &str = "aktujo – an export of one space
================================

space.json      the space, its kinds (with the templates they came from) and the state of every document: title, kind, fields (confirmed and
                suggested), the names of its folders, whether it is in the bin, and its versions with their files
documents/      every version of every document as it was added (v1, v2 …), and what was read from it (vN text.txt,
                pages split by a form feed)
events.jsonl    the events of the space as they are, one per line, in their order – everything above follows from them

An export of one person in the space (\"person\" in space.json) holds the documents they own, what they wrote and what was
written about those documents.

Nothing here is encrypted: whoever has this export can read it. No keys are in it.
The form is described at https://aktujo.dev.

aktujo – Export eines Space
===========================

space.json      der Space, seine Arten und der Stand jedes Dokuments; documents/ jede Version jedes Dokuments und der
                daraus gelesene Text; events.jsonl die Ereignisse des Space, wie sie sind.
Der Export einer Person im Space (\"person\" in space.json) enthält ihre Dokumente, was sie geschrieben hat und was über
diese Dokumente geschrieben wurde.
Nichts hier ist verschlüsselt: Wer diesen Export hat, kann ihn lesen.
";

/// What an export contains: the files made from the state, and the originals to copy, by their path.
struct Plan {
    files: Vec<(String, Vec<u8>)>,
    originals: Vec<(String, Sha256Hash)>,
    documents: usize,
}

impl Workspace {
    /// What to export of a space – or, with `of`, of a person in it: the documents they own.
    fn export_plan(&self, space: &SpaceId, of: Option<&PersonId>) -> Result<Plan, AppError> {
        let view = self.view(space)?;
        let mut documents: Vec<_> = view
            .documents
            .active()
            .chain(view.documents.trashed())
            .filter(|document| of.is_none_or(|person| document.owner.person() == Some(person)))
            .collect();
        documents.sort_by(|a, b| a.added.cmp(&b.added));
        let mut files = vec![("README.txt".to_owned(), README.as_bytes().to_vec())];
        let mut originals = Vec::new();
        let mut states = Vec::new();
        // Told at the end, so that all that has to be fetched is asked for at once.
        let mut unread = None;
        for (i, document) in documents.iter().enumerate() {
            let folder = format!("documents/{:04} {}", i + 1, safe(&document.title));
            let mut versions = Vec::new();
            for (n, version) in document.versions.iter().enumerate() {
                let file = format!("{folder}/v{} {}", n + 1, safe(&version.original.name));
                originals.push((file.clone(), version.original.hash));
                let text = match version.read.as_ref().and_then(|r| r.text) {
                    Some(hash) => match self.stored_text(&hash).unwrap_or_else(|error| {
                        unread.get_or_insert(error);
                        None
                    }) {
                        Some(read) => {
                            let path = format!("{folder}/v{} text.txt", n + 1);
                            // The original may have that very name (also on a system that does not tell capitals apart).
                            let path = if path.eq_ignore_ascii_case(&file) {
                                format!("{folder}/v{} text read.txt", n + 1)
                            } else {
                                path
                            };
                            let pages: Vec<String> = read.pages.iter().map(|p| p.text()).collect();
                            files.push((path.clone(), pages.join("\n\u{c}\n").into_bytes()));
                            Some(path)
                        }
                        None => None,
                    },
                    None => None,
                };
                versions.push(json!({
                    "number": n + 1,
                    "name": version.original.name,
                    "media_type": version.original.media_type,
                    "size": version.original.size,
                    "sha256": version.original.hash.to_string(),
                    "added": version.added.wall_ms,
                    "file": file,
                    "text": text,
                }));
            }
            let fields: serde_json::Map<String, Json> = document
                .fields
                .iter()
                .map(|(key, field)| {
                    let confirmed = field.confirmed.as_ref().map(|c| &c.value);
                    let suggested = field.suggestion.as_ref().map(|s| &s.value);
                    (key.clone(), json!({"confirmed": confirmed, "suggested": suggested}))
                })
                .collect();
            states.push(json!({
                "id": document.id.as_str(),
                "title": document.title,
                "folder": folder,
                "kind": document.kind,
                "kind_suggested": document.kind_suggestion.as_ref().map(|s| &s.kind),
                "fields": fields,
                "folders": self.folders_of(space, &document.id)?.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
                "trashed": document.trashed,
                "skip_reading": document.skip_reading,
                "added": document.added.wall_ms,
                "changed": document.changed.wall_ms,
                "versions": versions,
            }));
        }
        if let Some(error) = unread {
            return Err(error);
        }
        let mut state = json!({
            "format": FORMAT,
            "program": format!("aktujo {}", env!("CARGO_PKG_VERSION")),
            "exported": kernoid_spaces::now_ms(),
            "space": {"id": space.as_str(), "name": view.name},
            "kinds": view.kinds.to_vec(),
            "templates": view
                .kinds
                .to_vec()
                .iter()
                .filter_map(|kind| view.kinds.template(&kind.id).map(|t| (kind.id.clone(), json!(t))))
                .collect::<serde_json::Map<String, Json>>(),
            "documents": states,
        });
        if let Some(person) = of {
            let groups = view.groups.values().filter(|group| group.persons.contains(person));
            state["person"] = json!({
                "id": person.to_string(),
                "name": view.names.get(person),
                "role": view.access.role_of(person, None),
                "groups": groups.map(|group| group.name.as_str()).collect::<Vec<_>>(),
            });
        }
        files.push(("space.json".into(), serde_json::to_vec_pretty(&state).expect("JSON")));
        // Of a person: what they wrote, and what was written about their documents.
        let own: BTreeSet<&str> = documents.iter().map(|document| document.id.as_str()).collect();
        let theirs = |event: &Event| {
            of.is_none_or(|person| {
                view.access.author(event).person.as_ref() == Ok(person)
                    || event.members.get("document").and_then(|id| id.as_str()).is_some_and(|id| own.contains(id))
            })
        };
        let log = self.space_log(space)?;
        let mut events = Vec::new();
        for (hash, event) in log.ordered() {
            if !theirs(event) {
                continue;
            }
            if let Some(canonical) = log.canonical(&hash) {
                events.extend_from_slice(canonical);
                events.push(b'\n');
            }
        }
        files.push(("events.jsonl".into(), events));
        Ok(Plan { files, originals, documents: documents.len() })
    }
}

/// What an export wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exported {
    /// The documents, in the bin or not.
    pub documents: usize,
    /// The files, the README and `space.json` included.
    pub files: usize,
    /// Originals whose bytes are not on this device (yet) – their files are missing; `space.json` names them.
    pub missing: usize,
}

/// Exports a space to `sink`: the state at once, then each original, the workspace locked only to read it.
pub fn export(workspace: &Mutex<Workspace>, space: &SpaceId, sink: &mut dyn Sink) -> Result<Exported, AppError> {
    export_from(|| workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner()), space, sink)
}

/// As [`export`], with what gives the workspace each time: one that answers for a person ([`crate::Acting`]) exports
/// what that person sees.
pub fn export_from<W: Deref<Target = Workspace>>(
    lock: impl Fn() -> W,
    space: &SpaceId,
    sink: &mut dyn Sink,
) -> Result<Exported, AppError> {
    let plan = fetching(&lock, |workspace| workspace.export_plan(space, None))?;
    write_plan(lock, &plan, sink)
}

/// Exports what a space holds of a person, for them to have: the documents they own, what they wrote and what was
/// written about those documents, their name, role and groups. In the form of an export of a space.
pub fn export_person<W: Deref<Target = Workspace>>(
    lock: impl Fn() -> W,
    space: &SpaceId,
    person: &PersonId,
    sink: &mut dyn Sink,
) -> Result<Exported, AppError> {
    let plan = fetching(&lock, |workspace| workspace.export_plan(space, Some(person)))?;
    write_plan(lock, &plan, sink)
}

fn write_plan<W: Deref<Target = Workspace>>(
    lock: impl Fn() -> W,
    plan: &Plan,
    sink: &mut dyn Sink,
) -> Result<Exported, AppError> {
    let mut written = 0;
    let mut missing = 0;
    for (path, hash) in &plan.originals {
        // Not on this device and the relay out of reach: named in `space.json`, its file missing.
        let bytes = fetching(&lock, |workspace| workspace.original_bytes(hash)).ok().flatten();
        match bytes {
            Some(bytes) => {
                sink.file(path, &bytes)?;
                written += 1;
            }
            None => missing += 1,
        }
    }
    for (path, bytes) in &plan.files {
        sink.file(path, bytes)?;
        written += 1;
    }
    sink.finish()?;
    Ok(Exported { documents: plan.documents, files: written, missing })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NewFile;

    fn workspace() -> (Mutex<Workspace>, SpaceId) {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let space = w.found_space("Home / Office").unwrap();
        let add = |w: &mut Workspace, name: &str, bytes: &[u8]| {
            w.add_document(&space, NewFile { name, media_type: "application/pdf", bytes }).unwrap().document
        };
        let lease = add(&mut w, "lease.pdf", b"%PDF-1.7 lease");
        let flat = w.make_folder(&space, "Flat", crate::Owner::Space, None).unwrap();
        w.file(&space, &lease, &flat).unwrap();
        w.add_version(
            &space,
            &lease,
            NewFile { name: "lease signed.pdf", media_type: "application/pdf", bytes: b"%PDF-1.7 signed" },
        )
        .unwrap();
        let old = add(&mut w, "old: bill?.pdf", b"%PDF-1.7 old");
        w.trash(&space, &old).unwrap();
        (Mutex::new(w), space)
    }

    #[test]
    fn a_space_is_exported_to_a_folder_readable_without_aktujo() {
        let (workspace, space) = workspace();
        let root = std::env::temp_dir().join(format!("aktujo-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut folder = Folder::create(&root).unwrap();
        let exported = export(&workspace, &space, &mut folder).unwrap();
        assert_eq!(exported, Exported { documents: 2, files: 6, missing: 0 });
        assert_eq!(fs::read(root.join("documents/0001 lease/v2 lease signed.pdf")).unwrap(), b"%PDF-1.7 signed");
        assert!(root.join("documents/0002 old_ bill_/v1 old_ bill_.pdf").exists(), "unsafe characters replaced");
        let state: Json = serde_json::from_slice(&fs::read(root.join("space.json")).unwrap()).unwrap();
        assert_eq!((state["format"].as_u64(), &state["space"]["name"]), (Some(2), &json!("Home / Office")));
        assert_eq!(state["documents"][0]["folders"], json!(["Flat"]));
        assert_eq!(state["documents"][1]["trashed"], true);
        assert_eq!(state["documents"][0]["versions"][1]["file"], "documents/0001 lease/v2 lease signed.pdf");
        let events = fs::read_to_string(root.join("events.jsonl")).unwrap();
        assert_eq!(
            events.lines().count(),
            12,
            "named, two added, a version, a folder made, named, set and filed into, the bin, three originals kept"
        );
        assert!(events.lines().all(|line| serde_json::from_str::<Json>(line).is_ok()));
        assert!(Folder::create(&root).is_err(), "nothing is overwritten");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_space_is_exported_as_a_zip() {
        let (workspace, space) = workspace();
        let mut zip = Zip::new(Vec::new(), "aktujo Home 2026-11-06");
        export(&workspace, &space, &mut zip).unwrap();
        let bytes = zip.into_inner().unwrap();
        // The end of the central directory: six files, and each name in it.
        let end = &bytes[bytes.len() - 22..];
        assert_eq!(&end[..4], &[0x50, 0x4b, 0x05, 0x06]);
        assert_eq!(u16::from_le_bytes([end[10], end[11]]), 6);
        // Walk the central directory: each entry points at a local header with the same name.
        let start = u32::from_le_bytes(end[16..20].try_into().unwrap()) as usize;
        let mut at = start;
        let mut names = vec![];
        for _ in 0..6 {
            assert_eq!(&bytes[at..at + 4], &[0x50, 0x4b, 0x01, 0x02]);
            let name_len = u16::from_le_bytes([bytes[at + 28], bytes[at + 29]]) as usize;
            let offset = u32::from_le_bytes(bytes[at + 42..at + 46].try_into().unwrap()) as usize;
            let name = &bytes[at + 46..at + 46 + name_len];
            assert_eq!(&bytes[offset..offset + 4], &[0x50, 0x4b, 0x03, 0x04]);
            assert_eq!(&bytes[offset + 30..offset + 30 + name_len], name);
            names.push(String::from_utf8(name.to_vec()).unwrap());
            at += 46 + name_len;
        }
        assert_eq!(at, bytes.len() - 22);
        assert!(names.contains(&"aktujo Home 2026-11-06/space.json".to_owned()), "{names:?}");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("aktujo Home 2026-11-06/space.json"));
        assert!(text.contains("%PDF-1.7 signed"), "stored as it is");
        assert_eq!(export_name(Some("Home / Office"), 0), "aktujo Home _ Office 1970-01-01");
    }
}
