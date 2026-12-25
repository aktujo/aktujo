// SPDX-License-Identifier: MIT
//! Folders (`docs/rfc/0008-visibility.md`, section 3): like groups, not like the folders of a file system – a document
//! in any number of folders, a folder in any number of folders above it. Labels became folders. Each folder is a
//! stream of its own; documents and folders in it are linked below it, so that whoever sees a folder sees what it
//! holds, down to the bottom, and its settings pass on live.
//!
//! What a folder's audience reaches: every document in it – end to end, one key opens the folder and all below it.
//! A document of a person is filed only with that person's leave (filing needs the right to widen its audience), and
//! the folder passes on what its audience is when it is widened later; reaching only what the author of a setting may
//! change, per document, needs a key per audience of a folder – OPEN (kernoid, one key per stream).

use std::collections::{BTreeMap, BTreeSet};

use aktujo_core::{FOLDER_KINDS, FolderEvent, FolderSettings, Owner, Right, To, access::name};
use aktujo_doc::{DocumentEvent, Documents, Origin, Source};
use kernoid_base::log::{EventHash, Log};
use kernoid_spaces::{now_ms, store::streams::Parent};

use crate::{
    AppError, DocumentId, SpaceId, StreamId, Workspace,
    access::{Access, Author},
    sharing,
};

/// A folder as its stream says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderView {
    /// Its identity: its stream.
    pub id: StreamId,
    /// Whom it belongs to.
    pub owner: Owner,
    /// Its name.
    pub name: String,
    /// Its settings: audience, default kind and owner, retention rules.
    pub settings: FolderSettings,
    /// The documents in it, by their streams.
    pub documents: BTreeSet<StreamId>,
    /// The folders in it.
    pub folders: BTreeSet<StreamId>,
}

/// What the events of a folder are checked against.
pub(crate) struct Around<'a> {
    pub(crate) access: &'a Access,
    pub(crate) documents: &'a Documents,
    pub(crate) by_stream: &'a BTreeMap<StreamId, DocumentId>,
    pub(crate) today: &'a str,
}

/// A folder from its stream, every event checked: making one needs `write`; naming one of the space `write`, changing
/// its settings, placing and removing it its owner, or `share` for one of the space; filing a document in it as well,
/// unless that widens nobody's view – a document shown to the space into a folder shown to the space. `filed` takes
/// every document its events name: whether they were allowed depends on whose those are and who sees them.
pub(crate) fn fold(
    around: &Around<'_>,
    stream: &StreamId,
    log: &Log,
    filed: &mut BTreeSet<StreamId>,
    refused: &mut Vec<(EventHash, String)>,
) -> Option<FolderView> {
    let Around { access, documents, by_stream, today } = *around;
    let mut folder: Option<FolderView> = None;
    let mut removed = false;
    for (hash, event) in log.ordered() {
        if !FOLDER_KINDS.contains(&event.kind.as_str()) {
            continue;
        }
        let Ok(payload) = event.payload::<FolderEvent>() else { continue };
        if let FolderEvent::DocumentFiled { document } | FolderEvent::DocumentUnfiled { document } = &payload {
            filed.insert(document.clone());
        }
        let author = access.author(event);
        let check = |folder: &FolderView, right: Right| -> Result<(), String> {
            match &folder.owner {
                Owner::Person(person) if author.is(person) => Ok(()),
                Owner::Person(_) => Err("a person's folder is changed by that person".into()),
                Owner::Space => access.may_at(&author, right),
            }
        };
        let Some(f) = folder.as_mut() else {
            let result = match payload {
                FolderEvent::FolderMade { owner } => {
                    access.may_at(&author, Right::Write).and_then(|()| access.may_own(&author, &owner)).map(|()| owner)
                }
                _ => Err("not the first event of a folder".into()),
            };
            match result {
                Ok(owner) => {
                    folder = Some(FolderView {
                        id: stream.clone(),
                        owner,
                        name: String::new(),
                        settings: FolderSettings::default(),
                        documents: BTreeSet::new(),
                        folders: BTreeSet::new(),
                    })
                }
                Err(reason) => refused.push((hash, reason)),
            }
            continue;
        };
        let result = match payload {
            FolderEvent::FolderMade { .. } => Err("a folder is made once".into()),
            FolderEvent::FolderNamed { name } => check(f, Right::Write).map(|()| f.name = name),
            FolderEvent::FolderSettings { settings } => check(f, Right::Share).map(|()| f.settings = settings),
            FolderEvent::FolderPlaced { folder } => check(f, Right::Share).map(|()| {
                f.folders.insert(folder);
            }),
            FolderEvent::FolderUnplaced { folder } => check(f, Right::Share).map(|()| {
                f.folders.remove(&folder);
            }),
            FolderEvent::FolderRemoved => check(f, Right::Share).map(|()| removed = true),
            FolderEvent::DocumentFiled { document } if !widens(f, documents, by_stream, &document, today) => {
                access.may_at(&author, Right::Write).map(|()| {
                    f.documents.insert(document);
                })
            }
            FolderEvent::DocumentUnfiled { document } if !widens(f, documents, by_stream, &document, today) => {
                access.may_at(&author, Right::Write).map(|()| {
                    f.documents.remove(&document);
                })
            }
            FolderEvent::DocumentFiled { document } => check(f, Right::Share)
                .and_then(|()| may_widen(access, documents, by_stream, &document, &author))
                .map(|()| {
                    f.documents.insert(document);
                }),
            FolderEvent::DocumentUnfiled { document } => check(f, Right::Share)
                .or_else(|_| may_widen(access, documents, by_stream, &document, &author))
                .map(|()| {
                    f.documents.remove(&document);
                }),
        };
        if let Err(reason) = result {
            refused.push((hash, reason));
        }
    }
    folder.filter(|_| !removed)
}

/// The folders of a space from what the stream of each says: no circles, and none in another that is not here.
pub(crate) fn untangle(mut folders: BTreeMap<StreamId, FolderView>) -> BTreeMap<StreamId, FolderView> {
    // A folder placed into one of its own below closes a circle: of the placings in it, the latest does not hold – here,
    // simply the placing found last in the order of identities, the same on every device. OPEN: by timestamp.
    let ids: Vec<StreamId> = folders.keys().cloned().collect();
    for id in &ids {
        let inside: Vec<StreamId> = folders[id].folders.iter().cloned().collect();
        for child in inside {
            if child == *id || below(&folders, &child).contains(id) {
                folders.get_mut(id).expect("listed").folders.remove(&child);
            }
        }
    }
    let known: BTreeSet<StreamId> = folders.keys().cloned().collect();
    for folder in folders.values_mut() {
        folder.folders.retain(|f| known.contains(f));
    }
    folders
}

/// Whether filing a document into a folder shows it to anyone new: unless both are shown to the space.
fn widens(
    folder: &FolderView,
    documents: &Documents,
    by_stream: &BTreeMap<StreamId, DocumentId>,
    document: &StreamId,
    today: &str,
) -> bool {
    let shown = by_stream.get(document).and_then(|id| documents.get(id)).is_some_and(|d| d.audience.shows_space(today));
    let only_space = folder.settings.audience.holding(today).all(|to| *to == To::Space)
        && folder.settings.audience.shows_space(today);
    !(shown && only_space && folder.owner == Owner::Space)
}

/// Whether the author of an event may widen a document's audience: its owner, or `share` for one of the space.
fn may_widen(
    access: &Access,
    documents: &Documents,
    by_stream: &BTreeMap<StreamId, DocumentId>,
    document: &StreamId,
    author: &Author,
) -> Result<(), String> {
    match by_stream.get(document).and_then(|id| documents.get(id)) {
        Some(document) => sharing::may_change_audience(access, &document.owner, author),
        // A document this device cannot open: whoever filed it could, and the folder's side was checked.
        None => Ok(()),
    }
}

/// Every folder below one, at any depth.
fn below(folders: &BTreeMap<StreamId, FolderView>, folder: &StreamId) -> BTreeSet<StreamId> {
    let mut found = BTreeSet::new();
    let mut next = vec![folder.clone()];
    while let Some(id) = next.pop() {
        if let Some(f) = folders.get(&id) {
            for child in &f.folders {
                if found.insert(child.clone()) {
                    next.push(child.clone());
                }
            }
        }
    }
    found
}

impl Workspace {
    /// The folders of a space this device can open, by name.
    pub fn folders(&self, space: &SpaceId) -> Result<Vec<&FolderView>, AppError> {
        let mut folders: Vec<&FolderView> = self.view(space)?.folders.values().collect();
        folders.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
        Ok(folders)
    }

    /// A folder of a space.
    pub fn folder(&self, space: &SpaceId, folder: &StreamId) -> Result<&FolderView, AppError> {
        self.view(space)?.folders.get(folder).ok_or_else(|| AppError::NotFound(format!("no folder {folder}")))
    }

    /// The folders a document is in, directly.
    pub fn folders_of(&self, space: &SpaceId, document: &DocumentId) -> Result<Vec<&FolderView>, AppError> {
        let stream = self.stream_of(space, document)?;
        Ok(self.folders(space)?.into_iter().filter(|f| f.documents.contains(&stream)).collect())
    }

    /// The documents in a folder – with `below`, also in every folder below it.
    pub fn documents_in(
        &self,
        space: &SpaceId,
        folder: &StreamId,
        below_too: bool,
    ) -> Result<Vec<&aktujo_doc::Document>, AppError> {
        let view = self.view(space)?;
        let mut folders = BTreeSet::from([folder.clone()]);
        if below_too {
            folders.extend(below(&view.folders, folder));
        }
        let streams: BTreeSet<&StreamId> =
            folders.iter().filter_map(|f| view.folders.get(f)).flat_map(|f| &f.documents).collect();
        let mut documents: Vec<&aktujo_doc::Document> = streams
            .into_iter()
            .filter_map(|s| view.by_stream.get(s))
            .filter_map(|id| view.documents.get(id))
            .filter(|d| !d.trashed)
            .collect();
        documents.sort_by(|a, b| b.added.cmp(&a.added));
        Ok(documents)
    }

    /// Makes a folder with a name, inside another one if given: its owner is the space, or this device's person;
    /// a folder of the space is shown to the space, a person's to nobody else – until its settings say otherwise.
    pub fn make_folder(
        &mut self,
        space: &SpaceId,
        name_text: &str,
        owner: Owner,
        inside: Option<&StreamId>,
    ) -> Result<StreamId, AppError> {
        let folder_name = name(name_text)?;
        self.may_write(space)?;
        let me = self.me(space)?;
        if let Owner::Person(person) = &owner
            && *person != me
        {
            return Err(AppError::NotAllowed("a folder belongs to the space or to you".into()));
        }
        if let Some(inside) = inside {
            self.may_change_folder(space, inside)?;
        }
        let first = match &owner {
            Owner::Space => Parent::Stream(self.streams.space_stream(space)?),
            Owner::Person(person) => Parent::Person(person.clone()),
        };
        let stream = self.streams.new_stream(space, &first)?;
        self.put(space, &stream, &FolderEvent::FolderMade { owner: owner.clone() })?;
        self.put(space, &stream, &FolderEvent::FolderNamed { name: folder_name })?;
        if owner == Owner::Space {
            let settings = FolderSettings { audience: aktujo_core::Audience::space(), ..FolderSettings::default() };
            self.put(space, &stream, &FolderEvent::FolderSettings { settings })?;
        }
        self.refresh(space)?;
        if let Some(inside) = inside {
            self.place(space, &stream, inside)?;
        }
        Ok(stream)
    }

    /// Whether this device may change a folder: its owner, or `share` for one of the space.
    fn may_change_folder(&self, space: &SpaceId, folder: &StreamId) -> Result<(), AppError> {
        let owner = self.folder(space, folder)?.owner.clone();
        match owner {
            Owner::Person(person) if person == self.me(space)? => self.may_write(space),
            Owner::Person(_) => Err(AppError::NotAllowed("a person's folder is changed by that person".into())),
            Owner::Space => self.may_write(space).and_then(|()| self.may(space, Right::Share)),
        }
    }

    /// Gives a folder a new name.
    pub fn rename_folder(&mut self, space: &SpaceId, folder: &StreamId, name_text: &str) -> Result<(), AppError> {
        let folder_name = name(name_text)?;
        let current = self.folder(space, folder)?;
        if current.name == folder_name {
            return Ok(());
        }
        match &current.owner {
            Owner::Space => self.may_write(space)?,
            Owner::Person(_) => self.may_change_folder(space, folder)?,
        }
        self.put(space, folder, &FolderEvent::FolderNamed { name: folder_name })?;
        self.refresh(space)
    }

    /// Changes the settings of a folder – its audience reaches everything in it and below it at once.
    pub fn set_folder_settings(
        &mut self,
        space: &SpaceId,
        folder: &StreamId,
        settings: FolderSettings,
    ) -> Result<(), AppError> {
        settings.audience.check()?;
        let current = self.folder(space, folder)?.clone();
        if current.settings == settings {
            return Ok(());
        }
        self.may_change_folder(space, folder)?;
        if current.owner == Owner::Space && settings.audience.is_private() {
            return Err(AppError::NotAllowed("a folder of the space is shown to someone".into()));
        }
        if let Some(kind) = &settings.default_kind {
            self.kind(space, kind)?;
        }
        for rule in &settings.retention {
            if rule.days == 0 {
                return Err(aktujo_core::AccessError::NoDays.into());
            }
        }
        self.put(space, folder, &FolderEvent::FolderSettings { settings })?;
        self.refresh(space)?;
        self.relink(space, folder)
    }

    /// Removes a folder: what it holds stays, only no longer in it.
    pub fn remove_folder(&mut self, space: &SpaceId, folder: &StreamId) -> Result<(), AppError> {
        self.may_change_folder(space, folder)?;
        let above: Vec<StreamId> =
            self.folders(space)?.into_iter().filter(|f| f.folders.contains(folder)).map(|f| f.id.clone()).collect();
        let held: Vec<StreamId> = self.folder(space, folder)?.documents.iter().cloned().collect();
        self.put(space, folder, &FolderEvent::FolderRemoved)?;
        for parent in above {
            if self.may_change_folder(space, &parent).is_ok() {
                self.put(space, &parent, &FolderEvent::FolderUnplaced { folder: folder.clone() })?;
            }
        }
        self.refresh(space)?;
        for stream in held {
            self.relink(space, &stream)?;
        }
        Ok(())
    }

    /// Files a document into a folder: whoever sees the folder sees the document from now on. Unless both are shown to
    /// the space, it needs the right to widen the document's audience and to change the folder. A kind the folder
    /// suggests is suggested for the document, if it has none.
    pub fn file(&mut self, space: &SpaceId, document: &DocumentId, folder: &StreamId) -> Result<(), AppError> {
        let stream = self.stream_of(space, document)?;
        let target = self.folder(space, folder)?.clone();
        if target.documents.contains(&stream) {
            return Ok(());
        }
        self.may_write(space)?;
        let today = aktujo_core::day_of(now_ms());
        let view = self.view(space)?;
        if widens(&target, &view.documents, &view.by_stream, &stream, &today) {
            self.may_change_folder(space, folder)?;
            self.may_change_audience(space, document)?;
        }
        self.put(space, folder, &FolderEvent::DocumentFiled { document: stream.clone() })?;
        self.refresh(space)?;
        self.relink(space, &stream)?;
        let doc = self.document(space, document)?;
        if let Some(kind) = target.settings.default_kind
            && doc.kind.is_none()
            && doc.kind_suggestion.is_none()
            && self.kind(space, &kind).is_ok()
        {
            let event = DocumentEvent::DocumentKind {
                document: document.clone(),
                kind: Some(kind),
                origin: Origin::Suggested { source: Source::Rule { name: format!("folder {}", target.name) } },
            };
            self.write_document(space, &event)?;
        }
        Ok(())
    }

    /// Takes a document out of a folder: who saw it only through the folder gets nothing new of it from now on.
    pub fn unfile(&mut self, space: &SpaceId, document: &DocumentId, folder: &StreamId) -> Result<(), AppError> {
        let stream = self.stream_of(space, document)?;
        let target = self.folder(space, folder)?.clone();
        if !target.documents.contains(&stream) {
            return Ok(());
        }
        self.may_write(space)?;
        let view = self.view(space)?;
        if widens(&target, &view.documents, &view.by_stream, &stream, &aktujo_core::day_of(now_ms()))
            && self.may_change_folder(space, folder).is_err()
        {
            self.may_change_audience(space, document)?;
        }
        self.put(space, folder, &FolderEvent::DocumentUnfiled { document: stream.clone() })?;
        self.refresh(space)?;
        self.relink(space, &stream)
    }

    /// Places a folder into another: whoever sees the one above sees it, and all it holds. A placing that would close
    /// a circle is refused.
    pub fn place(&mut self, space: &SpaceId, folder: &StreamId, into: &StreamId) -> Result<(), AppError> {
        self.folder(space, folder)?;
        let above = self.folder(space, into)?;
        if above.folders.contains(folder) {
            return Ok(());
        }
        if folder == into || below(&self.view(space)?.folders, folder).contains(into) {
            return Err(AppError::NotAllowed("a folder is not placed inside itself".into()));
        }
        self.may_change_folder(space, into)?;
        self.may_change_folder(space, folder)?;
        self.put(space, into, &FolderEvent::FolderPlaced { folder: folder.clone() })?;
        self.refresh(space)?;
        self.relink(space, folder)
    }

    /// Takes a folder out of another.
    pub fn unplace(&mut self, space: &SpaceId, folder: &StreamId, from: &StreamId) -> Result<(), AppError> {
        if !self.folder(space, from)?.folders.contains(folder) {
            return Ok(());
        }
        self.may_change_folder(space, from)?;
        self.put(space, from, &FolderEvent::FolderUnplaced { folder: folder.clone() })?;
        self.refresh(space)?;
        self.relink(space, folder)
    }

    /// The folder of a space with a name, made – the space's – if there is none: for bringing documents in from
    /// elsewhere, or filing by name.
    pub fn folder_named(&mut self, space: &SpaceId, name_text: &str) -> Result<StreamId, AppError> {
        let folder_name = name(name_text)?;
        if let Some(found) = self.folders(space)?.into_iter().find(|f| f.name == folder_name) {
            return Ok(found.id.clone());
        }
        self.make_folder(space, &folder_name, Owner::Space, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewFile, Owner};

    fn pdf(bytes: &[u8]) -> NewFile<'_> {
        NewFile { name: "Bill.pdf", media_type: "application/pdf", bytes }
    }

    #[test]
    fn folders_hold_documents_in_several_orders_at_once() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let space = w.found_space("Home").unwrap();
        let bill = w.add_document(&space, pdf(b"%PDF bill")).unwrap().document;
        let flat = w.make_folder(&space, " Flat ", Owner::Space, None).unwrap();
        let year = w.make_folder(&space, "2026", Owner::Space, None).unwrap();
        let power = w.make_folder(&space, "Power", Owner::Space, Some(&flat)).unwrap();
        w.file(&space, &bill, &power).unwrap();
        w.file(&space, &bill, &year).unwrap();
        w.file(&space, &bill, &year).unwrap();
        let names: Vec<&str> = w.folders_of(&space, &bill).unwrap().iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["2026", "Power"]);
        assert!(w.documents_in(&space, &flat, false).unwrap().is_empty());
        assert_eq!(w.documents_in(&space, &flat, true).unwrap().len(), 1);
        assert!(matches!(w.place(&space, &flat, &power), Err(AppError::NotAllowed(_))), "no circles");

        w.unfile(&space, &bill, &power).unwrap();
        assert!(w.documents_in(&space, &flat, true).unwrap().is_empty());
        w.rename_folder(&space, &year, "Year 2026").unwrap();
        w.remove_folder(&space, &flat).unwrap();
        let names: Vec<&str> = w.folders(&space).unwrap().iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Power", "Year 2026"]);
        assert!(w.view(&space).unwrap().refused.is_empty());
    }

    #[test]
    fn a_folder_suggests_its_kind_and_owner() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let space = w.found_space("Home").unwrap();
        w.add_kind(&space, "Invoice").unwrap();
        let bills = w.make_folder(&space, "Bills", Owner::Space, None).unwrap();
        let mut settings = w.folder(&space, &bills).unwrap().settings.clone();
        settings.default_kind = Some("invoice".into());
        settings.default_owner = Some(aktujo_core::Offer::Space);
        w.set_folder_settings(&space, &bills, settings).unwrap();
        let adding = crate::Adding { folder: Some(bills.clone()), ..crate::Adding::default() };
        let bill = w.add_document_as(&space, pdf(b"%PDF bill"), adding).unwrap().document;
        let doc = w.document(&space, &bill).unwrap();
        assert_eq!(doc.owner, Owner::Space);
        assert_eq!(doc.kind_suggestion.as_ref().map(|s| s.kind.as_str()), Some("invoice"));
        assert_eq!(doc.kind, None, "suggested, never confirmed by itself");
    }
}
