// SPDX-License-Identifier: AGPL-3.0-or-later
//! Folders, persons, roles and rights, groups, owners and audiences, locks and rules, purging and guest links
//! (`docs/rfc/0007-erasure-and-locks.md`, `0008-visibility.md`, `0009-streams.md`). The types of `aktujo-core` are
//! mirrored here in the same JSON, and converted through it.

use axum::{
    Json, Router,
    extract::{Path, Query},
    http::StatusCode,
    routing::{delete, get, post, put},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use utoipa::{OpenApi, ToSchema};

use aktujo_service::{
    Audience, Change, DocumentId, Due, FolderSettings, Leaving, LinkTerms, LockRule, Owner, PersonId, Role, SpaceId,
    SpaceRules, SpaceSettings, StreamId, Target, Workspace,
};

use crate::{
    Answer, ApiError, CHANGES_MAX, DocumentView, Language, Problem, Shared, ValueView, change, ids, not_found, space,
};

/// The description of these routes in OpenAPI.
#[derive(Debug, OpenApi)]
#[openapi(
    paths(
        folders,
        make_folder,
        change_folder,
        set_folder_settings,
        remove_folder,
        place_folder,
        unplace_folder,
        file_document,
        unfile_document,
        set_owner,
        set_audience,
        change_documents,
        lock,
        unlock,
        revision,
        purge,
        document_links,
        make_document_link,
        folder_links,
        make_folder_link,
        link_rules,
        space_links,
        revoke_link,
        roles,
        define_role,
        remove_role,
        give_role,
        settings,
        set_settings,
        groups,
        make_group,
        change_group,
        remove_group,
        add_to_group,
        remove_from_group,
        lock_rules,
        define_lock_rule,
        remove_lock_rule,
        due,
        apply_rules,
        conflicts
    ),
    components(schemas(Problem))
)]
pub struct AccessDoc;

/// A value of `aktujo-core` from its mirror, or back: the JSON is the same.
fn mirror<A: Serialize, B: DeserializeOwned>(value: &A) -> Result<B, ApiError> {
    let json =
        serde_json::to_value(value).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    serde_json::from_value(json).map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))
}

fn stream(id: &str, what: &str) -> Result<StreamId, ApiError> {
    id.trim().parse().map_err(|_| not_found(what))
}

fn person(id: &str) -> Result<PersonId, ApiError> {
    id.trim().parse().map_err(|_| not_found("such person"))
}

fn owner(text: &str) -> Result<Owner, ApiError> {
    text.trim().parse().map_err(|_| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, format!("no owner {text:?}")))
}

// What is shown and taken

/// A right in a space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RightName {
    /// See what one is shown.
    Read,
    /// Add and change documents.
    Write,
    /// Invite and remove persons and devices.
    Members,
    /// Define roles and give them.
    Roles,
    /// Make and change groups.
    Groups,
    /// Change whom documents and folders are shown to, and whose they are.
    Share,
    /// Make guest links.
    Link,
    /// Lock revisions, define lock rules.
    Lock,
    /// Lift locks.
    Unlock,
    /// Purge documents of the space for good.
    Purge,
    /// Write for other persons – for servers only.
    Act,
}

/// A role: a name for a set of rights.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RoleView {
    /// Its identity: lower case letters, digits and `-`.
    pub id: String,
    /// The name people read.
    pub name: String,
    /// What it allows.
    pub rights: Vec<RightName>,
}

/// The roles of a space, and what the person of this device may do.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RolesView {
    /// The roles: `admin`, `user` and `guest` unless defined anew, and any defined.
    pub roles: Vec<RoleView>,
    /// What the person of this device may do here; none while the device waits to be taken in.
    pub mine: Option<Vec<RightName>>,
}

/// A role to give a person.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RoleChoice {
    /// The role's identity.
    pub role: String,
}

/// Whom a grant shows something to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToName {
    /// Everyone in the space.
    Space,
    /// One person.
    Person,
    /// A group.
    Group,
}

/// Showing something to the space, a person or a group, maybe until a day.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GrantView {
    /// Whom.
    pub to: ToName,
    /// The person, with `to: person`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    /// The group, with `to: group`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The last day, `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

/// Whom something is shown to besides its owner: no grants – private.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct AudienceView {
    /// The grants.
    pub grants: Vec<GrantView>,
}

/// Whose new documents are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OfferName {
    /// The person who adds it.
    Adder,
    /// The space.
    Space,
}

/// Whether persons choose whose a new document is, or every document is the space's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OwnersName {
    /// Persons choose; `offer` is what is offered.
    Chosen,
    /// Every document is the space's.
    Space,
}

/// The settings of a space.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SettingsView {
    /// Whose new documents are.
    pub owners: OwnersName,
    /// With `owners: chosen`, what is offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<OfferName>,
    /// Whether a person may keep documents nobody else is shown.
    pub private_documents: bool,
    /// Whom new documents are shown to.
    pub audience: AudienceView,
    /// Whether a locked document may get new revisions, unless a lock says otherwise.
    pub new_revisions: bool,
}

/// When a rule counts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SinceName {
    /// When the document was added.
    Added,
    /// The confirmed date of a field, `key`.
    Field,
}

/// What a lock rule applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeName {
    /// Every document.
    All,
    /// Documents of a kind, `kind`.
    Kind,
    /// Documents in a folder, `folder`, or below it.
    Folder,
}

/// A lock rule: documents are locked a number of days after a date.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LockRuleView {
    /// Its identity.
    pub id: String,
    /// What it applies to.
    pub scope: ScopeName,
    /// With `scope: kind`, the kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// With `scope: folder`, the folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// After how many days.
    pub days: u32,
    /// From when.
    pub from: SinceName,
    /// With `from: field`, the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Why, for people.
    pub reason: String,
    /// Whether a locked document may get new revisions.
    pub new_revisions: bool,
}

/// A retention rule of a folder: its documents go into the bin a number of days after a date.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RetentionView {
    /// After how many days.
    pub days: u32,
    /// From when.
    pub from: SinceName,
    /// With `from: field`, the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Why, for people.
    pub reason: String,
}

/// The settings of a folder, which its documents inherit.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct FolderSettingsView {
    /// Whom the folder and what is filed into it are shown to.
    pub audience: AudienceView,
    /// The kind suggested for documents filed into it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_kind: Option<String>,
    /// Whose documents added into it are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_owner: Option<OfferName>,
    /// When its documents go into the bin.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub retention: Vec<RetentionView>,
}

/// A folder.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FolderApiView {
    /// Its identity.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Whose it is: `space` or a person's identity.
    pub owner: String,
    /// Its settings.
    pub settings: FolderSettingsView,
    /// The documents filed into it that this device can read.
    pub documents: Vec<String>,
    /// The folders placed into it.
    pub folders: Vec<String>,
}

/// A new folder.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewFolder {
    /// Its name.
    pub name: String,
    /// Whose it is: `space` (default) or this person's identity.
    #[serde(default)]
    pub owner: Option<String>,
    /// The folder to place it into.
    #[serde(default)]
    pub inside: Option<String>,
}

/// A folder's new name.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FolderName {
    /// The name.
    pub name: String,
}

/// A folder to file into or place into.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FolderChoice {
    /// The folder.
    pub folder: String,
}

/// A new owner.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OwnerChange {
    /// `space` or a person's identity.
    pub owner: String,
}

/// A change of a document.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum ChangeView {
    /// A new title.
    Title(String),
    /// The identity of the kind a person confirms; none: the document has no kind.
    Kind(Option<String>),
    /// The value of a field a person confirms.
    Field {
        /// The key of the field.
        key: String,
        /// The value; it must fit the field of the document's kind.
        value: ValueView,
    },
    /// The key of a field to empty.
    ClearField(String),
    /// Whom it is shown to besides its owner; no grants – private.
    Audience(AudienceView),
    /// The new owner: `space` or a person's identity.
    Owner(String),
    /// The folder to file it into.
    File(String),
    /// The folder to take it out of.
    Unfile(String),
    /// Into the bin.
    Trash,
    /// Out of the bin.
    Restore,
}

impl TryFrom<ChangeView> for Change {
    type Error = ApiError;

    fn try_from(change: ChangeView) -> Result<Self, ApiError> {
        Ok(match change {
            ChangeView::Title(title) => Change::Title(title),
            ChangeView::Kind(kind) => Change::Kind(kind),
            ChangeView::Field { key, value } => Change::Field { key, value: value.into() },
            ChangeView::ClearField(key) => Change::ClearField(key),
            ChangeView::Audience(audience) => Change::Audience(mirror(&audience)?),
            ChangeView::Owner(new) => Change::Owner(owner(&new)?),
            ChangeView::File(folder) => Change::File(stream(&folder, "such folder")?),
            ChangeView::Unfile(folder) => Change::Unfile(stream(&folder, "such folder")?),
            ChangeView::Trash => Change::Trash,
            ChangeView::Restore => Change::Restore,
        })
    }
}

/// The same change of some documents.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ChangeOf {
    /// The documents.
    pub documents: Vec<String>,
    /// What changes.
    pub change: ChangeView,
}

/// Changes to make at once.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Changes {
    /// The changes, in their order; at most 200, each counted for each of its documents.
    pub changes: Vec<ChangeOf>,
}

/// What was changed.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Changed {
    /// The documents that are not as they were; one that was as it should be already is not named.
    pub documents: Vec<String>,
}

/// A new lock.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewLock {
    /// Why, for people.
    pub reason: String,
    /// Whether the document may get new revisions; none: as the space says.
    #[serde(default)]
    pub new_revisions: Option<bool>,
}

/// A revision as its snapshot holds it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RevisionView {
    /// The document.
    pub document: String,
    /// Its title.
    pub title: String,
    /// Its confirmed kind.
    pub kind: Option<String>,
    /// Its fields with a confirmed value.
    pub fields: Vec<RevisionField>,
    /// Its files, in order.
    pub files: Vec<RevisionFile>,
}

/// A confirmed field of a revision.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RevisionField {
    /// The key.
    pub key: String,
    /// The value.
    pub value: ValueView,
}

/// A file of a revision.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RevisionFile {
    /// Its name.
    pub name: String,
    /// Its media type.
    pub media_type: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its hash, `sha256:…`.
    pub sha256: String,
}

/// A guest link.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LinkApiView {
    /// Its identity.
    pub id: String,
    /// The path of its address on a server of the space that serves guests: `/g/<id>/<secret>` at the address of
    /// `aktujo serve --guests`; a server for many people has it below a path of its own.
    pub path: String,
    /// The revision it shows, `sha256:…`; none: always the current one.
    pub revision: Option<String>,
    /// The last day it can be opened.
    pub expires: Option<String>,
    /// Whether it has a password.
    pub password: bool,
    /// Whether the guest may download the files. If not, PDFs and pictures (PNG, JPEG, WebP, GIF) are shown, and no other
    /// file is given, unless whoever runs the server chose otherwise.
    pub download: bool,
    /// The person who made it.
    pub made_by: Option<String>,
    /// When it was made, in milliseconds since 1970.
    pub made: u64,
    /// Whether it can be opened now: it has not ended, the rules of the administration allow it, and what it shows is not
    /// in the bin.
    pub open: bool,
    /// The rule that closes it, `links.allowed` for example; it opens again when the rule is taken back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_by: Option<String>,
    /// When it ends, in milliseconds since 1970, by its last day or earlier by the rules; none: not by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends: Option<u64>,
    /// Whether a guest may download the files now: the rules may forbid what the link allows.
    pub may_download: bool,
    /// Whether its document is in the bin. A link that always shows the current revision then shows nothing, until the
    /// document is taken out.
    pub in_bin: bool,
}

/// A guest link in a list of all of a space, with what it leads to.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SpaceLinkView {
    /// The document it shows – or else a folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    /// The folder it shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The title of the document, or the name of the folder.
    pub title: String,
    /// The link.
    #[serde(flatten)]
    pub link: LinkApiView,
}

/// What the administration allows guest links in a space.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LinkRulesView {
    /// Links can be made, and those there are open.
    pub allowed: bool,
    /// A link needs a last day.
    pub expiry_required: bool,
    /// A link ends at the latest so many days after it was made; none: no such rule.
    pub max_days: Option<u32>,
    /// A link needs a password.
    pub password_required: bool,
    /// Links may allow downloading.
    pub download: bool,
}

impl LinkApiView {
    fn of(shared: &Shared, link: &aktujo_service::LinkView, in_bin: bool, rules: &SpaceRules) -> Self {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let open = rules.open(link, u64::try_from(now.as_millis()).unwrap_or(u64::MAX));
        let shows = !in_bin || link.link.shows != aktujo_service::Shows::Current;
        LinkApiView {
            id: link.link.id.clone(),
            path: format!("{}{}", shared.links, link.path()),
            revision: match &link.link.shows {
                aktujo_service::Shows::Current => None,
                aktujo_service::Shows::Revision { revision } => Some(revision.to_string()),
            },
            expires: link.link.expires.clone(),
            password: link.link.password.is_some(),
            download: link.link.download,
            made_by: link.made_by.as_ref().map(ToString::to_string),
            made: link.at.wall_ms,
            open: open.is_ok() && shows,
            closed_by: open.err().and_then(|closed| closed.policy()).map(str::to_owned),
            ends: open.ok().and_then(|open| u64::try_from(open.expires?).ok()?.checked_mul(1000)),
            may_download: shows && open.is_ok_and(|open| open.download),
            in_bin,
        }
    }
}

/// A new guest link.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct NewLink {
    /// Show exactly what it is now, not always the current revision.
    pub exactly_this: bool,
    /// The last day it can be opened, `YYYY-MM-DD`.
    pub expires: Option<String>,
    /// A password the guest must give.
    pub password: Option<String>,
    /// Whether the guest may download the files. If not, PDFs and pictures (PNG, JPEG, WebP, GIF) are shown, and no other
    /// file is given, unless whoever runs the server chose otherwise.
    pub download: bool,
}

/// A group of persons.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GroupApiView {
    /// Its identity.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Its persons, as far as this device can see.
    pub persons: Vec<String>,
    /// Whether this device holds its key – it can change it.
    pub open: bool,
    /// Whether it is listed for everyone in the space.
    pub listed: bool,
}

/// A new group.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewGroup {
    /// Its name.
    pub name: String,
    /// Its persons.
    #[serde(default)]
    pub persons: Vec<String>,
    /// Whether to list it for everyone in the space.
    #[serde(default)]
    pub listed: bool,
}

/// A change of a group: a new name, being listed or not.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct GroupChange {
    /// A new name.
    pub name: Option<String>,
    /// Whether it is listed.
    pub listed: Option<bool>,
}

/// A person to add.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PersonChoice {
    /// The person's identity.
    pub person: String,
}

/// The name of the person of this device.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PersonName {
    /// The name.
    pub name: String,
}

/// What is due under a rule.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DueView {
    /// The document.
    pub document: String,
    /// `lock` by a lock rule, or `bin` by a folder's retention rule.
    pub what: String,
    /// The lock rule.
    pub rule: Option<String>,
    /// The folder.
    pub folder: Option<String>,
    /// Why.
    pub reason: Option<String>,
}

/// What applying the rules did.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AppliedView {
    /// Documents locked.
    pub locked: Vec<String>,
    /// Documents put into the bin.
    pub binned: Vec<String>,
}

/// Where a removed person's documents go.
#[derive(Debug, Clone, Default, Deserialize, utoipa::IntoParams)]
pub struct LeavingQuery {
    /// `space` (default), `erase` – purge them and erase the name –, or another person's identity.
    pub leaving: Option<String>,
    /// With `erase`: the `code` of `held_back`, once a person was shown it and confirmed.
    pub confirmed: Option<String>,
}

/// That something is deleted for good in spite of changes that are not shown yet.
#[derive(Debug, Clone, Default, Deserialize, utoipa::IntoParams)]
pub struct Confirmed {
    /// The `code` of `held_back`, once a person was shown it and confirmed.
    pub confirmed: Option<String>,
}

impl LeavingQuery {
    /// What it says.
    pub fn leaving(&self) -> Result<Leaving, ApiError> {
        Ok(match self.leaving.as_deref().map(str::trim) {
            None | Some("" | "space") => Leaving::ToSpace,
            Some("erase") => match &self.confirmed {
                Some(code) => Leaving::EraseConfirmed(code.clone()),
                None => Leaving::Erase,
            },
            Some(other) => Leaving::To(person(other)?),
        })
    }
}

fn role_view(role: &Role) -> Result<RoleView, ApiError> {
    mirror(role)
}

fn folder_view(workspace: &Workspace, space: &SpaceId, folder: &aktujo_service::FolderView) -> Answer<FolderApiView> {
    let documents = workspace.documents_in(space, &folder.id, false)?.iter().map(|d| d.id.to_string()).collect();
    Ok(Json(FolderApiView {
        id: folder.id.to_string(),
        name: folder.name.clone(),
        owner: folder.owner.to_string(),
        settings: mirror(&folder.settings)?,
        documents,
        folders: folder.folders.iter().map(ToString::to_string).collect(),
    }))
}

fn group_view(group: &aktujo_service::GroupView) -> GroupApiView {
    GroupApiView {
        id: group.id.to_string(),
        name: group.name.clone(),
        persons: group.persons.iter().map(ToString::to_string).collect(),
        open: group.open,
        listed: group.listed,
    }
}

// Folders

/// The folders of a space this device can read.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/folders", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Vec<FolderApiView>), (status = 404, body = Problem)))]
async fn folders(shared: Shared, Path(s): Path<String>) -> Answer<Vec<FolderApiView>> {
    let space = space(&s)?;
    let workspace = shared.lock();
    let mut views = Vec::new();
    for folder in workspace.folders(&space)? {
        views.push(folder_view(&workspace, &space, folder)?.0);
    }
    Ok(Json(views))
}

/// Makes a folder.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/folders", request_body = NewFolder,
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = FolderApiView), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn make_folder(shared: Shared, Path(s): Path<String>, Json(new): Json<NewFolder>) -> Answer<FolderApiView> {
    let space = space(&s)?;
    let owner = owner(new.owner.as_deref().unwrap_or("space"))?;
    let inside = new.inside.as_deref().map(|f| stream(f, "such folder")).transpose()?;
    let mut workspace = shared.lock();
    let id = workspace.make_folder(&space, &new.name, owner, inside.as_ref())?;
    shared.changed();
    folder_view(&workspace, &space, workspace.folder(&space, &id)?)
}

/// Gives a folder a new name.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/folders/{folder}", request_body = FolderName,
    params(("space" = String, Path, description = "the space"), ("folder" = String, Path, description = "the folder")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn change_folder(
    shared: Shared,
    Path((s, f)): Path<(String, String)>,
    Json(new): Json<FolderName>,
) -> Result<StatusCode, ApiError> {
    shared.lock().rename_folder(&space(&s)?, &stream(&f, "such folder")?, &new.name)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Sets a folder's settings: whom it is shown to, the kind and owner it offers, its retention rules.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/folders/{folder}/settings", request_body = FolderSettingsView,
    params(("space" = String, Path, description = "the space"), ("folder" = String, Path, description = "the folder")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn set_folder_settings(
    shared: Shared,
    Path((s, f)): Path<(String, String)>,
    Json(new): Json<FolderSettingsView>,
) -> Result<StatusCode, ApiError> {
    let settings: FolderSettings = mirror(&new)?;
    shared.lock().set_folder_settings(&space(&s)?, &stream(&f, "such folder")?, settings)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Removes a folder; its documents stay.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/folders/{folder}",
    params(("space" = String, Path, description = "the space"), ("folder" = String, Path, description = "the folder")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn remove_folder(shared: Shared, Path((s, f)): Path<(String, String)>) -> Result<StatusCode, ApiError> {
    shared.lock().remove_folder(&space(&s)?, &stream(&f, "such folder")?)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Places a folder into another one – a folder can be in several.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/folders/{folder}/folders", request_body = FolderChoice,
    params(("space" = String, Path, description = "the space"), ("folder" = String, Path, description = "the folder to place into")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn place_folder(
    shared: Shared,
    Path((s, f)): Path<(String, String)>,
    Json(choice): Json<FolderChoice>,
) -> Result<StatusCode, ApiError> {
    let into = stream(&f, "such folder")?;
    shared.lock().place(&space(&s)?, &stream(&choice.folder, "such folder")?, &into)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Takes a folder out of another one.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/folders/{folder}/folders/{inner}",
    params(("space" = String, Path, description = "the space"), ("folder" = String, Path, description = "the outer folder"),
        ("inner" = String, Path, description = "the folder to take out")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn unplace_folder(
    shared: Shared,
    Path((s, f, inner)): Path<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    shared.lock().unplace(&space(&s)?, &stream(&inner, "such folder")?, &stream(&f, "such folder")?)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Files a document into a folder; it suggests the folder's kind.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/documents/{document}/folders", request_body = FolderChoice,
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn file_document(
    shared: Shared,
    Language(language): Language,
    Path(path): Path<(String, String)>,
    Json(choice): Json<FolderChoice>,
) -> Answer<DocumentView> {
    let folder = stream(&choice.folder, "such folder")?;
    change(&shared, &language, path, |w, s, d| w.file(s, d, &folder))
}

/// Takes a document out of a folder.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/documents/{document}/folders/{folder}",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document"),
        ("folder" = String, Path, description = "the folder")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn unfile_document(
    shared: Shared,
    Language(language): Language,
    Path((s, d, f)): Path<(String, String, String)>,
) -> Answer<DocumentView> {
    let folder = stream(&f, "such folder")?;
    change(&shared, &language, (s, d), |w, s, d| w.unfile(s, d, &folder))
}

// Owners and audiences

/// Gives a document to the space or to a person.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/documents/{document}/owner", request_body = OwnerChange,
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn set_owner(
    shared: Shared,
    Language(language): Language,
    Path(path): Path<(String, String)>,
    Json(new): Json<OwnerChange>,
) -> Answer<DocumentView> {
    let owner = owner(&new.owner)?;
    change(&shared, &language, path, |w, s, d| w.set_owner(s, d, owner))
}

/// Sets whom a document is shown to besides its owner; no grants – private.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/documents/{document}/audience", request_body = AudienceView,
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn set_audience(
    shared: Shared,
    Language(language): Language,
    Path(path): Path<(String, String)>,
    Json(new): Json<AudienceView>,
) -> Answer<DocumentView> {
    let audience: Audience = mirror(&new)?;
    change(&shared, &language, path, |w, s, d| w.set_audience(s, d, audience))
}

/// Changes many documents at once – all of the changes or none: if one is refused, nothing is written, and the error
/// names its document.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/changes", request_body = Changes,
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Changed), (status = 403, body = Problem), (status = 404, body = Problem),
        (status = 413, body = Problem, description = "too many changes"), (status = 422, body = Problem)))]
async fn change_documents(shared: Shared, Path(s): Path<String>, Json(new): Json<Changes>) -> Answer<Changed> {
    let space = space(&s)?;
    if new.changes.iter().map(|change| change.documents.len()).sum::<usize>() > CHANGES_MAX {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, format!("more than {CHANGES_MAX} changes at once")));
    }
    let mut changes = Vec::new();
    for ChangeOf { documents, change } in new.changes {
        let change = Change::try_from(change)?;
        for document in documents {
            let document = document.trim().parse::<DocumentId>().map_err(|_| not_found("such document"))?;
            changes.push((document, change.clone()));
        }
    }
    let changed = shared.lock().change(&space, &changes)?;
    if !changed.is_empty() {
        shared.changed();
    }
    Ok(Json(Changed { documents: changed.iter().map(ToString::to_string).collect() }))
}

// Locks and purging

/// Locks the current revision of a document.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/documents/{document}/locks", request_body = NewLock,
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn lock(
    shared: Shared,
    Language(language): Language,
    Path(path): Path<(String, String)>,
    Json(new): Json<NewLock>,
) -> Answer<DocumentView> {
    change(&shared, &language, path, |w, s, d| w.lock(s, d, &new.reason, new.new_revisions).map(|_| ()))
}

/// Lifts a lock.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/documents/{document}/locks/{lock}",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document"),
        ("lock" = String, Path, description = "the lock")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn unlock(
    shared: Shared,
    Language(language): Language,
    Path((s, d, lock)): Path<(String, String, String)>,
) -> Answer<DocumentView> {
    change(&shared, &language, (s, d), |w, s, d| w.unlock(s, d, &lock))
}

/// A revision of a document – the one a lock fixed, for example.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/documents/{document}/revisions/{revision}",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document"),
        ("revision" = String, Path, description = "the hash of the revision, `sha256:…`")),
    responses((status = 200, body = RevisionView), (status = 404, body = Problem)))]
async fn revision(shared: Shared, Path((s, d, r)): Path<(String, String, String)>) -> Answer<RevisionView> {
    let (space, id) = ids(&s, &d)?;
    let hash = r.parse().map_err(|_| not_found("such revision"))?;
    let revision = shared.fetching(|w| w.revision(&space, &id, &hash))?;
    Ok(Json(RevisionView {
        document: revision.document.to_string(),
        title: revision.title,
        kind: revision.kind,
        fields: revision
            .fields
            .iter()
            .map(|(key, value)| RevisionField { key: key.clone(), value: value.into() })
            .collect(),
        files: revision
            .versions
            .iter()
            .map(|o| RevisionFile {
                name: o.name.clone(),
                media_type: o.media_type.clone(),
                size: o.size,
                sha256: o.hash.to_string(),
            })
            .collect(),
    }))
}

/// Purges a document from the bin, for good – on every device that synchronises. While changes about it are not shown yet
/// (`held_back`) it is `409`, until it is asked again with their `code` as `confirmed`.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/documents/{document}/purge",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document"),
        Confirmed),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 409, body = Problem)))]
async fn purge(
    shared: Shared,
    Path((s, d)): Path<(String, String)>,
    Query(confirmed): Query<Confirmed>,
) -> Result<StatusCode, ApiError> {
    let (space, id) = ids(&s, &d)?;
    match confirmed.confirmed {
        Some(code) => shared.lock().purge_confirmed(&space, &id, &code)?,
        None => shared.lock().purge(&space, &id)?,
    }
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

// Guest links

fn links_of(shared: &Shared, space: &SpaceId, target: &Target) -> Answer<Vec<LinkApiView>> {
    let rules = shared.rules(space)?;
    let workspace = shared.lock();
    let links = workspace.links(space, target)?;
    let in_bin = target_of(&workspace, space, target)?.1;
    Ok(Json(links.into_iter().map(|link| LinkApiView::of(shared, link, in_bin, &rules)).collect()))
}

/// The title of what a link shows, and whether it is in the bin.
fn target_of(workspace: &Workspace, space: &SpaceId, target: &Target) -> Result<(String, bool), ApiError> {
    Ok(match target {
        Target::Document(document) => {
            let document = workspace.document(space, document)?;
            (document.title.clone(), document.trashed)
        }
        Target::Folder(folder) => (workspace.folder(space, folder)?.name.clone(), false),
    })
}

/// Every guest link of a space, the newest first: those of the documents and folders whoever asks may see.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/links",
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Vec<SpaceLinkView>), (status = 404, body = Problem), (status = 503, body = Problem)))]
async fn space_links(shared: Shared, Path(s): Path<String>) -> Answer<Vec<SpaceLinkView>> {
    let space = space(&s)?;
    // Only for who is in the space.
    shared.lock().my_rights(&space)?;
    let rules = shared.rules(&space)?;
    let workspace = shared.lock();
    let view = |link: &aktujo_service::LinkView| {
        let (title, in_bin) = target_of(&workspace, &space, &link.target)?;
        let (document, folder) = match &link.target {
            Target::Document(document) => (Some(document.to_string()), None),
            Target::Folder(folder) => (None, Some(folder.to_string())),
        };
        Ok(SpaceLinkView { document, folder, title, link: LinkApiView::of(&shared, link, in_bin, &rules) })
    };
    Ok(Json(workspace.all_links(&space)?.into_iter().map(view).collect::<Result<_, ApiError>>()?))
}

fn make(shared: &Shared, space: &SpaceId, target: &Target, new: NewLink) -> Answer<LinkApiView> {
    let rules = shared.rules(space)?;
    let terms = LinkTerms {
        exactly_this: new.exactly_this,
        expires: new.expires.as_deref().filter(|e| !e.trim().is_empty()),
        password: new.password.as_deref(),
        download: new.download,
    };
    let mut workspace = shared.lock();
    let link = workspace.make_link(space, target, terms, &rules)?;
    let in_bin = target_of(&workspace, space, target)?.1;
    drop(workspace);
    shared.changed();
    Ok(Json(LinkApiView::of(shared, &link, in_bin, &rules)))
}

/// The guest links of a document.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/documents/{document}/links",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = Vec<LinkApiView>), (status = 404, body = Problem)))]
async fn document_links(shared: Shared, Path((s, d)): Path<(String, String)>) -> Answer<Vec<LinkApiView>> {
    let (space, id) = ids(&s, &d)?;
    links_of(&shared, &space, &Target::Document(id))
}

/// Makes a guest link to a document.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/documents/{document}/links", request_body = NewLink,
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = LinkApiView), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn make_document_link(
    shared: Shared,
    Path((s, d)): Path<(String, String)>,
    Json(new): Json<NewLink>,
) -> Answer<LinkApiView> {
    let (space, id) = ids(&s, &d)?;
    make(&shared, &space, &Target::Document(id), new)
}

/// The guest links of a folder.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/folders/{folder}/links",
    params(("space" = String, Path, description = "the space"), ("folder" = String, Path, description = "the folder")),
    responses((status = 200, body = Vec<LinkApiView>), (status = 404, body = Problem)))]
async fn folder_links(shared: Shared, Path((s, f)): Path<(String, String)>) -> Answer<Vec<LinkApiView>> {
    links_of(&shared, &space(&s)?, &Target::Folder(stream(&f, "such folder")?))
}

/// Makes a guest link to a folder.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/folders/{folder}/links", request_body = NewLink,
    params(("space" = String, Path, description = "the space"), ("folder" = String, Path, description = "the folder")),
    responses((status = 200, body = LinkApiView), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn make_folder_link(
    shared: Shared,
    Path((s, f)): Path<(String, String)>,
    Json(new): Json<NewLink>,
) -> Answer<LinkApiView> {
    make(&shared, &space(&s)?, &Target::Folder(stream(&f, "such folder")?), new)
}

/// What the administration allows guest links in a space now: for whoever makes one to know before.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/link-rules",
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = LinkRulesView), (status = 404, body = Problem), (status = 503, body = Problem)))]
async fn link_rules(shared: Shared, Path(s): Path<String>) -> Answer<LinkRulesView> {
    let space = space(&s)?;
    // Only for who is in the space.
    shared.lock().my_rights(&space)?;
    let links = *shared.rules(&space)?.links();
    Ok(Json(LinkRulesView {
        allowed: links.allowed,
        expiry_required: links.expiry_required,
        max_days: links.max_days,
        password_required: links.password_required,
        download: links.download,
    }))
}

/// Revokes a guest link.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/links/{link}",
    params(("space" = String, Path, description = "the space"), ("link" = String, Path, description = "the link")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn revoke_link(shared: Shared, Path((s, link)): Path<(String, String)>) -> Result<StatusCode, ApiError> {
    shared.lock().revoke_link(&space(&s)?, &link)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

// Roles, settings, names

/// The roles of a space and what this device's person may do.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/roles", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = RolesView), (status = 404, body = Problem)))]
async fn roles(shared: Shared, Path(s): Path<String>) -> Answer<RolesView> {
    let space = space(&s)?;
    let workspace = shared.lock();
    let roles = workspace.roles(&space)?.iter().map(role_view).collect::<Result<_, _>>()?;
    let mine = workspace.my_rights(&space)?.map(|rights| mirror(&rights)).transpose()?;
    Ok(Json(RolesView { roles, mine }))
}

/// Defines a role, or defines it anew.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/roles/{role}", request_body = RoleView,
    params(("space" = String, Path, description = "the space"), ("role" = String, Path, description = "the role")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn define_role(
    shared: Shared,
    Path((s, r)): Path<(String, String)>,
    Json(new): Json<RoleView>,
) -> Result<StatusCode, ApiError> {
    let mut role: Role = mirror(&new)?;
    role.id = r;
    shared.lock().define_role(&space(&s)?, role)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Removes a role; who had it is a user, or as their devices may.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/roles/{role}",
    params(("space" = String, Path, description = "the space"), ("role" = String, Path, description = "the role")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn remove_role(shared: Shared, Path((s, r)): Path<(String, String)>) -> Result<StatusCode, ApiError> {
    shared.lock().remove_role(&space(&s)?, &r)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Gives a person a role.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/members/{person}/role", request_body = RoleChoice,
    params(("space" = String, Path, description = "the space"), ("person" = String, Path, description = "the person")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn give_role(
    shared: Shared,
    Path((s, p)): Path<(String, String)>,
    Json(choice): Json<RoleChoice>,
) -> Result<StatusCode, ApiError> {
    shared.lock().give_role(&space(&s)?, &person(&p)?, &choice.role)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// The settings of a space.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/settings", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = SettingsView), (status = 404, body = Problem)))]
async fn settings(shared: Shared, Path(s): Path<String>) -> Answer<SettingsView> {
    Ok(Json(mirror(&shared.lock().settings(&space(&s)?)?)?))
}

/// Sets the settings of a space.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/settings", request_body = SettingsView,
    params(("space" = String, Path, description = "the space")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn set_settings(
    shared: Shared,
    Path(s): Path<String>,
    Json(new): Json<SettingsView>,
) -> Result<StatusCode, ApiError> {
    let settings: SpaceSettings = mirror(&new)?;
    shared.lock().set_settings(&space(&s)?, settings)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Gives the person of this device a name the others read – erasable later.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/name", request_body = PersonName,
    params(("space" = String, Path, description = "the space")),
    responses((status = 204), (status = 404, body = Problem), (status = 422, body = Problem)))]
pub(crate) async fn name_me(
    shared: Shared,
    Path(s): Path<String>,
    Json(new): Json<PersonName>,
) -> Result<StatusCode, ApiError> {
    shared.lock().name_me(&space(&s)?, &new.name)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Erases a person's name for good: their own, or – with `members` – anyone's.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/members/{person}/name",
    params(("space" = String, Path, description = "the space"), ("person" = String, Path, description = "the person")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
pub(crate) async fn erase_name(shared: Shared, Path((s, p)): Path<(String, String)>) -> Result<StatusCode, ApiError> {
    shared.lock().erase_name(&space(&s)?, &person(&p)?)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

// Groups

/// The groups of a space this device sees.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/groups", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Vec<GroupApiView>), (status = 404, body = Problem)))]
async fn groups(shared: Shared, Path(s): Path<String>) -> Answer<Vec<GroupApiView>> {
    Ok(Json(shared.lock().groups(&space(&s)?)?.into_iter().map(group_view).collect()))
}

/// Makes a group.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/groups", request_body = NewGroup,
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = GroupApiView), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn make_group(shared: Shared, Path(s): Path<String>, Json(new): Json<NewGroup>) -> Answer<GroupApiView> {
    let space = space(&s)?;
    let persons = new.persons.iter().map(|p| person(p)).collect::<Result<Vec<_>, _>>()?;
    let mut workspace = shared.lock();
    let id = workspace.make_group(&space, &new.name, &persons, new.listed)?;
    shared.changed();
    Ok(Json(group_view(workspace.group(&space, &id)?)))
}

/// Renames a group, or lists it or not.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/groups/{group}", request_body = GroupChange,
    params(("space" = String, Path, description = "the space"), ("group" = String, Path, description = "the group")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn change_group(
    shared: Shared,
    Path((s, g)): Path<(String, String)>,
    Json(change_to): Json<GroupChange>,
) -> Result<StatusCode, ApiError> {
    let (space, group) = (space(&s)?, stream(&g, "such group")?);
    let mut workspace = shared.lock();
    if let Some(name) = &change_to.name {
        workspace.rename_group(&space, &group, name)?;
    }
    if let Some(listed) = change_to.listed {
        workspace.list_group(&space, &group, listed)?;
    }
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Removes a group; what was shown to it is no longer shown to its persons.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/groups/{group}",
    params(("space" = String, Path, description = "the space"), ("group" = String, Path, description = "the group")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn remove_group(shared: Shared, Path((s, g)): Path<(String, String)>) -> Result<StatusCode, ApiError> {
    shared.lock().remove_group(&space(&s)?, &stream(&g, "such group")?)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Adds a person to a group.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/groups/{group}/persons", request_body = PersonChoice,
    params(("space" = String, Path, description = "the space"), ("group" = String, Path, description = "the group")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn add_to_group(
    shared: Shared,
    Path((s, g)): Path<(String, String)>,
    Json(choice): Json<PersonChoice>,
) -> Result<StatusCode, ApiError> {
    shared.lock().add_to_group(&space(&s)?, &stream(&g, "such group")?, &person(&choice.person)?)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Takes a person out of a group.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/groups/{group}/persons/{person}",
    params(("space" = String, Path, description = "the space"), ("group" = String, Path, description = "the group"),
        ("person" = String, Path, description = "the person")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn remove_from_group(
    shared: Shared,
    Path((s, g, p)): Path<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    shared.lock().remove_from_group(&space(&s)?, &stream(&g, "such group")?, &person(&p)?)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

// Rules

/// The lock rules of a space.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/lock-rules", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Vec<LockRuleView>), (status = 404, body = Problem)))]
async fn lock_rules(shared: Shared, Path(s): Path<String>) -> Answer<Vec<LockRuleView>> {
    let rules = shared.lock().lock_rules(&space(&s)?)?;
    Ok(Json(rules.iter().map(mirror).collect::<Result<_, _>>()?))
}

/// Defines a lock rule, or defines it anew.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/lock-rules/{rule}", request_body = LockRuleView,
    params(("space" = String, Path, description = "the space"), ("rule" = String, Path, description = "the rule")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn define_lock_rule(
    shared: Shared,
    Path((s, r)): Path<(String, String)>,
    Json(new): Json<LockRuleView>,
) -> Result<StatusCode, ApiError> {
    let mut rule: LockRule = mirror(&new)?;
    rule.id = r;
    shared.lock().define_lock_rule(&space(&s)?, rule)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Removes a lock rule; the locks it wrote stay.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/lock-rules/{rule}",
    params(("space" = String, Path, description = "the space"), ("rule" = String, Path, description = "the rule")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn remove_lock_rule(shared: Shared, Path((s, r)): Path<(String, String)>) -> Result<StatusCode, ApiError> {
    shared.lock().remove_lock_rule(&space(&s)?, &r)?;
    shared.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// What is due today under the rules of a space.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/due", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Vec<DueView>), (status = 404, body = Problem)))]
async fn due(shared: Shared, Path(s): Path<String>) -> Answer<Vec<DueView>> {
    let due = shared.lock().due(&space(&s)?)?;
    Ok(Json(
        due.into_iter()
            .map(|due| match due {
                Due::Lock { document, rule } => DueView {
                    document: document.to_string(),
                    what: "lock".into(),
                    rule: Some(rule),
                    folder: None,
                    reason: None,
                },
                Due::Bin { document, folder, reason } => DueView {
                    document: document.to_string(),
                    what: "bin".into(),
                    rule: None,
                    folder: Some(folder.to_string()),
                    reason: Some(reason),
                },
            })
            .collect(),
    ))
}

/// Writes what is due and this device may write.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/due", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = AppliedView), (status = 404, body = Problem)))]
async fn apply_rules(shared: Shared, Path(s): Path<String>) -> Answer<AppliedView> {
    let applied = shared.lock().apply_rules(&space(&s)?)?;
    shared.changed();
    let ids = |list: Vec<DocumentId>| list.into_iter().map(|d| d.to_string()).collect();
    Ok(Json(AppliedView { locked: ids(applied.locked), binned: ids(applied.binned) }))
}

/// What was written but refused – by a lock or for want of a right – for people to look at.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/conflicts", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Vec<String>), (status = 404, body = Problem)))]
async fn conflicts(shared: Shared, Path(s): Path<String>) -> Answer<Vec<String>> {
    Ok(Json(shared.lock().conflicts(&space(&s)?)?))
}

/// These routes, added to the API's.
pub(crate) fn routes(api: Router) -> Router {
    let document = "/spaces/{space}/documents/{document}";
    let folder = "/spaces/{space}/folders/{folder}";
    api.route("/spaces/{space}/folders", get(folders).post(make_folder))
        .route(folder, put(change_folder).delete(remove_folder))
        .route(&format!("{folder}/settings"), put(set_folder_settings))
        .route(&format!("{folder}/folders"), post(place_folder))
        .route(&format!("{folder}/folders/{{inner}}"), delete(unplace_folder))
        .route(&format!("{folder}/links"), get(folder_links).post(make_folder_link))
        .route(&format!("{document}/folders"), post(file_document))
        .route(&format!("{document}/folders/{{folder}}"), delete(unfile_document))
        .route(&format!("{document}/owner"), put(set_owner))
        .route(&format!("{document}/audience"), put(set_audience))
        .route("/spaces/{space}/changes", post(change_documents))
        .route(&format!("{document}/locks"), post(lock))
        .route(&format!("{document}/locks/{{lock}}"), delete(unlock))
        .route(&format!("{document}/revisions/{{revision}}"), get(revision))
        .route(&format!("{document}/purge"), post(purge))
        .route(&format!("{document}/links"), get(document_links).post(make_document_link))
        .route("/spaces/{space}/links/{link}", delete(revoke_link))
        .route("/spaces/{space}/link-rules", get(link_rules))
        .route("/spaces/{space}/links", get(space_links))
        .route("/spaces/{space}/roles", get(roles))
        .route("/spaces/{space}/roles/{role}", put(define_role).delete(remove_role))
        .route("/spaces/{space}/members/{person}/role", put(give_role))
        .route("/spaces/{space}/settings", get(settings).put(set_settings))
        .route("/spaces/{space}/groups", get(groups).post(make_group))
        .route("/spaces/{space}/groups/{group}", put(change_group).delete(remove_group))
        .route("/spaces/{space}/groups/{group}/persons", post(add_to_group))
        .route("/spaces/{space}/groups/{group}/persons/{person}", delete(remove_from_group))
        .route("/spaces/{space}/lock-rules", get(lock_rules))
        .route("/spaces/{space}/lock-rules/{rule}", put(define_lock_rule).delete(remove_lock_rule))
        .route("/spaces/{space}/due", get(due).post(apply_rules))
        .route("/spaces/{space}/conflicts", get(conflicts))
}
