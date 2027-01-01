// SPDX-License-Identifier: AGPL-3.0-or-later
//! Guest links at a server (`docs/rfc/0011-servers-and-accounts.md`, section 5): the same pages as `aktujo serve
//! --guests` has, for people without an account, below `/aktujo/links/<organisation>`. Wrong passwords are counted by kernoid's
//! limits, in the server's database: a restart forgets none.

use std::{net::IpAddr, sync::Arc, time::Duration};

use aktujo_api::{Guests, LinkRules, OtherFiles, WRONG_PER_ADDRESS, WRONG_PER_LINK, WRONG_WITHIN, WrongPasswords};
use aktujo_service::{SpaceId, SpaceRules};
use axum::{
    Router,
    extract::{Path, Request, State},
    middleware::{self, Next},
    response::Response,
};
use jiff::SignedDuration;
use kernoid_accounts::{
    Identity,
    policies::{Place, PolicyScope},
};
use kernoid_platform::limits::{Consequence, Count, Fails, LimitError, Limits, Meter, address_scope};
use serde::Deserialize;
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::{Organisation, Organisations, api::PATH};

const WRONG: Meter =
    Meter { name: "aktujo.guest_passwords", window: WRONG_WITHIN.as_secs() as u32, fails: Fails::Closed };
/// The first time for a quarter of an hour, then twice as long each time.
const STOP: Consequence =
    Consequence { meter: WRONG.name, first: SignedDuration::from_mins(15), most: SignedDuration::from_hours(24) };
/// If the database does not say, no password is taken.
const UNKNOWN: Duration = Duration::from_secs(60);

/// Where the pages of an organisation's guest links are; `/g/…` follows.
pub(crate) fn path(organisation: &str) -> String {
    format!("{PATH}/links/{organisation}")
}

/// The pages, for `kernoid.router_with`.
pub(crate) fn routes(organisations: Arc<Organisations>, others: OtherFiles) -> Router {
    let pages = aktujo_api::guest_pages().layer(middleware::from_fn_with_state((organisations, others), find));
    Router::new().nest(&path("{organisation}"), pages)
}

#[derive(Deserialize)]
struct Which {
    organisation: String,
}

/// Finds the organisation a link is of. Without one, the page says that there is no such link.
async fn find(
    State((organisations, others)): State<(Arc<Organisations>, OtherFiles)>,
    Path(Which { organisation }): Path<Which>,
    mut request: Request,
    next: Next,
) -> Response {
    match organisations.with_guests(&organisation).await {
        Ok(Some(found)) => {
            request.extensions_mut().insert(found.guests().other_files(others));
        }
        Ok(None) => {}
        Err(error) => tracing::error!(%error, "a guest link was not answered"),
    }
    next.run(request).await
}

impl Organisation {
    fn guests(&self) -> Guests {
        let wrong = Wrong { limits: Limits::new(self.db.clone()), runtime: self.runtime.clone(), within: self.scope() };
        let guests = Guests::new(self.workspace().clone(), Arc::new(wrong));
        match &self.rules {
            Some(rules) => guests.with_rules(rules.clone()),
            None => guests,
        }
    }

    /// As kernoid calls the tenant in its limits: they go with it.
    fn scope(&self) -> String {
        format!("tenant:{}", self.founder.tenant)
    }
}

/// What kernoid's administration allows links in an organisation, read each time it is asked: a rule counts at once.
#[derive(Debug)]
pub(crate) struct Rules {
    pub(crate) identity: Identity,
    pub(crate) tenant: Uuid,
    pub(crate) runtime: Handle,
}

impl LinkRules for Rules {
    fn at(&self, space: &SpaceId) -> Result<SpaceRules, Box<dyn std::error::Error + Send + Sync>> {
        let place = Place::Space(space.to_string().parse()?);
        let scope = PolicyScope::Tenant(self.tenant, Some(place));
        let policies = self.runtime.block_on(self.identity.policies_at(scope)).inspect_err(|error| {
            tracing::error!(%error, "the rules for guest links could not be read: none is opened or made");
        })?;
        Ok(SpaceRules::of(space.clone(), |name| policies.get(name)))
    }
}

/// Counts in the database, over kernoid's limits.
#[derive(Debug)]
struct Wrong {
    limits: Limits,
    runtime: Handle,
    within: String,
}

impl Wrong {
    /// What a link's passwords are counted in: in all, and those of an address.
    fn scopes(&self, link: &str, address: Option<IpAddr>) -> Vec<(String, u32)> {
        let link = format!("{}/guest-link:{link}", self.within);
        let of_address = address.map(|address| (format!("{link}/{}", address_scope(address)), WRONG_PER_ADDRESS));
        of_address.into_iter().chain([(link, WRONG_PER_LINK)]).collect()
    }
}

impl WrongPasswords for Wrong {
    fn wait(&self, link: &str, address: Option<IpAddr>) -> Option<Duration> {
        let longest = self.runtime.block_on(async {
            let mut longest = None;
            for (scope, _) in self.scopes(link, address) {
                if let Some(refusal) = self.limits.blocked(WRONG.name, &scope).await? {
                    longest = longest.max(Some(Duration::from_secs(refusal.retry_seconds().unwrap_or(60))));
                }
            }
            Ok::<_, LimitError>(longest)
        });
        longest.unwrap_or_else(|error| {
            tracing::error!(%error, "wrong passwords of guest links could not be looked up");
            Some(UNKNOWN)
        })
    }

    fn count(&self, link: &str, address: Option<IpAddr>) {
        for (scope, most) in self.scopes(link, address) {
            // The bound is what may be wrong: the last of them stops it.
            let count = Count::new(scope, Some(u64::from(most - 1)));
            if let Err(error) = self.runtime.block_on(self.limits.record(&WRONG, 1, &count, STOP, &self.within)) {
                tracing::error!(%error, "a wrong password of a guest link was not counted");
            }
        }
    }
}
