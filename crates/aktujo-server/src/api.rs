// SPDX-License-Identifier: AGPL-3.0-or-later
//! aktujo's API at a server, below `/aktujo/api/v1` (`docs/rfc/0011-servers-and-accounts.md`, section 4): the part that
//! is not about a device, and what only a server has – adding accounts to spaces. Before a request is answered, it is
//! known who asks: an account of kernoid's session, which sees and does what its persons may.

use std::{sync::Arc, time::Duration};

use aktujo_api::{AccountView, ApiError, LeavingQuery, Problem, Shared, SpaceName, SpaceView, UPLOAD_MAX, space};
use aktujo_sdk::PersonId;
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{FromRef, Path, Query, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post},
};
use kernoid_accounts::{Address, account::AccountInfo};
use kernoid_config::serve::gate::{self, Bodies, Gate};
use kernoid_server::{AppState, embedded::Session};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use crate::{Account, Organisation, Organisations, ServerError};

/// Where everything of aktujo is on a server; every other path is kernoid's.
pub const PATH: &str = "/aktujo";

/// Files that are on their way are in memory: a few of the largest at once, and no address all of it. An answer may
/// have to work on a file first.
const TRANSFERS: Bodies = Bodies { most: UPLOAD_MAX, memory: 4 * UPLOAD_MAX, timeout: Duration::from_secs(600) };

/// What the description of the API has only here.
#[derive(Debug, OpenApi)]
#[openapi(paths(found_space, add_account, remove_person), components(schemas(Problem)))]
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

#[derive(Clone)]
struct Api {
    kernoid: AppState,
    organisations: Arc<Organisations>,
}

impl FromRef<Api> for AppState {
    fn from_ref(api: &Api) -> Self {
        api.kernoid.clone()
    }
}

/// Who asks, and where – beside the [`Shared`] of the API.
#[derive(Clone)]
struct Caller {
    organisation: Arc<Organisation>,
    account: Account,
    accounts: kernoid_accounts::Identity,
    tenant: uuid::Uuid,
}

/// aktujo's API for `kernoid.router_with`: what is answered soon, and what transfers files.
pub(crate) fn routes(kernoid: AppState, organisations: Arc<Organisations>) -> (Router, Router) {
    let api = Api { kernoid, organisations };
    let shared = aktujo_api::server_routes();
    let quick = shared
        .quick
        .route("/openapi.json", get(async || Json(description())))
        .route("/spaces", post(found_space))
        .route("/spaces/{space}/accounts", post(add_account))
        .route("/spaces/{space}/members/{person}", delete(remove_person))
        .fallback(aktujo_api::no_route);
    let app = Router::new()
        .route(PATH, get(async || Redirect::permanent(&format!("{PATH}/"))))
        .route(&format!("{PATH}/"), get(async || aktujo_web::answer(&format!("{PATH}/"), "")))
        .route(&format!("{PATH}/{{*file}}"), get(web_app));
    let below = format!("{PATH}/api/v1");
    let asked = |routes: Router| routes.layer(middleware::from_fn_with_state(api.clone(), ask));
    let quick = app.nest(&below, asked(quick));
    let transfers = Router::new().nest(&below, asked(shared.transfers));
    (quick, transfers.layer(middleware::from_fn_with_state(Arc::new(Gate::new(0, 1, TRANSFERS)), gate::layer)))
}

/// The web app; it sends whoever is not signed in to kernoid's page.
async fn web_app(Path(file): Path<String>) -> Response {
    // What the API and the guest links do not know is no page of the app.
    if file == "api" || file.starts_with("api/") || file.starts_with("links/") {
        return aktujo_api::no_route().await.into_response();
    }
    aktujo_web::answer(&format!("{PATH}/"), &file)
}

/// Finds out who asks, takes the body, and answers on a thread that may wait for the workspace.
async fn ask(State(api): State<Api>, session: Session, request: Request, next: Next) -> Response {
    if !person(&session.account) {
        return ApiError::new(StatusCode::FORBIDDEN, "aktujo answers people, not a service").into_response();
    }
    let organisation = match api.organisations.get(&session.account.tenant.to_string()).await {
        Ok(organisation) => organisation,
        Err(error) => return refusal(error).into_response(),
    };
    let caller = Caller {
        organisation,
        account: account(&session.account),
        accounts: api.kernoid.identity.clone(),
        tenant: session.account.tenant,
    };
    let (mut parts, body) = request.into_parts();
    // Here, while the thread that answers is not taken yet. How much it may be is said around this.
    let Ok(body) = axum::body::to_bytes(body, UPLOAD_MAX).await else {
        return ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "the request is too large").into_response();
    };
    let answer = tokio::task::spawn_blocking(move || {
        let shared = match caller.shared() {
            Ok(shared) => shared,
            Err(error) => return refusal(error).into_response(),
        };
        parts.extensions.insert(shared);
        parts.extensions.insert(caller);
        futures_executor::block_on(next.run(Request::from_parts(parts, Body::from(body))))
    });
    answer.await.unwrap_or_else(|error| refusal(error.into()).into_response())
}

impl Caller {
    /// The workspace of the organisation, answering for the account.
    fn shared(&self) -> crate::Result<Shared> {
        let persons = self.organisation.seen_by(&self.account)?;
        let view = AccountView { name: self.account.name.clone(), address: self.account.address.clone() };
        Ok(self.organisation.api().of(view, persons))
    }
}

/// Whether someone signs in as an account: no service, mailbox or drive.
fn person(account: &AccountInfo) -> bool {
    account.active && !account.service && !account.shared && !account.drive && !account.removed
}

fn account(info: &AccountInfo) -> Account {
    Account { id: info.id.to_string(), name: info.display_name.clone(), address: info.address.clone() }
}

/// What is said of an error: what whoever asked can do something about; the rest is for who runs the server.
fn refusal(error: ServerError) -> ApiError {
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

/// Founds a space in the organisation; whoever asks becomes its first admin.
#[utoipa::path(post, path = "/api/v1/spaces", request_body = SpaceName,
    responses((status = 201, body = SpaceView), (status = 422, body = Problem)))]
async fn found_space(
    Extension(caller): Extension<Caller>,
    Json(new): Json<SpaceName>,
) -> Result<(StatusCode, Json<SpaceView>), ApiError> {
    let id = caller.organisation.found_for(&caller.account, &new.name).map_err(refusal)?;
    let workspace = caller.organisation.act_as(&caller.account).map_err(refusal)?;
    let founded = workspace.spaces()?.into_iter().find(|space| space.id == id);
    let founded = founded.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such space"))?;
    Ok((StatusCode::CREATED, Json(founded.into())))
}

/// Adds an account of the organisation to a space, by the address it signs in with. There is no list of accounts to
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
    let address = Address::parse(new.address.trim()).map_err(|_| unknown())?;
    let found = caller.accounts.account_by_address(&address).await.map_err(|error| refusal(error.into()))?;
    let found = found.filter(|found| found.tenant == caller.tenant && person(found)).ok_or_else(unknown)?;
    let person =
        caller.organisation.add(&caller.account, &space, &account(&found), new.role.trim()).map_err(refusal)?;
    Ok((StatusCode::CREATED, Json(AddedPerson { person: person.to_string() })))
}

/// Takes a person out of a space, by identity. Their documents go to the space, to another person, or – `erase` – are
/// purged with their name; what nobody else sees is purged in any case.
#[utoipa::path(delete, path = "/api/v1/spaces/{space}/members/{person}",
    params(("space" = String, Path, description = "the space"), ("person" = String, Path, description = "the person"),
        LeavingQuery),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem)))]
async fn remove_person(
    Extension(caller): Extension<Caller>,
    Path((id, person)): Path<(String, String)>,
    Query(leaving): Query<LeavingQuery>,
) -> Result<StatusCode, ApiError> {
    let person: PersonId = person.parse().map_err(|_| ApiError::new(StatusCode::NOT_FOUND, "no such person"))?;
    caller.organisation.remove(&caller.account, &space(&id)?, &person, leaving.leaving()?).map_err(refusal)?;
    Ok(StatusCode::NO_CONTENT)
}
