// SPDX-License-Identifier: AGPL-3.0-or-later
//! aktujo's API at a server, below `/aktujo/api/v1` (`docs/rfc/0011-servers-and-accounts.md`, section 4): the part that
//! is not about a device, and what only a server has – adding accounts to spaces. Before a request is answered, it is
//! known who asks: an account that is signed in, which sees and does what its persons may.

use std::{sync::Arc, time::Duration};

use aktujo_api::{
    AccountView, ApiError, Confirmed, HeldBackView, LeavingQuery, Problem, Shared, SpaceName, SpaceView, UPLOAD_MAX,
    space,
};
use aktujo_service::PersonId;
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post},
};
use kernoid_runtime::serve::gate::{self, Bodies, Gate};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use crate::{
    ServerError,
    caller::{Asking, Caller},
    waiting,
};

/// Where everything of aktujo is on a server; every other path is kernoid's.
pub const PATH: &str = "/aktujo";

/// Files that are on their way are in memory: a few of the largest at once, and no address all of it. An answer may
/// have to work on a file first.
const TRANSFERS: Bodies = Bodies { most: UPLOAD_MAX, memory: 4 * UPLOAD_MAX, timeout: Duration::from_secs(600) };

/// What the description of the API has only here.
#[derive(Debug, OpenApi)]
#[openapi(paths(found_space, add_account, remove_person, erasures, confirm_erasure), components(schemas(Problem)))]
struct ServerDoc;

/// The description of the API of a server, in OpenAPI.
pub fn description() -> utoipa::openapi::OpenApi {
    let mut description = aktujo_api::server_description();
    description.merge(ServerDoc::openapi());
    description.servers = Some(vec![utoipa::openapi::Server::new(PATH)]);
    description
}

/// The description of the API of a server, as pretty JSON.
pub fn openapi() -> String {
    description().to_pretty_json().expect("the description in JSON")
}

/// aktujo's API for `kernoid.router_with`: what is answered soon, and what transfers files. And its web app, unless a
/// program has one of its own at `home`.
pub(crate) fn routes(asking: &Asking, home: Option<&str>) -> (Router, Router) {
    let shared = aktujo_api::server_routes();
    let quick = shared
        .quick
        .route("/openapi.json", get(async || Json(description())))
        .route("/spaces", post(found_space))
        .route("/spaces/{space}/accounts", post(add_account))
        .route("/spaces/{space}/members/{person}", delete(remove_person))
        .route("/erasures", get(erasures))
        .route("/erasures/{account}/{space}", post(confirm_erasure))
        .fallback(aktujo_api::no_route);
    let own = format!("{PATH}/");
    let sign_in = asking.signing_in.page(home.unwrap_or(&own));
    let mut app = Router::new().route(&format!("{PATH}/sign-in"), get(async move || Redirect::temporary(&sign_in)));
    if home.is_none() {
        app = app
            .route(PATH, get(async || Redirect::permanent(&format!("{PATH}/"))))
            .route(&own, get(async |headers: HeaderMap| aktujo_web::answer(&format!("{PATH}/"), "", &headers)))
            .route(&format!("{PATH}/{{*file}}"), get(web_app));
    }
    let below = format!("{PATH}/api/v1");
    let asked = |routes: Router| routes.layer(middleware::from_fn_with_state(asking.clone(), ask));
    let quick = app.nest(&below, asked(quick));
    let transfers = Router::new().nest(&below, asked(shared.transfers));
    (quick, transfers.layer(middleware::from_fn_with_state(Arc::new(Gate::new(0, 1, TRANSFERS)), gate::layer)))
}

/// The web app; it sends whoever is not signed in to `sign-in`.
async fn web_app(Path(file): Path<String>, headers: HeaderMap) -> Response {
    // What the API and the guest links do not know is no page of the app.
    if file == "api" || file.starts_with("api/") || file.starts_with("links/") {
        return aktujo_api::no_route().await.into_response();
    }
    aktujo_web::answer(&format!("{PATH}/"), &file, &headers)
}

/// Finds out who asks, takes the body, and answers on a thread that may wait for the workspace.
async fn ask(State(asking): State<Asking>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let caller = match asking.caller(&mut parts).await {
        Ok(caller) => caller,
        Err(answer) => return answer,
    };
    // Here, while the thread that answers is not taken yet. How much it may be is said around this.
    let Ok(body) = axum::body::to_bytes(body, UPLOAD_MAX).await else {
        return ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "the request is too large").into_response();
    };
    let may_found = match caller.may_found().await {
        Ok(may_found) => may_found,
        Err(error) => return refusal(error).into_response(),
    };
    let answer = tokio::task::spawn_blocking(move || {
        let shared = match shared(&caller, may_found) {
            Ok(shared) => shared,
            Err(error) => return refusal(error).into_response(),
        };
        parts.extensions.insert(shared);
        parts.extensions.insert(caller);
        waiting::block_on(next.run(Request::from_parts(parts, Body::from(body))))
    });
    answer.await.unwrap_or_else(|error| refusal(error.into()).into_response())
}

/// The workspace of the organisation, answering for the account.
fn shared(caller: &Caller, may_found: bool) -> crate::Result<Shared> {
    let persons = caller.organisation.seen_by(&caller.account)?;
    let view = AccountView {
        name: caller.account.name.clone(),
        address: caller.account.address.clone(),
        managed_at: caller.signing_in.managed_at(),
    };
    Ok(caller.organisation.api().of(view, persons).founding(may_found))
}

/// What is said of an error: what whoever asked can do something about; the rest is for who runs the server.
pub(crate) fn refusal(error: ServerError) -> ApiError {
    match error {
        ServerError::Workspace(error) => error.into(),
        ServerError::Already => ApiError::new(StatusCode::CONFLICT, error.to_string()),
        error => {
            tracing::error!(%error, "a request was not answered");
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong at the server")
        }
    }
}

/// An account to add to a space.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewAccount {
    /// What the account signs in with.
    pub address: String,
    /// The role it gets, by its identity.
    pub role: String,
}

/// The person an account is in a space.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AddedPerson {
    /// The identity.
    pub person: String,
}

/// Founds a space in the organisation; whoever asks becomes its first admin. Where people found no spaces of their own
/// – `/status` says so in `may_found` –, it is refused.
#[utoipa::path(post, path = "/api/v1/spaces", request_body = SpaceName,
    responses((status = 201, body = SpaceView), (status = 403, body = Problem), (status = 422, body = Problem)))]
async fn found_space(
    Extension(caller): Extension<Caller>,
    shared: Shared,
    Json(new): Json<SpaceName>,
) -> Result<(StatusCode, Json<SpaceView>), ApiError> {
    if !shared.may_found() {
        let refused = "people found no spaces of their own here: ask an administrator";
        return Err(ApiError::new(StatusCode::FORBIDDEN, refused));
    }
    let id = caller.organisation.found_for(&caller.account, &new.name).map_err(refusal)?;
    let workspace = caller.organisation.act_as(&caller.account).map_err(refusal)?;
    let founded = workspace.spaces()?.into_iter().find(|space| space.id == id);
    let founded = founded.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such space"))?;
    Ok((StatusCode::CREATED, Json(founded.into())))
}

/// Adds an account of the organisation to a space, by the address it signs in with – at a server whose accounts are at
/// a provider, one that has signed in here once. There is no list of accounts to
/// choose from: who adds someone knows them.
#[utoipa::path(post, path = "/api/v1/spaces/{space}/accounts", request_body = NewAccount,
    params(("space" = String, Path, description = "the space")),
    responses((status = 201, body = AddedPerson), (status = 403, body = Problem), (status = 404, body = Problem),
        (status = 409, body = Problem)))]
async fn add_account(
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    Json(new): Json<NewAccount>,
) -> Result<(StatusCode, Json<AddedPerson>), ApiError> {
    let space = space(&id)?;
    // Whoever may add nobody does not learn which accounts there are.
    caller.organisation.act_as(&caller.account).map_err(refusal)?.may_add_persons(&space)?;
    let unknown = || ApiError::new(StatusCode::NOT_FOUND, "no such account in this organisation");
    let found = caller.signing_in.find(caller.organisation.name(), new.address.trim()).await.map_err(refusal)?;
    let found = found.ok_or_else(unknown)?;
    let person = caller.organisation.add(&caller.account, &space, &found, new.role.trim()).map_err(refusal)?;
    Ok((StatusCode::CREATED, Json(AddedPerson { person: person.to_string() })))
}

/// Takes a person out of a space, by identity. Their documents go to the space, to another person, or – `erase` – are
/// purged with their name; what nobody else sees is purged in any case. While changes of one of these are
/// not shown yet, `erase` is `409` with `held_back`, until it is asked again with its `code` as `confirmed`; and what nobody else
/// sees goes to the space.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/members/{person}",
    params(("space" = String, Path, description = "the space"), ("person" = String, Path, description = "the person"),
        LeavingQuery),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 409, body = Problem)))]
async fn remove_person(
    Extension(caller): Extension<Caller>,
    Path((id, person)): Path<(String, String)>,
    Query(leaving): Query<LeavingQuery>,
) -> Result<StatusCode, ApiError> {
    let person: PersonId = person.parse().map_err(|_| ApiError::new(StatusCode::NOT_FOUND, "no such person"))?;
    caller.organisation.remove(&caller.account, &space(&id)?, &person, leaving.leaving()?).map_err(refusal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// What is left of the erasure of an account in a space, as changes of it are not shown yet.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ErasureView {
    /// The account that is erased, by its identity.
    pub account: String,
    /// The space.
    pub space: String,
    /// What is not shown yet.
    pub held_back: HeldBackView,
}

async fn administers(caller: &Caller) -> Result<(), ApiError> {
    if caller.administers().await.map_err(refusal)? {
        return Ok(());
    }
    Err(ApiError::new(StatusCode::FORBIDDEN, "only an administrator of the organisation confirms an erasure"))
}

/// The erasures of accounts that wait, as changes of what is to be deleted are not shown yet. For administrators of the
/// organisation.
#[utoipa::path(get, path = "/api/v1/erasures",
    responses((status = 200, body = Vec<ErasureView>), (status = 403, body = Problem)))]
async fn erasures(Extension(caller): Extension<Caller>) -> Result<Json<Vec<ErasureView>>, ApiError> {
    administers(&caller).await?;
    let waiting = caller.organisation.erasures_waiting().map_err(refusal)?;
    let view = |waiting: crate::Waiting| ErasureView {
        account: waiting.account,
        space: waiting.space.to_string(),
        held_back: waiting.held_back.into(),
    };
    Ok(Json(waiting.into_iter().map(view).collect()))
}

/// Goes on with an erasure that waits: what is not shown yet is lost with what is deleted. A person is shown it before, and
/// `confirmed` is its `code`; without, or if it is another by now, it is `409`.
#[utoipa::path(post, path = "/api/v1/erasures/{account}/{space}",
    params(("account" = String, Path, description = "the account"), ("space" = String, Path, description = "the space"), Confirmed),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem), (status = 409, body = Problem)))]
async fn confirm_erasure(
    Extension(caller): Extension<Caller>,
    Path((account, id)): Path<(String, String)>,
    Query(confirmed): Query<Confirmed>,
) -> Result<StatusCode, ApiError> {
    administers(&caller).await?;
    let code = confirmed.confirmed.unwrap_or_default();
    caller.organisation.erase_confirmed(&account, &space(&id)?, &code).map_err(refusal)?;
    tracing::info!(%account, space = id, by = caller.account.id, "an erasure went on although changes are not shown yet");
    Ok(StatusCode::NO_CONTENT)
}
