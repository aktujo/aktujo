// SPDX-License-Identifier: AGPL-3.0-or-later
//! Who sent a request, for every handler of the server: aktujo's API and the routes of a program built on it.

use std::sync::{Arc, MutexGuard};

use aktujo_api::ApiError;
use aktujo_service::{Acting, Workspace};
use axum::{
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};

use crate::{Account, Organisation, Organisations, Result, ServerError, api::refusal, signing_in::SigningIn};

/// What it takes to find out who asks: an extension of each request.
#[derive(Clone)]
pub(crate) struct Asking {
    pub(crate) signing_in: SigningIn,
    pub(crate) organisations: Arc<Organisations>,
    /// Whether everyone may found spaces ([`Program::without_own_spaces`](crate::Program::without_own_spaces)).
    pub(crate) own_spaces: bool,
}

impl Asking {
    /// Who sent a request; the error is the finished answer.
    #[allow(clippy::result_large_err, reason = "the error is the finished answer, built once on the error path")]
    pub(crate) async fn caller(self, parts: &mut Parts) -> std::result::Result<Caller, Response> {
        let who = self.signing_in.who(parts).await?;
        let organisation = self.organisations.get(&who.organisation).await.map_err(IntoResponse::into_response)?;
        Ok(Caller { organisation, account: who.account, signing_in: self.signing_in, own_spaces: self.own_spaces })
    }
}

/// Who asks, for a handler of [`Server::router_with`](crate::Server::router_with): an account that is signed in, over
/// both ways of signing in. Anyone else gets `401`, a service `403`.
#[derive(Clone)]
pub struct Caller {
    pub organisation: Arc<Organisation>,
    pub account: Account,
    pub(crate) signing_in: SigningIn,
    own_spaces: bool,
}

impl std::fmt::Debug for Caller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let organisation = self.organisation.name();
        f.debug_struct("Caller")
            .field("organisation", &organisation)
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

impl Caller {
    /// Whether the account may found spaces through aktujo's API: everyone, or administrators only.
    pub(crate) async fn may_found(&self) -> Result<bool> {
        Ok(self.own_spaces || self.administers().await?)
    }

    /// Whether the account administers the organisation.
    pub(crate) async fn administers(&self) -> Result<bool> {
        self.signing_in.administers(self.organisation.name(), &self.account).await
    }

    /// Does `work` in the workspace as the account sees it, writing as its persons, on a thread that may block. Nobody
    /// else in the organisation has the workspace meanwhile: what takes long and does not need it goes elsewhere. After
    /// writing, wake [`Organisation::syncer`]; after adding a file, [`Organisation::worker`] too.
    pub async fn act<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Acting<MutexGuard<'_, Workspace>>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let caller = self.clone();
        tokio::task::spawn_blocking(move || work(&mut caller.organisation.act_as(&caller.account)?)).await?
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> std::result::Result<Self, Response> {
        let Some(asking) = parts.extensions.get::<Asking>().cloned() else {
            // Not a route of `router_with`: nothing is answered.
            let unknown = ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "it is not known who asks");
            return Err(unknown.into_response());
        };
        asking.caller(parts).await
    }
}

/// As aktujo's API answers: what whoever asked can do something about; the rest goes to the log.
impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        refusal(self).into_response()
    }
}
