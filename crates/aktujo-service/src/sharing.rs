// SPDX-License-Identifier: MIT
//! Persons, roles, settings, groups, owners, audiences and guest links (`docs/rfc/0007-erasure-and-locks.md`,
//! `0008-visibility.md`, `0009-streams.md`). Audiences are enforced end to end by links of kernoid's streams: a
//! document shown to the space is linked below the space stream, to a person sealed to the person, to a group below
//! the group's stream ([`Workspace::relink`]).

use std::collections::{BTreeMap, BTreeSet};

use aktujo_core::doc::{DocumentEvent, Documents};
use aktujo_core::{
    Audience, Despite, GROUP_KINDS, GroupEvent, LINK_KINDS, Link, LinkEvent, Owner, Owners, PersonEvent, Right, Role,
    Shows, SpaceEvent, SpaceSettings, role_id,
};
use kernoid_core::log::{Event, EventHash, Hlc, Log};
use kernoid_crypt::{
    password,
    stream::{Permission, PersonId},
};
use kernoid_spaces::{
    now_ms,
    store::streams::{Parent, StreamBackend as _},
    streams::AUDIENCE,
};

use crate::{
    AppError, Change, DocumentId, FolderView, Sha256Hash, SpaceId, SpaceRules, StreamId, Workspace,
    access::{Access, Author},
    held::HeldBack,
};

/// The owners each document had, in the order of their time, every change checked.
pub(crate) type OwnerHistory = BTreeMap<DocumentId, Vec<(Hlc, Owner)>>;

/// The owners of every document over time: the one it was added with, if its adder could give it, then every change
/// its author could make – a person gives its own document to the space; `members` gives one of the space to a person.
pub(crate) fn owner_history(access: &Access, log: &Log) -> OwnerHistory {
    let mut owners: OwnerHistory = BTreeMap::new();
    for (_, event) in log.ordered() {
        match event.payload::<DocumentEvent>() {
            Ok(DocumentEvent::DocumentAdded { document, owner, .. }) => {
                if !owners.contains_key(&document) && access.may_own(&access.author(event), &owner).is_ok() {
                    owners.insert(document, vec![(event.time.clone(), owner)]);
                }
            }
            Ok(DocumentEvent::DocumentOwner { document, owner }) => {
                let Some(history) = owners.get_mut(&document) else { continue };
                let current = history.last().map(|(_, o)| o.clone()).unwrap_or_default();
                if may_give(access, &current, &owner, &access.author(event)).is_ok() {
                    history.push((event.time.clone(), owner));
                }
            }
            _ => {}
        }
    }
    owners
}

fn owner_at(owners: &OwnerHistory, document: &DocumentId, at: &Hlc) -> Option<Owner> {
    owners.get(document)?.iter().rev().find(|(time, _)| time <= at).map(|(_, owner)| owner.clone())
}

/// Whether a document may change from `current` to `new` by the author of an event.
pub(crate) fn may_give(access: &Access, current: &Owner, new: &Owner, author: &Author) -> Result<(), String> {
    match (current, new) {
        (Owner::Person(person), Owner::Space) if author.is(person) => Ok(()),
        // A person who left: whoever removed them hands their documents on.
        (Owner::Person(person), _) if access.removed.contains(person) => access.may_at(author, Right::Members),
        (Owner::Space, Owner::Person(_)) => {
            if access.settings_at(Some(&author.at)).owners == Owners::Space {
                return Err("the space owns every document".into());
            }
            access.may_at(author, Right::Members)
        }
        (Owner::Person(_), Owner::Person(_)) | (Owner::Person(_), Owner::Space) => {
            Err("a person's document is given away by that person, to the space".into())
        }
        (Owner::Space, Owner::Space) => Ok(()),
    }
}

/// Whether the author of an event may change the audience of a document owned by `owner`: its owner, or
/// `share` for one of the space.
pub(crate) fn may_change_audience(access: &Access, owner: &Owner, author: &Author) -> Result<(), String> {
    match owner {
        Owner::Person(person) if author.is(person) => Ok(()),
        Owner::Person(_) => Err("only its owner shows a person's document to others".into()),
        Owner::Space => access.may_at(author, Right::Share),
    }
}

/// Whether an audience may be given to a document of `owner`: a document of the space is shown to someone; one of a
/// person may be private where the space allows it.
pub(crate) fn check_audience(settings: &SpaceSettings, owner: &Owner, audience: &Audience) -> Result<(), AppError> {
    if audience.is_private() {
        if *owner == Owner::Space {
            return Err(AppError::NotAllowed("a document of the space is shown to someone".into()));
        }
        if !settings.private_documents {
            return Err(AppError::NotAllowed("this space allows no private documents".into()));
        }
    }
    Ok(())
}

/// Whether the author of a document event was allowed to write it then (`docs/rfc/0009-streams.md`, section 6).
pub(crate) fn check_document(
    access: &Access,
    owners: &OwnerHistory,
    event: &Event,
    payload: &DocumentEvent,
) -> Result<(), String> {
    let at = &event.time;
    let author = &access.author(event);
    match payload {
        DocumentEvent::DocumentAdded { owner, audience, .. } => {
            access.may_at(author, Right::Write)?;
            access.may_own(author, owner)?;
            check_audience(&access.settings_at(Some(at)), owner, audience).map_err(|e| e.to_string())
        }
        DocumentEvent::DocumentOwner { document, owner } => {
            let current = owner_at(owners, document, &before(at)).unwrap_or_default();
            may_give(access, &current, owner, author)
        }
        DocumentEvent::DocumentAudience { document, audience } => {
            let owner = owner_at(owners, document, at).unwrap_or_default();
            may_change_audience(access, &owner, author)?;
            check_audience(&access.settings_at(Some(at)), &owner, audience).map_err(|e| e.to_string())
        }
        DocumentEvent::DocumentLocked { .. } => access.may_at(author, Right::Lock),
        DocumentEvent::DocumentUnlocked { .. } => access.may_at(author, Right::Unlock),
        _ => access.may_at(author, Right::Write),
    }
}

/// The moment just before a timestamp – to read what held when an event was written, not what it wrote.
fn before(at: &Hlc) -> Hlc {
    match at.counter {
        0 => Hlc { wall_ms: at.wall_ms.saturating_sub(1), counter: u32::MAX, device: at.device.clone() },
        n => Hlc { wall_ms: at.wall_ms, counter: n - 1, device: at.device.clone() },
    }
}

/// A group of a space: listed in the space for everyone, or hidden – known only to its persons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupView {
    /// Its identity: its stream.
    pub id: StreamId,
    /// Its name – from its stream, or as listed.
    pub name: String,
    /// Its persons, if this device can open the group.
    pub persons: BTreeSet<PersonId>,
    /// Whether this device can open it – its person is in it, or it made it.
    pub open: bool,
    /// Whether every member of the space sees that it is there.
    pub listed: bool,
    /// The person who made it, if this device can open it.
    pub made_by: Option<PersonId>,
}

/// The groups of a space: those this device can open, with their persons, and those listed in the space.
pub(crate) fn fold_groups(access: &Access, logs: &BTreeMap<StreamId, Log>) -> BTreeMap<StreamId, GroupView> {
    let mut groups = BTreeMap::new();
    for (stream, log) in logs {
        let mut name = access.listed.get(stream).cloned();
        let mut persons = BTreeSet::new();
        let mut removed = false;
        let mut made_by = None;
        for (_, event) in log.ordered() {
            if event.kind == AUDIENCE {
                if let Some(list) = event.members.get("persons").and_then(|p| p.as_array()) {
                    persons = list.iter().filter_map(|p| p.as_str()?.parse().ok()).collect();
                }
                continue;
            }
            let author = access.author(event);
            if !GROUP_KINDS.contains(&event.kind.as_str()) || access.may_at(&author, Right::Groups).is_err() {
                continue;
            }
            made_by = made_by.or(author.person.ok());
            match event.payload::<GroupEvent>() {
                Ok(GroupEvent::GroupNamed { name: named }) => name = Some(named),
                Ok(GroupEvent::GroupRemoved) => removed = true,
                Err(_) => {}
            }
        }
        if !removed {
            groups.insert(
                stream.clone(),
                GroupView {
                    id: stream.clone(),
                    name: name.unwrap_or_else(|| "?".into()),
                    persons,
                    open: true,
                    listed: access.listed.contains_key(stream),
                    made_by,
                },
            );
        }
    }
    for (stream, name) in &access.listed {
        groups.entry(stream.clone()).or_insert_with(|| GroupView {
            id: stream.clone(),
            name: name.clone(),
            persons: BTreeSet::new(),
            open: false,
            listed: true,
            made_by: None,
        });
    }
    groups
}

/// What a guest link shows: a document or a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A document.
    Document(DocumentId),
    /// A folder.
    Folder(StreamId),
}

/// What a new guest link lets a guest do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkTerms<'a> {
    /// It shows exactly what is there now, not always the current revision.
    pub exactly_this: bool,
    /// The last day it can be opened, `YYYY-MM-DD`.
    pub expires: Option<&'a str>,
    /// The password a guest must give.
    pub password: Option<&'a str>,
    /// The guest may save the files.
    pub download: bool,
}

/// A guest link with what it shows and who made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkView {
    /// The link.
    pub link: Link,
    /// What it shows.
    pub target: Target,
    /// The stream it is kept in – of the document or the folder.
    pub stream: StreamId,
    /// The person who made it.
    pub made_by: Option<PersonId>,
    /// When it was made.
    pub at: Hlc,
}

impl LinkView {
    /// The path of its address on a server that serves guest links: `/g/<link>/<secret>`.
    pub fn path(&self) -> String {
        format!("/g/{}/{}", self.link.id, self.link.secret)
    }
}

/// The guest links of the documents and folders of a space, every event checked: making one needs `link` or being
/// the owner of what it shows; revoking it its maker, the owner, or `share`.
pub(crate) fn fold_links(
    access: &Access,
    documents: &Documents,
    by_stream: &BTreeMap<StreamId, DocumentId>,
    folders: &BTreeMap<StreamId, FolderView>,
    logs: &[(StreamId, Log)],
    refused: &mut Vec<(EventHash, String)>,
) -> BTreeMap<String, LinkView> {
    let mut links = BTreeMap::new();
    for (stream, log) in logs {
        let (target, owner) = if let Some(document) = by_stream.get(stream) {
            let Some(doc) = documents.get(document) else { continue };
            (Target::Document(document.clone()), doc.owner.clone())
        } else if let Some(folder) = folders.get(stream) {
            (Target::Folder(stream.clone()), folder.owner.clone())
        } else {
            continue;
        };
        for (hash, event) in log.ordered() {
            if !LINK_KINDS.contains(&event.kind.as_str()) {
                continue;
            }
            let Ok(payload) = event.payload::<LinkEvent>() else { continue };
            let author = access.author(event);
            let owns = owner.person().is_some_and(|p| author.is(p));
            let result = match payload {
                LinkEvent::LinkMade { link } => {
                    if owns { Ok(()) } else { access.may_at(&author, Right::Link) }.map(|()| {
                        links.entry(link.id.clone()).or_insert(LinkView {
                            link,
                            target: target.clone(),
                            stream: stream.clone(),
                            made_by: author.person.clone().ok(),
                            at: event.time.clone(),
                        });
                    })
                }
                LinkEvent::LinkRevoked { link } => {
                    let maker =
                        links.get(&link).and_then(|l: &LinkView| l.made_by.as_ref()).is_some_and(|m| author.is(m));
                    if maker || owns { Ok(()) } else { access.may_at(&author, Right::Share) }.map(|()| {
                        links.remove(&link);
                    })
                }
            };
            if let Err(reason) = result {
                refused.push((hash, reason));
            }
        }
    }
    links
}

/// A password as an Argon2id hash in the PHC format.
fn hash_password(password: &str) -> String {
    password::hash(password.as_bytes(), password::Cost::LOGIN).expect("Argon2id hashes")
}

/// Whether a password is the one an Argon2id hash in the PHC format was made of.
pub(crate) fn password_matches(hash: &str, password: &str) -> bool {
    password::verify(hash, password.as_bytes())
}

impl Workspace {
    // Roles and settings

    /// The roles of a space: those aktujo comes with, as the space changed them, and its own.
    pub fn roles(&self, space: &SpaceId) -> Result<Vec<Role>, AppError> {
        Ok(self.view(space)?.access.roles().into_values().collect())
    }

    /// The rights of this device's person in a space – `None` while it waits to be added.
    pub fn my_rights(&self, space: &SpaceId) -> Result<Option<BTreeSet<Right>>, AppError> {
        let view = self.view(space)?;
        if self.permissions(space)?.is_none() {
            return Ok(None);
        }
        Ok(Some(view.access.rights_of(&self.me(space)?, None)))
    }

    /// Defines a role, or defines it anew. Needs `roles`.
    pub fn define_role(&mut self, space: &SpaceId, mut role: Role) -> Result<(), AppError> {
        role.id = role_id(&role.id)?;
        role.name = aktujo_core::access::name(&role.name)?;
        self.may(space, Right::Roles)?;
        if self.view(space)?.access.roles().get(&role.id) == Some(&role) {
            return Ok(());
        }
        let event = SpaceEvent::RoleDefined { role };
        self.may_tell(space, &event)?;
        self.write_space(space, &event)
    }

    /// Removes a role; its persons fall back to what their devices may do. Needs `roles`.
    pub fn remove_role(&mut self, space: &SpaceId, role: &str) -> Result<(), AppError> {
        self.may(space, Right::Roles)?;
        if !self.view(space)?.access.roles().contains_key(role) {
            return Err(AppError::NotFound(format!("no role {role:?}")));
        }
        let event = SpaceEvent::RoleRemoved { role: role.to_owned() };
        self.may_tell(space, &event)?;
        self.write_space(space, &event)
    }

    /// Gives a person a role. Needs `roles`. What the relay enforces itself – writing, members, purging – follows the
    /// role for every device of the person, if this device may manage the members of a space kept at a relay; it needs
    /// the relay then, and gives no more than this device has itself. The devices of this device's own person stay as
    /// they joined.
    ///
    /// A role defined anew later changes the rights of its persons, but not what the relay lets their devices do until
    /// the role is given again.
    pub fn give_role(&mut self, space: &SpaceId, person: &PersonId, role: &str) -> Result<(), AppError> {
        self.may(space, Right::Roles)?;
        let view = self.view(space)?;
        let Some(rights) = view.access.roles().get(role).map(|r| r.rights.clone()) else {
            return Err(AppError::NotFound(format!("no role {role:?}")));
        };
        if self.streams.roster(space)?.person(person).is_none() {
            return Err(AppError::NotFound(format!("no person {person}")));
        }
        let given = view.access.role_of(person, None) == role;
        if role != aktujo_core::ADMIN {
            self.keeps_an_admin(space, person)?;
        }
        let event = SpaceEvent::RoleGiven { person: person.clone(), role: role.to_owned() };
        // Before the relay is asked: what is refused changes nothing.
        self.may_tell(space, &event)?;
        self.permit(space, person, &rights)?;
        if given {
            return Ok(());
        }
        self.write_space(space, &event)
    }

    /// Whether an event about the space would count, as every device checks it.
    fn may_tell(&self, space: &SpaceId, event: &SpaceEvent) -> Result<(), AppError> {
        self.view(space)?.access.check_space(&self.author(space)?, event).map_err(AppError::NotAllowed)
    }

    /// Lets the devices of another person do what `rights` say, as far as the relay enforces it.
    fn permit(&mut self, space: &SpaceId, person: &PersonId, rights: &BTreeSet<Right>) -> Result<(), AppError> {
        let mine = self.permissions(space)?.unwrap_or_default();
        if self.streams.person(space)? == *person
            || !mine.contains(&Permission::Members)
            || self.streams.relay(space)?.is_none()
        {
            return Ok(());
        }
        let wanted = crate::permissions_of(rights);
        let roster = self.streams.roster(space)?;
        let has: BTreeSet<Permission> =
            roster.devices_of(person).flat_map(|device| device.permissions.iter().copied()).collect();
        if has == wanted {
            return Ok(());
        }
        if let Some(more) = wanted.iter().find(|p| !mine.contains(p) && !has.contains(p)) {
            return Err(AppError::NotAllowed(format!("this device may not give {more:?}: it has not got it")));
        }
        let wanted: Vec<Permission> = wanted.into_iter().collect();
        self.streams.set_permissions(space, person, &wanted)?;
        self.refresh(space)
    }

    /// The settings of a space.
    pub fn settings(&self, space: &SpaceId) -> Result<SpaceSettings, AppError> {
        Ok(self.view(space)?.access.settings())
    }

    /// Changes the settings of a space; documents that are there stay as they are. Needs `roles`.
    pub fn set_settings(&mut self, space: &SpaceId, settings: SpaceSettings) -> Result<(), AppError> {
        settings.audience.check()?;
        self.may(space, Right::Roles)?;
        if settings.audience.is_private() {
            return Err(AppError::NotAllowed(
                "new documents are shown to someone, or to nobody but their owner: say whom".into(),
            ));
        }
        if self.settings(space)? == settings {
            return Ok(());
        }
        self.write_space(space, &SpaceEvent::SpaceSettings { settings })
    }

    // Persons' names

    /// Gives this device's person a name the other members see – kept in a stream of its own, so that it can be
    /// erased ([`Workspace::erase_name`]).
    pub fn name_me(&mut self, space: &SpaceId, name_text: &str) -> Result<(), AppError> {
        self.may_write(space)?;
        let me = self.me(space)?;
        self.name_person(space, me, name_text)
    }

    /// Gives a person a name, in a stream of its own – the person itself, or a member with `members`.
    pub(crate) fn name_person(&mut self, space: &SpaceId, me: PersonId, name_text: &str) -> Result<(), AppError> {
        let name = aktujo_core::access::name(name_text)?;
        let view = self.view(space)?;
        if view.names.get(&me) == Some(&name) {
            return Ok(());
        }
        let stream = match view.access.name_streams.get(&me) {
            Some(stream) if !view.access.purged.contains_key(stream) => stream.clone(),
            _ => {
                let above = self.streams.space_stream(space)?;
                let stream = self.streams.new_stream(space, &Parent::Stream(above))?;
                self.put(space, &stream, &PersonEvent::PersonNamed { person: me.clone(), name: name.clone() })?;
                return self.write_space(space, &SpaceEvent::PersonNameKept { person: me, stream });
            }
        };
        self.put(space, &stream, &PersonEvent::PersonNamed { person: me, name })?;
        self.refresh(space)
    }

    /// Erases a person's name: its stream purged everywhere – the log keeps the person's pseudonym only. The person
    /// itself, or a member with `members`; the device needs kernoid's `purge`.
    pub fn erase_name(&mut self, space: &SpaceId, person: &PersonId) -> Result<(), AppError> {
        let me = self.me(space)?;
        if *person != me {
            self.may(space, Right::Members)?;
        }
        let Some(stream) = self.view(space)?.access.name_streams.get(person).cloned() else {
            return Ok(());
        };
        if self.view(space)?.access.purged.contains_key(&stream) {
            return Ok(());
        }
        self.purge_stream(space, &stream)
    }

    /// Purges a stream at the relay and here, and records that it was purged in the space stream.
    pub(crate) fn purge_stream(&mut self, space: &SpaceId, stream: &StreamId) -> Result<(), AppError> {
        self.purge_despite(space, stream, None)
    }

    /// As [`Workspace::purge_stream`]; the record says what was held back about it, if that was confirmed.
    pub(crate) fn purge_despite(
        &mut self,
        space: &SpaceId,
        stream: &StreamId,
        held: Option<&HeldBack>,
    ) -> Result<(), AppError> {
        if !self.permissions(space)?.unwrap_or_default().contains(&kernoid_crypt::stream::Permission::Purge) {
            return Err(AppError::NotAllowed("this device was not given the right to purge when it joined".into()));
        }
        let despite = held.map(|held| Despite { changes: held.changes, until: held.until });
        self.streams.purge(space, stream)?;
        self.write_space(space, &SpaceEvent::Purged { stream: stream.clone(), despite })
    }

    // Groups

    /// The groups of a space: those this device can open, and those listed in the space.
    pub fn groups(&self, space: &SpaceId) -> Result<Vec<&GroupView>, AppError> {
        let mut groups: Vec<&GroupView> = self.view(space)?.groups.values().collect();
        groups.sort_by_key(|a| a.name.to_lowercase());
        Ok(groups)
    }

    /// A group this device sees.
    pub fn group(&self, space: &SpaceId, group: &StreamId) -> Result<&GroupView, AppError> {
        let found =
            self.view(space)?.groups.get(group).ok_or_else(|| AppError::NotFound(format!("no group {group}")))?;
        if !found.open {
            return Err(AppError::NotAllowed(
                "this device cannot open that group: only its persons and its maker".into(),
            ));
        }
        Ok(found)
    }

    /// Makes a group of persons with a name; `listed`: every member sees that it is there and its name, else it is
    /// hidden. Needs `groups`. Its persons and this device can change it; a member with `groups` who is in neither
    /// cannot – OPEN (kernoid: a group's key for those who manage it).
    pub fn make_group(
        &mut self,
        space: &SpaceId,
        name_text: &str,
        persons: &[PersonId],
        listed: bool,
    ) -> Result<StreamId, AppError> {
        let name = aktujo_core::access::name(name_text)?;
        self.may_write(space)?;
        self.may(space, Right::Groups)?;
        let group = self.streams.new_group(space, persons)?;
        self.put(space, &group, &GroupEvent::GroupNamed { name: name.clone() })?;
        if listed {
            self.write_space(space, &SpaceEvent::GroupListed { group: group.clone(), name })?;
        } else {
            self.refresh(space)?;
        }
        Ok(group)
    }

    /// Renames a group. Needs `groups`.
    pub fn rename_group(&mut self, space: &SpaceId, group: &StreamId, name_text: &str) -> Result<(), AppError> {
        let name = aktujo_core::access::name(name_text)?;
        self.may(space, Right::Groups)?;
        let listed = self.group(space, group)?.listed;
        self.put(space, group, &GroupEvent::GroupNamed { name: name.clone() })?;
        if listed {
            self.write_space(space, &SpaceEvent::GroupListed { group: group.clone(), name })
        } else {
            self.refresh(space)
        }
    }

    /// Lists a group in the space, or hides it. Needs `groups`.
    pub fn list_group(&mut self, space: &SpaceId, group: &StreamId, listed: bool) -> Result<(), AppError> {
        self.may(space, Right::Groups)?;
        let found = self.group(space, group)?;
        if found.listed == listed {
            return Ok(());
        }
        let event = match listed {
            true => SpaceEvent::GroupListed { group: group.clone(), name: found.name.clone() },
            false => SpaceEvent::GroupUnlisted { group: group.clone() },
        };
        self.write_space(space, &event)
    }

    /// Adds a person to a group: they see what is shown to it, from before too. Needs `groups`.
    pub fn add_to_group(&mut self, space: &SpaceId, group: &StreamId, person: &PersonId) -> Result<(), AppError> {
        self.may(space, Right::Groups)?;
        self.group(space, group)?;
        self.streams.add_to_group(space, group, person)?;
        self.refresh(space)
    }

    /// Takes a person out of a group: nothing written from then on reaches them through it; what they read, they
    /// may have kept. Needs `groups`.
    pub fn remove_from_group(&mut self, space: &SpaceId, group: &StreamId, person: &PersonId) -> Result<(), AppError> {
        self.may(space, Right::Groups)?;
        self.group(space, group)?;
        self.streams.remove_from_group(space, group, person)?;
        self.refresh(space)
    }

    /// Removes a group: nothing is shown to it any more. Needs `groups`.
    pub fn remove_group(&mut self, space: &SpaceId, group: &StreamId) -> Result<(), AppError> {
        self.may(space, Right::Groups)?;
        let listed = self.group(space, group)?.listed;
        self.put(space, group, &GroupEvent::GroupRemoved)?;
        if listed {
            self.write_space(space, &SpaceEvent::GroupUnlisted { group: group.clone() })?;
        }
        self.refresh(space)?;
        // Also those whoever asks does not see: nothing is shown to a group that is gone.
        let streams: Vec<StreamId> = self.whole(space)?.by_stream.keys().cloned().collect();
        for stream in streams {
            if self.streams.store().parents(space, &stream)?.contains(&Parent::Stream(group.clone())) {
                let targets = self.targets(space, &stream)?.unwrap_or_default();
                if !targets.contains(&Parent::Stream(group.clone())) {
                    self.relink(space, &stream)?;
                }
            }
        }
        Ok(())
    }

    // Owners and audiences

    /// Whether this device may change the audience of a document of `owner`.
    pub(crate) fn may_show(&self, space: &SpaceId, owner: &Owner) -> Result<(), AppError> {
        match owner {
            Owner::Person(person) if *person == self.me(space)? => Ok(()),
            Owner::Person(_) => Err(AppError::NotAllowed("only its owner shows a person's document to others".into())),
            Owner::Space => self.may(space, Right::Share),
        }
    }

    /// Gives a document a new owner: a person gives its own to the space; a member with `members` gives one of the
    /// space to a person – unless the space owns everything. Not part of a revision; allowed on locked documents.
    pub fn set_owner(&mut self, space: &SpaceId, document: &DocumentId, owner: Owner) -> Result<(), AppError> {
        self.change_one(space, document, Change::Owner(owner))
    }

    /// Shows a document to whom `audience` says, besides its owner – making it smaller says what cannot be taken back:
    /// what someone read, they may have kept. Its owner, or `share` for a document of the space.
    pub fn set_audience(&mut self, space: &SpaceId, document: &DocumentId, audience: Audience) -> Result<(), AppError> {
        self.change_one(space, document, Change::Audience(audience))
    }

    // Guest links

    /// The guest links of a document or a folder.
    pub fn links(&self, space: &SpaceId, target: &Target) -> Result<Vec<&LinkView>, AppError> {
        let mut links: Vec<&LinkView> = self.view(space)?.links.values().filter(|l| l.target == *target).collect();
        links.sort_by(|a, b| a.at.cmp(&b.at));
        Ok(links)
    }

    /// Every guest link of a space, the newest first: those of the documents and folders that are seen here.
    pub fn all_links(&self, space: &SpaceId) -> Result<Vec<&LinkView>, AppError> {
        let mut links: Vec<&LinkView> = self.view(space)?.links.values().collect();
        links.sort_by(|a, b| b.at.cmp(&a.at));
        Ok(links)
    }

    fn target_stream(&self, space: &SpaceId, target: &Target) -> Result<(StreamId, Owner), AppError> {
        Ok(match target {
            Target::Document(document) => {
                (self.stream_of(space, document)?, self.document(space, document)?.owner.clone())
            }
            Target::Folder(folder) => (folder.clone(), self.folder(space, folder)?.owner.clone()),
        })
    }

    /// Makes a guest link (`docs/rfc/0008-visibility.md`, section 8): to a document or a folder, showing always the
    /// current revision or exactly this one, until a day, with a password, with or without download. Needs `link`, or
    /// owning what it shows. A guest opens it where a server of the space serves guest links (`aktujo serve
    /// --guests`); a relay alone does not. What the `rules` of the space do not allow is refused; where they set a longest
    /// duration, a link without an end gets the last day.
    pub fn make_link(
        &mut self,
        space: &SpaceId,
        target: &Target,
        terms: LinkTerms<'_>,
        rules: &SpaceRules,
    ) -> Result<LinkView, AppError> {
        let LinkTerms { exactly_this, expires, password, download } = terms;
        let password = password.filter(|p| !p.is_empty());
        self.may_write(space)?;
        let (stream, owner) = self.target_stream(space, target)?;
        if owner.person() != Some(&self.me(space)?) {
            self.may(space, Right::Link)?;
        }
        if let Some(day) = expires
            && !aktujo_core::is_day(day)
        {
            return Err(aktujo_core::AccessError::Day(day.into()).into());
        }
        if !rules.hold_in(space) {
            return Err(AppError::NotAllowed("these are the rules of another space".into()));
        }
        let expires = rules.admit(expires, password.is_some(), download, now_ms())?;
        let shows = match (exactly_this, target) {
            (false, _) => Shows::Current,
            (true, Target::Document(document)) => Shows::Revision { revision: self.keep_snapshot(space, document)? },
            (true, Target::Folder(folder)) => {
                let documents: Vec<DocumentId> =
                    self.documents_in(space, folder, false)?.into_iter().map(|d| d.id.clone()).collect();
                let mut held = Vec::new();
                for document in documents {
                    let revision = self.keep_snapshot(space, &document)?;
                    held.push(serde_json::json!({"document": document, "revision": revision}));
                }
                let snapshot = serde_json::json!({"type": "folder", "folder": folder, "documents": held});
                let bytes = kernoid_core::to_canonical_vec(&snapshot).expect("canonical JSON");
                Shows::Revision { revision: self.keep_original(space, folder, &bytes)? }
            }
        };
        let id = kernoid_codec::base64::hex::encode(kernoid_core::random::<12>());
        let link = Link {
            id: id.clone(),
            secret: kernoid_codec::base64::hex::encode(kernoid_core::random::<32>()),
            shows,
            expires,
            password: password.map(hash_password),
            download,
        };
        self.put(space, &stream, &LinkEvent::LinkMade { link })?;
        self.refresh(space)?;
        Ok(self.view(space)?.links.get(&id).cloned().expect("just made"))
    }

    /// Revokes a guest link: whoever opens it from now on gets nothing; what was seen may have been kept. Its maker,
    /// the owner of what it shows, or `share`.
    pub fn revoke_link(&mut self, space: &SpaceId, link: &str) -> Result<(), AppError> {
        let found =
            self.view(space)?.links.get(link).cloned().ok_or_else(|| AppError::NotFound(format!("no link {link}")))?;
        let me = self.me(space)?;
        let (_, owner) = self.target_stream(space, &found.target)?;
        if found.made_by.as_ref() != Some(&me) && owner.person() != Some(&me) {
            self.may(space, Right::Share)?;
        }
        self.put(space, &found.stream, &LinkEvent::LinkRevoked { link: link.to_owned() })?;
        self.refresh(space)
    }

    /// Keeps the snapshot of a document's current revision in its stream, if it is not there yet; returns its hash.
    pub(crate) fn keep_snapshot(&mut self, space: &SpaceId, document: &DocumentId) -> Result<Sha256Hash, AppError> {
        let snapshot = self.document(space, document)?.snapshot();
        let hash = Sha256Hash::of(&snapshot);
        if self.view(space)?.originals.contains_key(&hash) {
            return Ok(hash);
        }
        let stream = self.stream_of(space, document)?;
        self.keep_original(space, &stream, &snapshot)
    }
}
