// SPDX-License-Identifier: AGPL-3.0-or-later
//! The open API of aktujo: HTTP and JSON under `/api/v1`, described in OpenAPI (`api/openapi.json`); the program
//! serves the web app (`aktujo-web`) around it. Like every interface, it works through the workspace of `aktujo-service`
//! only.
//!
//! It listens on the device itself and answers only requests addressed to it there: the `Host` must be `localhost`,
//! `127.0.0.1` or `[::1]` (against pages that rebind their name to this device), and a request that changes
//! something must not come from another site (`Origin`, `Sec-Fetch-Site`).
//!
//! A server for many people (`aktujo-server`, `docs/rfc/0011-servers-and-accounts.md`) takes the part that is not
//! about a device ([`server_routes`]), finds out who asks and puts it before each request ([`Shared::of`]).

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, Request},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use kernoid_codec::{base64::hex, percent};
use kernoid_runtime::serve::{listener, shutdown_signal};
use serde::Deserialize;
use utoipa::OpenApi;

use aktujo_service::{
    Acting, AppError, DocumentId, NewFile, Persons, ReadState, Reader, Refused, SpaceId, SpaceRules, Syncer, Watcher,
    Worker, Workspace,
};

mod access;
mod guests;
#[cfg(feature = "scan")]
mod improving;
mod ranges;
mod views;

pub use access::*;
pub use guests::{
    Guests, LinkRules, OtherFiles, WRONG_PER_ADDRESS, WRONG_PER_LINK, WRONG_WITHIN, WrongPasswords, guest_pages,
    guest_routes, guest_routes_with, serve_guests,
};
pub use views::*;

use ranges::Wanted;

/// The largest file taken in one request.
pub const UPLOAD_MAX: usize = 256 * 1024 * 1024;

/// The most changes made in one request: nobody else gets at the workspace meanwhile, and each is an event brought to
/// the relay on its own.
pub const CHANGES_MAX: usize = 200;

/// The description of the API in OpenAPI.
#[derive(Debug, OpenApi)]
#[openapi(
    info(
        title = "aktujo",
        description = "The open API of aktujo: your documents, kept safe – end to end.",
        // The description's own, not the crate's: every client may generate code from it.
        license(name = "MIT", identifier = "MIT")
    ),
    paths(
        status,
        spaces,
        rename_space,
        kinds,
        add_kind,
        define_kind,
        remove_kind,
        import_kinds,
        sources,
        catalog,
        plan_template,
        take_template,
        export_space,
        search,
        add_document,
        document,
        original,
        text,
        add_version,
        set_title,
        set_kind,
        set_field,
        clear_field,
        trash,
        restore,
        read_again,
        members
    ),
    components(schemas(Problem))
)]
pub struct ApiDoc;

/// What is about a device: only where a person has the program for themselves, not at a server.
#[derive(Debug, OpenApi)]
#[openapi(paths(
    found_space,
    add_source,
    switch_source,
    remove_source,
    import_space,
    watches,
    add_watch,
    switch_watch,
    remove_watch,
    set_device_name,
    start_sync,
    sync,
    invite,
    join,
    recover,
    remove_member,
    access::name_me,
    access::erase_name
))]
struct DeviceDoc;

/// The description of the API in OpenAPI, as pretty JSON – what `api/openapi.json` holds.
pub fn openapi() -> String {
    description().to_pretty_json().expect("the description in JSON")
}

/// The description of the API of this build: improving only where it is built in.
fn description() -> utoipa::openapi::OpenApi {
    let mut description = server_description();
    description.merge(DeviceDoc::openapi());
    description
}

/// The description of what [`server_routes`] answer.
pub fn server_description() -> utoipa::openapi::OpenApi {
    #[allow(unused_mut)]
    let mut description = ApiDoc::openapi();
    description.merge(access::AccessDoc::openapi());
    #[cfg(feature = "scan")]
    description.merge(improving::ScanDoc::openapi());
    description
}

/// An answer that went wrong: a status and what to say.
#[derive(Debug)]
pub struct ApiError(StatusCode, Box<Problem>);

impl ApiError {
    /// With what to say to whoever asked.
    pub fn new(status: StatusCode, problem: impl Into<String>) -> Self {
        ApiError(status, Box::new(Problem { error: problem.into(), ..Problem::default() }))
    }
}

impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        let status = match &error {
            AppError::Invalid(_)
            | AppError::Value(_)
            | AppError::Kind(_)
            | AppError::Watch(_)
            | AppError::Scan(_)
            | AppError::Access(_)
            | AppError::Import(_)
            | AppError::Search(_) => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::NotFound(_) => StatusCode::NOT_FOUND,
            AppError::NotAllowed(_) | AppError::LinkRefused(_) => StatusCode::FORBIDDEN,
            AppError::HeldBack(_) => StatusCode::CONFLICT,
            AppError::Sync(_) | AppError::Catalog(_) => StatusCode::BAD_GATEWAY,
            AppError::Busy(_) => StatusCode::SERVICE_UNAVAILABLE,
            AppError::Database(_)
            | AppError::Originals(_)
            | AppError::Keys(_)
            | AppError::Folder(_)
            | AppError::Reading(_)
            | AppError::KeyMissing(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let mut answer = ApiError::new(status, error.to_string());
        match error {
            AppError::HeldBack(held) => answer.1.held_back = Some((*held).into()),
            AppError::LinkRefused(refused) => {
                answer.1.policy = refused.policy().map(str::to_owned);
                answer.1.origin = refused.origin.map(|level| level.as_str().to_owned());
            }
            _ => {}
        }
        answer
    }
}

impl From<Refused> for ApiError {
    fn from(refused: Refused) -> Self {
        let said = refused.to_string();
        ApiError::new(ApiError::from(refused.error).0, said)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(*self.1)).into_response()
    }
}

fn not_found(what: &str) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, format!("no {what}"))
}

/// What runs in the background beside the API.
#[derive(Debug, Clone, Default)]
pub struct Background {
    /// Reading, woken when files are added.
    pub worker: Option<Arc<Worker>>,
    /// Synchronising, woken after every change.
    pub syncer: Option<Arc<Syncer>>,
    /// Looking at the watched folders, woken when one is added or switched on.
    pub watcher: Option<Arc<Watcher>>,
    /// Whether the reader uses OCR.
    pub ocr: bool,
}

impl Background {
    /// Ends all of it, and waits until it has.
    pub fn stop(&self) {
        self.watcher.iter().for_each(|watcher| watcher.stop());
        self.syncer.iter().for_each(|syncer| syncer.stop());
        self.worker.iter().for_each(|worker| worker.stop());
    }
}

/// What a request works with, and for whom: an extension of each request.
#[derive(Clone)]
pub struct Shared {
    workspace: Arc<Mutex<Workspace>>,
    background: Background,
    /// For titles offered from what was read: only its recogniser is asked.
    titles: Arc<Reader>,
    /// Who asks a server, and which person that is in each space; none: the person of this device.
    asker: Option<(AccountView, Persons)>,
    /// Whether who asks may found spaces.
    may_found: bool,
    /// The path before those of guest links.
    links: Arc<str>,
    /// What an administration allows them; none: nobody administers.
    rules: Option<Arc<dyn LinkRules>>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").field("asker", &self.asker).finish_non_exhaustive()
    }
}

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Shared {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, _: &S) -> Result<Self, Self::Rejection> {
        // Without it, nobody said who asks: nothing is answered.
        let shared = parts.extensions.get::<Shared>().cloned();
        shared.ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "it is not known who asks"))
    }
}

impl Shared {
    /// A workspace, answering for the person of its device.
    pub fn new(workspace: Arc<Mutex<Workspace>>, background: Background) -> Self {
        let titles = Arc::new(Reader::text_layer());
        Shared { workspace, background, titles, asker: None, may_found: true, links: "".into(), rules: None }
    }

    /// The same, offering titles by what `reader` recognises.
    pub fn with_titles(self, reader: Arc<Reader>) -> Self {
        Shared { titles: reader, ..self }
    }

    /// The same, with the pages of guest links ([`guest_pages`]) below `path`.
    pub fn with_links_below(self, path: &str) -> Self {
        Shared { links: path.into(), ..self }
    }

    /// The same, with the rules of an administration for guest links.
    pub fn with_rules(self, rules: Arc<dyn LinkRules>) -> Self {
        Shared { rules: Some(rules), ..self }
    }

    /// The rules for guest links in a space, as they are now: asked without the workspace, which others need meanwhile.
    fn rules(&self, space: &SpaceId) -> Result<SpaceRules, ApiError> {
        guests::rules_at(self.rules.as_deref(), space)
            .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "the rules for links cannot be read now"))
    }

    /// The same, answering for an account, which is `persons` in the spaces it is in; other spaces are not there for
    /// it.
    pub fn of(&self, account: AccountView, persons: Persons) -> Self {
        Shared { asker: Some((account, persons)), ..self.clone() }
    }

    /// The same, saying in the status whether who asks may found spaces. Refusing it is for whoever has the route: it is
    /// not among the [`server_routes`].
    pub fn founding(self, may_found: bool) -> Self {
        Shared { may_found, ..self }
    }

    /// Whether who asks may found spaces: at a device always.
    pub fn may_found(&self) -> bool {
        self.may_found
    }

    /// The workspace, answering for who asks – also after a thread panicked while holding it: every command leaves it
    /// whole or not at all.
    fn lock(&self) -> Acting<MutexGuard<'_, Workspace>> {
        let workspace = self.workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        Acting::new(workspace, self.asker.as_ref().map(|(_, persons)| persons.clone()))
    }

    /// Does `look`, which reads originals: nobody holds the workspace while they come from the relay of a server
    /// ([`aktujo_service::fetching`]).
    fn fetching<T, E>(&self, look: impl Fn(&Workspace) -> Result<T, E>) -> Result<T, E> {
        aktujo_service::fetching(|| self.lock(), look)
    }

    /// Reads what was added.
    fn wake(&self) {
        if let Some(worker) = &self.background.worker {
            worker.wake();
        }
        self.written();
    }

    /// Looks at the watched folders now.
    fn look(&self) {
        if let Some(watcher) = &self.background.watcher {
            watcher.wake();
        }
    }

    /// After a change to documents or their kinds: brings to the relay what did not get there with it.
    fn written(&self) {
        if let Some(syncer) = &self.background.syncer {
            syncer.written();
        }
    }

    /// After a change to who is there and what they may: synchronises all.
    fn changed(&self) {
        if let Some(syncer) = &self.background.syncer {
            syncer.wake();
        }
    }

    /// Runs a command that talks to a relay, off the threads that serve requests.
    async fn blocking<T: Send + 'static>(
        &self,
        command: impl FnOnce(&mut Workspace) -> Result<T, AppError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let shared = self.clone();
        let answer = tokio::task::spawn_blocking(move || command(&mut shared.lock())).await;
        let answer = answer.map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
        if let Some(worker) = &self.background.worker {
            worker.wake();
        }
        Ok(answer)
    }
}

type Answer<T> = Result<Json<T>, ApiError>;

/// The language the caller reads, from the first tag of `Accept-Language` (`de-DE` → `de`); `en` without one. A
/// suggested title takes the name of the kind in it, if the kind has one.
struct Language(String);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Language {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, _: &S) -> Result<Self, Self::Rejection> {
        let first = parts
            .headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split([',', ';', '-', '_']).next())
            .map(|tag| tag.trim().to_ascii_lowercase())
            .filter(|tag| (2..=3).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_lowercase()));
        Ok(Language(first.unwrap_or_else(|| "en".into())))
    }
}

/// The identity of a space, as a path names it.
pub fn space(id: &str) -> Result<SpaceId, ApiError> {
    id.parse().map_err(|_| not_found("such space"))
}

fn ids(space_id: &str, document: &str) -> Result<(SpaceId, DocumentId), ApiError> {
    Ok((space(space_id)?, document.parse().map_err(|_| not_found("such document"))?))
}

fn document_view(shared: &Shared, language: &str, space: &SpaceId, id: &DocumentId) -> Answer<DocumentView> {
    shared.fetching(|workspace| view_of(workspace, shared, language, space, id))
}

fn view_of(
    workspace: &Workspace,
    shared: &Shared,
    language: &str,
    space: &SpaceId,
    id: &DocumentId,
) -> Answer<DocumentView> {
    let document = workspace.document(space, id)?;
    let reading = workspace.read_state(space, id)?;
    let title = workspace.suggested_title(space, id, &shared.titles, language)?;
    let folders = workspace
        .folders_of(space, id)?
        .into_iter()
        .map(|f| FolderRef { id: f.id.to_string(), name: f.name.clone() })
        .collect();
    let mut view = DocumentView::of(space.as_str(), document, reading, title, folders);
    view.held_back = workspace.document_held_back(space, id)?.map(HeldBackView::from);
    view.audience = serde_json::to_value(&document.audience)
        .ok()
        .and_then(|json| serde_json::from_value(json).ok())
        .unwrap_or_default();
    Ok(Json(view))
}

/// What this program is and can do.
#[utoipa::path(get, path = "/api/v1/status", responses((status = 200, body = StatusView)))]
async fn status(shared: Shared) -> Json<StatusView> {
    let (device, device_name) = {
        let workspace = shared.lock();
        (workspace.device().to_owned(), workspace.device_name().ok().flatten())
    };
    Json(StatusView {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        device,
        ocr: shared.background.ocr,
        improve: cfg!(feature = "scan"),
        // What stopped it at a server is for who runs it.
        reading_problem: match shared.asker {
            Some(_) => None,
            None => shared.background.worker.as_ref().and_then(|w| w.problem()),
        },
        device_name,
        may_found: shared.may_found,
        account: shared.asker.map(|(account, _)| account),
    })
}

/// Every space on this device.
#[utoipa::path(get, path = "/api/v1/spaces", responses((status = 200, body = Vec<SpaceView>)))]
async fn spaces(shared: Shared) -> Answer<Vec<SpaceView>> {
    Ok(Json(shared.lock().spaces()?.into_iter().map(SpaceView::from).collect()))
}

/// Founds a space.
#[utoipa::path(post, path = "/api/v1/spaces", request_body = SpaceName,
    responses((status = 201, body = SpaceView), (status = 422, body = Problem)))]
async fn found_space(shared: Shared, Json(new): Json<SpaceName>) -> Result<(StatusCode, Json<SpaceView>), ApiError> {
    let mut workspace = shared.lock();
    let id = workspace.found_space(&new.name)?;
    let space = workspace.spaces()?.into_iter().find(|s| s.id == id).ok_or_else(|| not_found("such space"))?;
    Ok((StatusCode::CREATED, Json(space.into())))
}

/// Gives a space a new name.
#[utoipa::path(put, path = "/api/v1/spaces/{space}", request_body = SpaceName,
    params(("space" = String, Path, description = "the space")),
    responses((status = 204), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn rename_space(
    shared: Shared,
    Path(id): Path<String>,
    Json(new): Json<SpaceName>,
) -> Result<StatusCode, ApiError> {
    shared.lock().rename_space(&space(&id)?, &new.name)?;
    shared.written();
    Ok(StatusCode::NO_CONTENT)
}

/// The kinds of documents a space has – none until someone defines or imports them.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/kinds", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Vec<KindView>), (status = 404, body = Problem)))]
async fn kinds(shared: Shared, Path(s): Path<String>) -> Answer<Vec<KindView>> {
    let kinds = shared.lock().kinds(&space(&s)?)?;
    Ok(Json(kinds.into_iter().map(KindView::from).collect()))
}

/// Adds a kind with a name; its identity is made from the name.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/kinds", request_body = NewKind,
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = KindView), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn add_kind(shared: Shared, Path(s): Path<String>, Json(new): Json<NewKind>) -> Answer<KindView> {
    let space = space(&s)?;
    let mut workspace = shared.lock();
    let id = workspace.add_kind(&space, &new.name)?;
    shared.written();
    Ok(Json(workspace.kind(&space, &id)?.clone().into()))
}

/// Defines a kind anew – its name, fields and rules; the whole definition replaces the one before.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/kinds/{kind}", request_body = KindView,
    params(("space" = String, Path, description = "the space"), ("kind" = String, Path, description = "the kind")),
    responses((status = 200, body = KindView), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn define_kind(
    shared: Shared,
    Path((s, k)): Path<(String, String)>,
    Json(kind): Json<KindView>,
) -> Answer<KindView> {
    let space = space(&s)?;
    if kind.id != k {
        return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "the identity of a kind does not change"));
    }
    let mut workspace = shared.lock();
    workspace.kind(&space, &k)?;
    workspace.define_kind(&space, kind.into())?;
    shared.written();
    Ok(Json(workspace.kind(&space, &k)?.clone().into()))
}

/// Removes a kind. Documents keep it as their kind.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/kinds/{kind}",
    params(("space" = String, Path, description = "the space"), ("kind" = String, Path, description = "the kind")),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn remove_kind(shared: Shared, Path((s, k)): Path<(String, String)>) -> Result<StatusCode, ApiError> {
    shared.lock().remove_kind(&space(&s)?, &k)?;
    shared.written();
    Ok(StatusCode::NO_CONTENT)
}

/// Takes over a file of kinds, as it is: a template of a catalog, the kinds exported from another space, or a list of
/// kinds. Kinds new to the space are added; one a person changed is merged, if the space knows the template it came
/// from; any other of the same identity is replaced. A template remembers its SHA-256, so that it is found in a
/// catalog later.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/kind-import", request_body = KindImport,
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Imported), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn import_kinds(shared: Shared, Path(s): Path<String>, bytes: Bytes) -> Answer<Imported> {
    let changed = shared.lock().import_file(&space(&s)?, &bytes)?;
    shared.written();
    Ok(Json(Imported { changed }))
}

/// The name an imported space gets, if not the exported one's.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
struct ImportName {
    /// The name of the new space; by default the exported one's.
    name: Option<String>,
}

/// Reads an export of aktujo – a ZIP as `GET /spaces/{space}/export` writes it – back in, as a new space: the kinds,
/// the documents with their versions, titles, confirmed kinds and fields, folders and the bin. The history starts
/// anew; the text is read again. No limit of size: the ZIP is written to a file first.
#[utoipa::path(post, path = "/api/v1/space-import", params(ImportName),
    request_body(content = Vec<u8>, content_type = "application/zip"),
    responses((status = 201, body = SpaceImported), (status = 422, body = Problem)))]
async fn import_space(
    shared: Shared,
    Query(name): Query<ImportName>,
    body: axum::body::Body,
) -> Result<(StatusCode, Json<SpaceImported>), ApiError> {
    use futures_util::StreamExt;
    let random: [u8; 8] = kernoid_core::random();
    let path = std::env::temp_dir().join(format!("aktujo-import-{}.zip", hex::encode(random)));
    let received = async {
        let mut file = tokio::fs::File::create(&path).await?;
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            tokio::io::AsyncWriteExt::write_all(&mut file, &chunk.map_err(std::io::Error::other)?).await?;
        }
        tokio::io::AsyncWriteExt::flush(&mut file).await
    }
    .await;
    if let Err(error) = received {
        let _ = std::fs::remove_file(&path);
        return Err(AppError::from(error).into());
    }
    let workspace = shared.workspace.clone();
    let target = path.clone();
    let imported = tokio::task::spawn_blocking(move || -> Result<aktujo_service::Imported, AppError> {
        let file = std::fs::File::open(&target)?;
        let mut files =
            aktujo_service::ZipFiles::open(std::io::BufReader::new(file)).map_err(aktujo_service::import_error)?;
        aktujo_service::import(&workspace, &mut files, name.name.as_deref())
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
    let _ = std::fs::remove_file(&path);
    let imported = imported??;
    shared.wake();
    Ok((StatusCode::CREATED, Json(imported.into())))
}

/// The sources of templates on this device: the official catalog first.
#[utoipa::path(get, path = "/api/v1/sources", responses((status = 200, body = Vec<SourceView>)))]
async fn sources(shared: Shared) -> Answer<Vec<SourceView>> {
    Ok(Json(shared.lock().sources()?.into_iter().map(SourceView::from).collect()))
}

/// Adds a source, switched on.
#[utoipa::path(post, path = "/api/v1/sources", request_body = NewSource,
    responses((status = 200, body = Vec<SourceView>), (status = 422, body = Problem)))]
async fn add_source(shared: Shared, Json(new): Json<NewSource>) -> Answer<Vec<SourceView>> {
    let mut workspace = shared.lock();
    workspace.add_source(&new.url)?;
    Ok(Json(workspace.sources()?.into_iter().map(SourceView::from).collect()))
}

/// Switches a source on or off – the official catalog too.
#[utoipa::path(put, path = "/api/v1/sources", request_body = SourceSwitch,
    responses((status = 200, body = Vec<SourceView>), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn switch_source(shared: Shared, Json(switch): Json<SourceSwitch>) -> Answer<Vec<SourceView>> {
    let mut workspace = shared.lock();
    workspace.set_source(&switch.url, switch.on)?;
    Ok(Json(workspace.sources()?.into_iter().map(SourceView::from).collect()))
}

/// Removes a source; the official catalog can only be switched off.
#[utoipa::path(delete, path = "/api/v1/sources", params(SourceQuery),
    responses((status = 200, body = Vec<SourceView>), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn remove_source(shared: Shared, Query(query): Query<SourceQuery>) -> Answer<Vec<SourceView>> {
    let mut workspace = shared.lock();
    workspace.remove_source(&query.url)?;
    Ok(Json(workspace.sources()?.into_iter().map(SourceView::from).collect()))
}

fn blocking_failed(error: tokio::task::JoinError) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

/// The templates of the sources that are on, read now, with how each stands in the space: new, taken over, or with
/// an update. A source that cannot be read is named with why.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/catalog", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = CatalogView), (status = 404, body = Problem)))]
async fn catalog(shared: Shared, Path(s): Path<String>) -> Answer<CatalogView> {
    let space = space(&s)?;
    let sources: Vec<aktujo_service::Source> = {
        let workspace = shared.lock();
        workspace.kinds(&space)?;
        workspace.sources()?.into_iter().filter(|s| s.on).collect()
    };
    // Read without the workspace: a slow source holds nothing.
    let fetched = tokio::task::spawn_blocking(move || {
        sources.into_iter().map(|s| (aktujo_service::fetch_catalog(&s.url), s)).collect::<Vec<_>>()
    })
    .await
    .map_err(blocking_failed)?;
    let workspace = shared.lock();
    let mut view = CatalogView { sources: vec![], templates: vec![] };
    for (result, source) in fetched {
        match result {
            Err(error) => view.sources.push(ReadSource {
                url: source.url,
                name: None,
                description: None,
                error: Some(error.to_string()),
            }),
            Ok(catalog) => {
                for entry in catalog.templates {
                    let standing = match workspace.standing(&space, &source.url, &entry)? {
                        aktujo_service::Standing::New => StandingView::New,
                        aktujo_service::Standing::Taken => StandingView::Taken,
                        aktujo_service::Standing::Update => StandingView::Update,
                    };
                    view.templates.push(TemplateListing {
                        source: source.url.clone(),
                        official: source.is_default() && entry.author == aktujo_service::OFFICIAL_AUTHOR,
                        kinds: entry
                            .kinds
                            .into_iter()
                            .map(|k| ListedKindView { id: k.id, name: k.name, names: k.names })
                            .collect(),
                        id: entry.id,
                        author: entry.author,
                        license: entry.license,
                        name: entry.name,
                        names: entry.names,
                        description: entry.description,
                        descriptions: entry.descriptions,
                        tags: entry.tags,
                        standing,
                    });
                }
                view.sources.push(ReadSource {
                    url: source.url,
                    name: Some(catalog.source.name),
                    description: Some(catalog.source.description),
                    error: None,
                });
            }
        }
    }
    Ok(Json(view))
}

/// A template of a source that is on, read now and checked.
async fn fetched(shared: &Shared, source: &str, id: &str) -> Result<aktujo_service::Template, ApiError> {
    let url = aktujo_service::source_url(source)?;
    if !shared.lock().sources()?.iter().any(|s| s.url == url && s.on) {
        return Err(not_found("such source switched on"));
    }
    let id = id.to_owned();
    let template = tokio::task::spawn_blocking(move || {
        let catalog = aktujo_service::fetch_catalog(&url)?;
        let entry = catalog
            .templates
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| AppError::NotFound(format!("no template {id} in {url}")))?;
        aktujo_service::fetch_template(&url, entry)
    })
    .await
    .map_err(blocking_failed)??;
    Ok(template)
}

fn origin(choice: &TemplateChoice) -> Result<aktujo_service::TemplateOrigin, ApiError> {
    Ok(aktujo_service::TemplateOrigin {
        source: Some(aktujo_service::source_url(&choice.source)?),
        id: Some(choice.template.clone()),
    })
}

/// What taking a template over would do in the space, kind by kind – new, the same, replaced, merged with a person's
/// changes (and where both changed an item), or gone from the template. Nothing is written.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/catalog/plan", request_body = TemplateChoice,
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = PlanView), (status = 404, body = Problem), (status = 502, body = Problem)))]
async fn plan_template(shared: Shared, Path(s): Path<String>, Json(choice): Json<TemplateChoice>) -> Answer<PlanView> {
    let space = space(&s)?;
    let template = fetched(&shared, &choice.source, &choice.template).await?;
    let plan = shared.lock().plan(&space, origin(&choice)?, &template)?;
    Ok(Json(PlanView {
        source: choice.source,
        template: choice.template,
        kinds: plan.kinds.into_iter().map(PlannedView::from).collect(),
    }))
}

/// Takes a template over as chosen, kind by kind – the first time or as an update. The template is read again and
/// planned anew, so what is taken is what the source has now.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/catalog/take", request_body = TemplateChoice,
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Imported), (status = 403, body = Problem), (status = 404, body = Problem), (status = 502, body = Problem)))]
async fn take_template(shared: Shared, Path(s): Path<String>, Json(choice): Json<TemplateChoice>) -> Answer<Imported> {
    let space = space(&s)?;
    let template = fetched(&shared, &choice.source, &choice.template).await?;
    let choices = choice.choices.iter().map(|(id, c)| (id.clone(), (*c).into())).collect();
    let changed = {
        let mut workspace = shared.lock();
        let plan = workspace.plan(&space, origin(&choice)?, &template)?;
        workspace.apply(&space, &plan, &choices)?
    };
    shared.written();
    Ok(Json(Imported { changed }))
}

fn watch_views(workspace: &Workspace) -> Result<Vec<WatchView>, ApiError> {
    Ok(workspace
        .watches()?
        .into_iter()
        .map(|watch| {
            let watched = workspace.watched(&watch.space, &watch.folder).cloned();
            WatchView::of(watch, watched)
        })
        .collect())
}

/// The watched folders of this device: whose new files go into which space, and how the last look went.
#[utoipa::path(get, path = "/api/v1/watches", responses((status = 200, body = Vec<WatchView>)))]
async fn watches(shared: Shared) -> Answer<Vec<WatchView>> {
    Ok(Json(watch_views(&shared.lock())?))
}

/// Watches a folder of this device for a space: its new files are taken in on their own.
#[utoipa::path(post, path = "/api/v1/watches", request_body = NewWatch,
    responses((status = 200, body = Vec<WatchView>), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn add_watch(shared: Shared, Json(new): Json<NewWatch>) -> Answer<Vec<WatchView>> {
    let views = {
        let mut workspace = shared.lock();
        let folder = std::path::Path::new(new.folder.trim());
        workspace.add_watch(&space(&new.space)?, folder, new.after.into(), new.subfolders)?;
        watch_views(&workspace)?
    };
    shared.look();
    Ok(Json(views))
}

/// Switches a watched folder on or off, and sets what happens to a file once it was taken and whether its
/// subfolders are looked at.
#[utoipa::path(put, path = "/api/v1/watches", request_body = WatchSwitch,
    responses((status = 200, body = Vec<WatchView>), (status = 404, body = Problem)))]
async fn switch_watch(shared: Shared, Json(switch): Json<WatchSwitch>) -> Answer<Vec<WatchView>> {
    let views = {
        let mut workspace = shared.lock();
        let folder = std::path::Path::new(&switch.folder);
        workspace.set_watch(&space(&switch.space)?, folder, switch.on, switch.after.into(), switch.subfolders)?;
        watch_views(&workspace)?
    };
    shared.look();
    Ok(Json(views))
}

/// Stops watching a folder; its files and what was taken from it stay.
#[utoipa::path(delete, path = "/api/v1/watches", params(WatchQuery),
    responses((status = 200, body = Vec<WatchView>), (status = 404, body = Problem)))]
async fn remove_watch(shared: Shared, Query(query): Query<WatchQuery>) -> Answer<Vec<WatchView>> {
    let mut workspace = shared.lock();
    workspace.remove_watch(&space(&query.space)?, std::path::Path::new(&query.folder))?;
    Ok(Json(watch_views(&workspace)?))
}

/// Finds documents: with words, the best hits first; without, the newest first.
#[utoipa::path(post, path = "/api/v1/search", request_body = SearchRequest,
    responses((status = 200, body = Vec<DocumentSummary>), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn search(shared: Shared, Json(request): Json<SearchRequest>) -> Answer<Vec<DocumentSummary>> {
    let query = request.query().ok_or_else(|| not_found("such space"))?;
    let workspace = shared.lock();
    let mut found = Vec::new();
    for hit in workspace.search(&query)? {
        let document = workspace.document(&hit.space, &hit.document)?;
        let reading = workspace.read_state(&hit.space, &hit.document).unwrap_or(ReadState::Done);
        found.push(DocumentSummary::of_hit(hit, document, reading));
    }
    Ok(Json(found))
}

/// The file name of an upload.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
struct FileName {
    /// The name the file came with.
    name: String,
    /// Whose it is: `space` or this person's identity; none: as the space offers.
    #[serde(default)]
    owner: Option<String>,
    /// Show it to nobody but its owner.
    #[serde(default)]
    private: bool,
    /// A folder to file it into.
    #[serde(default)]
    folder: Option<String>,
    /// `false`: nobody is to read the text of this new document, because it says nothing that is not elsewhere.
    #[serde(default = "yes")]
    #[param(default = true)]
    read: bool,
}

fn yes() -> bool {
    true
}

fn media_type(headers: &HeaderMap) -> &str {
    headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("application/octet-stream")
}

/// Adds a file as a new document – the bytes as the body, its media type as `Content-Type`. The same bytes twice
/// in a space are one document.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/documents", params(("space" = String, Path, description = "the space"), FileName),
    request_body(content = Vec<u8>, content_type = "application/octet-stream", description = "the file"),
    responses((status = 201, body = AddedView), (status = 200, body = AddedView, description = "the same bytes were there already"),
        (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn add_document(
    shared: Shared,
    Path(id): Path<String>,
    Query(file): Query<FileName>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<AddedView>), ApiError> {
    let new_file = NewFile { name: &file.name, media_type: media_type(&headers), bytes: &bytes };
    let invalid = |what: &str| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, format!("no {what}"));
    let adding = aktujo_service::Adding {
        owner: file.owner.as_deref().map(|o| o.trim().parse().map_err(|_| invalid("such owner"))).transpose()?,
        audience: file.private.then(aktujo_service::Audience::private),
        folder: file.folder.as_deref().map(|f| f.trim().parse().map_err(|_| not_found("such folder"))).transpose()?,
        skip_reading: !file.read,
    };
    let added = aktujo_service::add_document_with(|| shared.lock(), &space(&id)?, new_file, adding)?;
    shared.wake();
    let status = if added.new { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(AddedView { document: added.document.to_string(), new: added.new })))
}

/// A document with everything about it.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/documents/{document}",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = DocumentView), (status = 404, body = Problem)))]
async fn document(
    shared: Shared,
    Language(language): Language,
    Path((s, d)): Path<(String, String)>,
) -> Answer<DocumentView> {
    let (space, id) = ids(&s, &d)?;
    document_view(&shared, &language, &space, &id)
}

/// Whether to download a file rather than show it.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
struct Download {
    /// `true` to download it.
    #[serde(default)]
    download: bool,
}

/// A file name as RFC 5987 gives it in `Content-Disposition`, so that any character survives.
fn encoded_name(name: &str) -> String {
    percent::encode(name, &percent::NOT_UNRESERVED)
}

/// Exports a space as a ZIP: `space.json` with every document's state, every version as it was added, what was read,
/// and the events as they are – aktujo's own open form, readable without it. Nothing in it is encrypted.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/export", params(("space" = String, Path, description = "the space")),
    responses((status = 200, content_type = "application/zip", body = Vec<u8>), (status = 404, body = Problem)))]
async fn export_space(shared: Shared, Path(s): Path<String>) -> Result<Response, ApiError> {
    let space = space(&s)?;
    let name = {
        let workspace = shared.lock();
        let info = workspace.spaces()?.into_iter().find(|i| i.id == space).ok_or_else(|| not_found("such space"))?;
        aktujo_service::export_name(info.name.as_deref(), now_ms())
    };
    // Written to a file of its own first – a large space is not held in memory – then sent and removed.
    let random: [u8; 8] = kernoid_core::random();
    let path = std::env::temp_dir().join(format!("aktujo-export-{}.zip", hex::encode(random)));
    let (prefix, target) = (name.clone(), path.clone());
    let written = tokio::task::spawn_blocking(move || -> Result<std::fs::File, AppError> {
        let file = std::fs::File::create(&target)?;
        let mut zip = aktujo_service::Zip::new(std::io::BufWriter::new(file), &prefix);
        let exported = aktujo_service::export_from(|| shared.lock(), &space, &mut zip);
        let file = zip
            .into_inner()
            .and_then(|out| out.into_inner().map_err(|e| e.into_error()))
            .map_err(|e| AppError::Folder(e.to_string()));
        if exported.is_err() || file.is_err() {
            let _ = std::fs::remove_file(&target);
        }
        exported?;
        file?;
        Ok(std::fs::File::open(&target)?)
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    // Read in parts off the threads that serve requests; the file is removed once it was read.
    let stream = futures_util::stream::unfold(Some((written, path)), |state| async move {
        let (mut file, path) = state?;
        let read = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut buffer = vec![0; 1 << 20];
            let n = file.read(&mut buffer)?;
            buffer.truncate(n);
            Ok::<_, std::io::Error>((buffer, file))
        })
        .await;
        match read {
            Ok(Ok((buffer, _))) if buffer.is_empty() => {
                let _ = std::fs::remove_file(&path);
                None
            }
            Ok(Ok((buffer, file))) => Some((Ok(Bytes::from(buffer)), Some((file, path)))),
            Ok(Err(error)) => {
                let _ = std::fs::remove_file(&path);
                Some((Err(error), None))
            }
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                Some((Err(std::io::Error::other(error)), None))
            }
        }
    });
    let disposition = format!("attachment; filename*=UTF-8''{}", encoded_name(&format!("{name}.zip")));
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip".to_owned()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
        ],
        axum::body::Body::from_stream(stream),
    )
        .into_response())
}

/// Milliseconds since 1970.
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Media types shown in the browser; every other file is downloaded – or, by a guest link that does not allow that, not
/// given at all.
const SHOWN: [&str; 5] = ["application/pdf", "image/png", "image/jpeg", "image/webp", "image/gif"];

/// The media type to show a file with in the browser, if it may be shown there. What whoever added the file wrote –
/// capitals, parameters, a second type – is never passed on.
fn shown_as(media_type: &str) -> Option<&'static str> {
    let essence = media_type.split(';').next().unwrap_or_default().trim();
    SHOWN.into_iter().find(|shown| essence.eq_ignore_ascii_case(shown))
}

/// The file of a version, with its media type – all of it, or the bytes a header `Range` asks for (one range).
#[utoipa::path(get, path = "/api/v1/spaces/{space}/documents/{document}/versions/{number}/file",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document"),
        ("number" = usize, Path, description = "the version, the first 1"), Download),
    responses((status = 200, content_type = "application/octet-stream", body = Vec<u8>),
        (status = 206, content_type = "application/octet-stream", body = Vec<u8>, description = "the bytes asked for"),
        (status = 404, body = Problem), (status = 416, description = "the file ends before the bytes asked for")))]
async fn original(
    shared: Shared,
    Path((s, d, number)): Path<(String, String, usize)>,
    Query(download): Query<Download>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let (space, id) = ids(&s, &d)?;
    let wanted = Wanted::of(&headers);
    let (original, found) = shared.fetching(|workspace| {
        let document = workspace.document(&space, &id)?;
        let version =
            number.checked_sub(1).and_then(|i| document.versions.get(i)).ok_or_else(|| not_found("such version"))?;
        Ok::<_, ApiError>((version.original.clone(), wanted.find(workspace, &version.original)?))
    })?;
    let shown_as = shown_as(&original.media_type);
    let shown = !download.download && shown_as.is_some();
    let media_type = match shown_as {
        Some(shown_as) => shown_as.to_owned(),
        None if original.media_type.starts_with("text/plain") => original.media_type.clone(),
        None => "application/octet-stream".to_owned(),
    };
    let name = encoded_name(&original.name);
    let disposition = format!("{}; filename*=UTF-8''{name}", if shown { "inline" } else { "attachment" });
    Ok((
        [
            (header::CONTENT_TYPE, media_type),
            (header::CONTENT_DISPOSITION, disposition),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; form-action 'none'".to_owned(),
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::CACHE_CONTROL, "private, no-cache".to_owned()),
        ],
        found.answer(&original),
    )
        .into_response())
}

/// The text read from the newest version, page by page.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/documents/{document}/text",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = Vec<PageText>), (status = 404, body = Problem, description = "no document, or not read yet")))]
async fn text(shared: Shared, Path((s, d)): Path<(String, String)>) -> Answer<Vec<PageText>> {
    let (space, id) = ids(&s, &d)?;
    let extraction = shared.fetching(|w| w.read_text(&space, &id))?.ok_or_else(|| not_found("text read yet"))?;
    Ok(Json(
        extraction
            .pages
            .iter()
            .map(|page| PageText {
                method: serde_json::to_value(page.method)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                text: page.text(),
            })
            .collect(),
    ))
}

/// Adds a file as the newest version of a document – the bytes as the body, its media type as `Content-Type`.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/documents/{document}/versions",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document"), FileName),
    request_body(content = Vec<u8>, content_type = "application/octet-stream", description = "the file"),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn add_version(
    shared: Shared,
    Language(language): Language,
    Path((s, d)): Path<(String, String)>,
    Query(file): Query<FileName>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Answer<DocumentView> {
    let (space, id) = ids(&s, &d)?;
    let new_file = NewFile { name: &file.name, media_type: media_type(&headers), bytes: &bytes };
    aktujo_service::add_version_with(|| shared.lock(), &space, &id, new_file)?;
    shared.wake();
    document_view(&shared, &language, &space, &id)
}

/// Runs a command on a document and answers with the document as it is then.
fn change(
    shared: &Shared,
    language: &str,
    (s, d): (String, String),
    command: impl FnOnce(&mut Workspace, &SpaceId, &DocumentId) -> Result<(), AppError>,
) -> Answer<DocumentView> {
    let (space, id) = ids(&s, &d)?;
    command(&mut shared.lock(), &space, &id)?;
    shared.written();
    document_view(shared, language, &space, &id)
}

/// Gives a document a new title.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/documents/{document}/title", request_body = TitleChange,
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn set_title(
    shared: Shared,
    Language(language): Language,
    Path(path): Path<(String, String)>,
    Json(change_to): Json<TitleChange>,
) -> Answer<DocumentView> {
    change(&shared, &language, path, |w, s, d| w.set_title(s, d, &change_to.title))
}

/// Confirms the kind of a document – or that it has none.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/documents/{document}/kind", request_body = KindChange,
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn set_kind(
    shared: Shared,
    Language(language): Language,
    Path(path): Path<(String, String)>,
    Json(change_to): Json<KindChange>,
) -> Answer<DocumentView> {
    change(&shared, &language, path, |w, s, d| w.set_kind(s, d, change_to.kind.as_deref()))
}

/// Confirms the value of a field.
#[utoipa::path(put, path = "/api/v1/spaces/{space}/documents/{document}/fields/{key}", request_body = FieldChange,
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document"),
        ("key" = String, Path, description = "the field")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem), (status = 422, body = Problem)))]
async fn set_field(
    shared: Shared,
    Language(language): Language,
    Path((s, d, key)): Path<(String, String, String)>,
    Json(change_to): Json<FieldChange>,
) -> Answer<DocumentView> {
    change(&shared, &language, (s, d), |w, s, d| w.set_field(s, d, &key, change_to.value.into()))
}

/// Empties a field: its confirmed value and its suggestion.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/documents/{document}/fields/{key}",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document"),
        ("key" = String, Path, description = "the field")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn clear_field(
    shared: Shared,
    Language(language): Language,
    Path((s, d, key)): Path<(String, String, String)>,
) -> Answer<DocumentView> {
    change(&shared, &language, (s, d), |w, s, d| w.clear_field(s, d, &key))
}

/// Puts a document in the bin – nothing is deleted.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/documents/{document}/trash",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn trash(
    shared: Shared,
    Language(language): Language,
    Path(path): Path<(String, String)>,
) -> Answer<DocumentView> {
    change(&shared, &language, path, |w, s, d| w.trash(s, d))
}

/// Takes a document out of the bin.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/documents/{document}/restore",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn restore(
    shared: Shared,
    Language(language): Language,
    Path(path): Path<(String, String)>,
) -> Answer<DocumentView> {
    let answer = change(&shared, &language, path, |w, s, d| w.restore(s, d));
    shared.wake();
    answer
}

/// Reads a document once more that could not be read – after an update, or with more memory, it may work –, or one that was
/// not to be read. One that was read is left as it is.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/documents/{document}/read",
    params(("space" = String, Path, description = "the space"), ("document" = String, Path, description = "the document")),
    responses((status = 200, body = DocumentView), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn read_again(
    shared: Shared,
    Language(language): Language,
    Path(path): Path<(String, String)>,
) -> Answer<DocumentView> {
    let answer = change(&shared, &language, path, |w, s, d| w.read_again(s, d));
    shared.wake();
    answer
}

/// Gives this device a name people read – the other members of a space see it.
#[utoipa::path(put, path = "/api/v1/device", request_body = DeviceName,
    responses((status = 204), (status = 422, body = Problem)))]
async fn set_device_name(shared: Shared, Json(new): Json<DeviceName>) -> Result<StatusCode, ApiError> {
    shared.lock().set_device_name(&new.name)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Brings a space founded on this device to a relay – what was written so far goes there; answers with its recovery
/// code, which is shown only now.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/sync/start", request_body = StartSync,
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = RecoveryCodeView), (status = 404, body = Problem), (status = 502, body = Problem)))]
async fn start_sync(shared: Shared, Path(id): Path<String>, Json(start): Json<StartSync>) -> Answer<RecoveryCodeView> {
    let space = space(&id)?;
    let code = shared.blocking(move |w| w.start_sync(&space, &start.relay, start.founding_key.as_deref())).await?;
    Ok(Json(RecoveryCodeView { recovery_code: code }))
}

/// Synchronises a space now.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/sync", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = SyncReportView), (status = 404, body = Problem), (status = 502, body = Problem)))]
async fn sync(shared: Shared, Path(id): Path<String>) -> Answer<SyncReportView> {
    let space = space(&id)?;
    Ok(Json(shared.blocking(move |w| w.sync(&space)).await?.into()))
}

/// An invitation, good for a day: for another device of this person, or for another person, with what whoever joins
/// may do.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/invitations", request_body = NewInvitation,
    params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = InvitationView), (status = 403, body = Problem), (status = 404, body = Problem),
        (status = 502, body = Problem)))]
async fn invite(shared: Shared, Path(id): Path<String>, Json(new): Json<NewInvitation>) -> Answer<InvitationView> {
    let space = space(&id)?;
    let permissions: Vec<aktujo_service::Permission> = new.permissions.into_iter().map(Into::into).collect();
    let invitation = shared.lock().invite(&space, new.another_person, &permissions)?;
    Ok(Json(InvitationView { invitation }))
}

/// Asks to join a space with an invitation; its documents arrive once a device of the space took this one in.
#[utoipa::path(post, path = "/api/v1/join", request_body = Join,
    responses((status = 200, body = SpaceView), (status = 422, body = Problem), (status = 502, body = Problem)))]
async fn join(shared: Shared, Json(request): Json<Join>) -> Answer<SpaceView> {
    let space = shared
        .blocking(move |w| {
            let id = w.join(&request.invitation, None)?;
            w.spaces()?.into_iter().find(|s| s.id == id).ok_or_else(|| AppError::NotFound("the space".into()))
        })
        .await?;
    Ok(Json(space.into()))
}

/// Brings a space back to this device with its recovery code, when no other device of it is left.
#[utoipa::path(post, path = "/api/v1/recover", request_body = Recover,
    responses((status = 200, body = SpaceView), (status = 404, body = Problem), (status = 502, body = Problem)))]
async fn recover(shared: Shared, Json(request): Json<Recover>) -> Answer<SpaceView> {
    let id = space(request.space.trim())?;
    let space = shared
        .blocking(move |w| {
            w.recover(&request.relay, &id, &request.code, None)?;
            w.spaces()?.into_iter().find(|s| s.id == id).ok_or_else(|| AppError::NotFound("the space".into()))
        })
        .await?;
    Ok(Json(space.into()))
}

/// The persons of a space with their devices.
#[utoipa::path(get, path = "/api/v1/spaces/{space}/members", params(("space" = String, Path, description = "the space")),
    responses((status = 200, body = Vec<MemberView>), (status = 404, body = Problem), (status = 502, body = Problem)))]
async fn members(shared: Shared, Path(id): Path<String>) -> Answer<Vec<MemberView>> {
    let space = space(&id)?;
    let members = shared.blocking(move |w| w.members(&space)).await?;
    Ok(Json(members.into_iter().map(MemberView::from).collect()))
}

/// Removes a person or a single device, by identity or name; they get nothing written after. A person's documents go
/// to the space, to another person, or – `erase` – are purged with their name; that is `409` with `held_back` while
/// changes of one of these are not shown yet, until it is asked again with its `code` as `confirmed`.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/members/{member}",
    params(("space" = String, Path, description = "the space"), ("member" = String, Path, description = "the identity of a person or a device's key"),
        LeavingQuery),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 409, body = Problem),
        (status = 502, body = Problem)))]
async fn remove_member(
    shared: Shared,
    Path((id, member)): Path<(String, String)>,
    Query(leaving): Query<LeavingQuery>,
) -> Result<StatusCode, ApiError> {
    let space = space(&id)?;
    let leaving = leaving.leaving()?;
    shared.blocking(move |w| w.remove_member(&space, &member, leaving)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(description())
}

/// Whether a `Host` names this device.
fn local_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().map(|h| format!("[{h}]")).unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default().to_owned(),
    };
    matches!(name.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "[::1]")
}

/// Answers only requests addressed to this device, and changes only for pages of its own.
async fn guard(request: Request, next: Next) -> Response {
    let headers = request.headers();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    if !local_host(&host) {
        return ApiError::new(StatusCode::MISDIRECTED_REQUEST, "this server answers on this device only")
            .into_response();
    }
    let changes = !matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    let site = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok());
    let foreign = origin.is_some_and(|o| o != format!("http://{host}"))
        || site.is_some_and(|s| s == "cross-site" || s == "same-site");
    if changes && foreign {
        return ApiError::new(StatusCode::FORBIDDEN, "changes are taken from this device's own pages only")
            .into_response();
    }
    next.run(request).await
}

/// The routes a server has too, below `/api/v1`; each takes a [`Shared`] from the request's extensions.
#[derive(Debug)]
pub struct ServerRoutes {
    /// What is small and answered soon.
    pub quick: Router,
    /// What brings or fetches files, or works on them: large bodies – up to [`UPLOAD_MAX`] – and longer waits.
    pub transfers: Router,
}

/// The part of the API that is not about a device, for a server: who asks is put before each request
/// ([`Shared::of`]). Handlers wait for the workspace, so each request needs a thread that may block.
pub fn server_routes() -> ServerRoutes {
    let document = "/spaces/{space}/documents/{document}";
    let quick = Router::new()
        .route("/status", get(status))
        .route("/spaces", get(spaces))
        .route("/spaces/{space}", put(rename_space))
        .route("/spaces/{space}/kinds", get(kinds).post(add_kind))
        .route("/spaces/{space}/kind-import", post(import_kinds))
        .route("/sources", get(sources))
        .route("/spaces/{space}/catalog", get(catalog))
        .route("/spaces/{space}/catalog/plan", post(plan_template))
        .route("/spaces/{space}/catalog/take", post(take_template))
        .route("/spaces/{space}/kinds/{kind}", put(define_kind).delete(remove_kind))
        .route("/search", post(search))
        .route(document, get(self::document))
        .route(&format!("{document}/text"), get(text))
        .route(&format!("{document}/title"), put(set_title))
        .route(&format!("{document}/kind"), put(set_kind))
        .route(&format!("{document}/fields/{{key}}"), put(set_field).delete(clear_field))
        .route(&format!("{document}/trash"), post(trash))
        .route(&format!("{document}/restore"), post(restore))
        .route(&format!("{document}/read"), post(read_again))
        .route("/spaces/{space}/members", get(members));
    let quick = access::routes(quick);
    let transfers = Router::new()
        .route("/spaces/{space}/documents", post(add_document))
        .route(&format!("{document}/versions"), post(add_version))
        .route(&format!("{document}/versions/{{number}}/file"), get(original))
        .route("/spaces/{space}/export", get(export_space));
    #[cfg(feature = "scan")]
    let transfers = improving::routes(transfers);
    ServerRoutes { quick, transfers: transfers.layer(DefaultBodyLimit::max(UPLOAD_MAX)) }
}

/// What is about a device ([`DeviceDoc`]).
fn device_routes() -> Router {
    Router::new()
        .route("/openapi.json", get(openapi_json))
        .route("/spaces", post(found_space))
        .route("/sources", post(add_source).put(switch_source).delete(remove_source))
        .route("/space-import", post(import_space).layer(DefaultBodyLimit::disable()))
        .route("/watches", get(watches).post(add_watch).put(switch_watch).delete(remove_watch))
        .route("/device", put(set_device_name))
        .route("/spaces/{space}/sync/start", post(start_sync))
        .route("/spaces/{space}/sync", post(sync))
        .route("/spaces/{space}/invitations", post(invite))
        .route("/spaces/{space}/members/{member}", axum::routing::delete(remove_member))
        .route("/spaces/{space}/name", put(access::name_me))
        .route("/spaces/{space}/members/{person}/name", axum::routing::delete(access::erase_name))
        .route("/join", post(join))
        .route("/recover", post(recover))
}

/// What answers where the API has no route.
pub async fn no_route() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no such route of the API")
}

/// The routes of the API under `/api/v1`, with what runs in the background – without the guard, which [`serve`]
/// puts around everything it serves (and [`router`] around the API alone). The program puts the web app around them
/// (`aktujo-web`).
pub fn routes(workspace: Arc<Mutex<Workspace>>, background: Background) -> Router {
    let ServerRoutes { quick, transfers } = server_routes();
    let api = quick
        .merge(transfers)
        .merge(device_routes())
        .fallback(no_route)
        .layer(DefaultBodyLimit::max(UPLOAD_MAX))
        .layer(axum::Extension(Shared::new(workspace, background)));
    Router::new().nest("/api/v1", api)
}

/// The API alone, guarded: it answers only requests addressed to this device, and changes only for its own pages.
pub fn router(workspace: Arc<Mutex<Workspace>>, background: Background) -> Router {
    guarded(routes(workspace, background))
}

/// `app` behind the guard: requests addressed to this device only, changes from its own pages only.
pub fn guarded(app: Router) -> Router {
    app.layer(middleware::from_fn(guard))
}

/// How long open connections may go on once the program is told to stop.
const GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Serves `app` – the [`routes`] of a workspace, with the web app around them – on the device itself, at `port`, behind
/// the guard, until interrupted; `ready` is told the address.
pub async fn serve(app: Router, port: u16, ready: impl FnOnce(SocketAddr)) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).await?;
    ready(listener.local_addr()?);
    listener::serve(listener, None, guarded(app), shutdown_signal(), GRACE).await
}

#[cfg(test)]
mod tests;
