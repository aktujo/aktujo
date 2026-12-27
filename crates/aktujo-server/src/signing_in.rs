// SPDX-License-Identifier: AGPL-3.0-or-later
//! Who asks, over both ways of signing in (`docs/rfc/0011-servers-and-accounts.md`, section 4): the session of an
//! account of the server's own, or of one at an OpenID provider – and finding an account by its address in both.

use axum::{
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use kernoid_accounts::{Address, Identity, account::AccountInfo, role::Permission};
use kernoid_auth::{relying::Principal, web::Auth};
use kernoid_db::{Changes, Db, Object, op::is};
use kernoid_server::{AppState, embedded::Session};
use uuid::Uuid;

use crate::{Account, Result, tables};
use aktujo_api::ApiError;

/// The organisation of whoever signs in at a provider that has none.
pub(crate) const ALL: &str = "all";
const NO_PERSON: &str = "aktujo answers people, not a service";
/// The most characters of a name that are kept.
const NAME: usize = 200;
/// The most bytes of an address that are kept – more than any has.
const ADDRESS: usize = 320;

/// How people sign in.
#[derive(Clone)]
pub(crate) enum SigningIn {
    Kernoid(Box<AppState>),
    Provider(Box<AtProvider>),
}

#[derive(Clone)]
pub(crate) struct AtProvider {
    pub(crate) auth: Auth,
    /// The role that lets people in; `None`: everyone.
    pub(crate) role: Option<String>,
    pub(crate) known: Known,
}

/// Who asks: an account, and the organisation it is of.
pub(crate) struct Who {
    pub(crate) organisation: String,
    pub(crate) account: Account,
}

impl SigningIn {
    /// Who sent a request; the error is the finished answer.
    #[allow(clippy::result_large_err, reason = "the error is the finished answer, built once on the error path")]
    pub(crate) async fn who(&self, parts: &mut Parts) -> std::result::Result<Who, Response> {
        let forbidden = |why: &str| ApiError::new(StatusCode::FORBIDDEN, why).into_response();
        match self {
            SigningIn::Kernoid(state) => {
                let session = Session::from_request_parts(parts, state.as_ref()).await?;
                if !person(&session.account) {
                    return Err(forbidden(NO_PERSON));
                }
                let organisation = session.account.tenant.to_string();
                Ok(Who { organisation, account: account(&session.account) })
            }
            SigningIn::Provider(provider) => {
                let principal = provider.auth.principal(&parts.method, &parts.headers).await?;
                if principal.service {
                    return Err(forbidden(NO_PERSON));
                }
                if provider.role.as_ref().is_some_and(|role| !principal.has_role(role)) {
                    return Err(forbidden("this account may not use the archive: its administrator gives it the role"));
                }
                let organisation = principal.tenant.clone().unwrap_or_else(|| ALL.to_owned());
                let account = provider.known.seen(&organisation, &principal).await;
                Ok(Who { organisation, account: account.map_err(|error| crate::api::refusal(error).into_response())? })
            }
        }
    }

    /// The page to sign in at, which leads back to `next`, a path of this server.
    pub(crate) fn page(&self, next: &str) -> String {
        match self {
            SigningIn::Kernoid(_) => format!("/login/account?next={next}"),
            SigningIn::Provider(_) => format!("/auth/login?next={next}"),
        }
    }

    /// Where people manage their accounts, if that is here.
    pub(crate) fn managed_at(&self) -> Option<String> {
        matches!(self, SigningIn::Kernoid(_)).then(|| "/app/".to_owned())
    }

    /// Whether an account administers its organisation, as of now. Of those at a provider nothing is known but whether
    /// they may come in: none does.
    pub(crate) async fn administers(&self, organisation: &str, account: &Account) -> Result<bool> {
        match self {
            SigningIn::Kernoid(state) => {
                let (Ok(tenant), Ok(account)) = (organisation.parse::<Uuid>(), account.id.parse::<Uuid>()) else {
                    return Ok(false);
                };
                Ok(state.identity.permissions(tenant, account).await?.contains(&Permission::TenantManage))
            }
            SigningIn::Provider(_) => Ok(false),
        }
    }

    /// The account of an organisation with an address.
    pub(crate) async fn find(&self, organisation: &str, address: &str) -> Result<Option<Account>> {
        match self {
            SigningIn::Kernoid(state) => {
                let (Ok(address), Ok(tenant)) = (Address::parse(address), organisation.parse::<Uuid>()) else {
                    return Ok(None);
                };
                let found = state.identity.account_by_address(&address).await?;
                Ok(found.filter(|found| found.tenant == tenant && person(found)).map(|found| account(&found)))
            }
            SigningIn::Provider(provider) => provider.known.find(organisation, address).await,
        }
    }
}

/// Whether someone signs in as an account: no service, mailbox or drive.
fn person(account: &AccountInfo) -> bool {
    account.active && !account.service && !account.shared && !account.drive && !account.removed
}

fn account(info: &AccountInfo) -> Account {
    Account { id: info.id.to_string(), name: info.display_name.clone(), address: info.address.clone() }
}

/// Whether kernoid's tenant is there and not deactivated.
pub(crate) async fn is_active(identity: &Identity, tenant: Uuid) -> Result<bool> {
    let found = async {
        let instance = identity.tenant_instance(tenant).await?;
        identity.tenant(instance, tenant).await
    };
    match found.await {
        Ok(tenant) => Ok(tenant.state.active),
        Err(kernoid_accounts::IdentityError::NotFound(_)) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The accounts of a provider that have been here: it lists nobody, so one can be added to a space from then on.
#[derive(Debug, Clone)]
pub(crate) struct Known(pub(crate) Db);

impl Known {
    /// Notes who signed in, if anything is new. What the provider does not say this time – an app's token has no name –
    /// stays as it was.
    async fn seen(&self, organisation: &str, who: &Principal) -> Result<Account> {
        let one = tables::accounts().at([organisation, who.subject.as_str()]);
        let before = self.0.get(one).await?;
        let (mut name, mut address) = (None, None);
        if let Some(row) = &before {
            (name, address) = (row.get::<Option<String>>("name")?, row.get::<Option<String>>("address")?);
        }
        let new_name = who.name.as_deref().map(|name| name.trim().chars().take(NAME).collect::<String>());
        let new_name = new_name.filter(|new| !new.is_empty()).or_else(|| name.clone());
        let new_address = who.email.as_deref().map(str::to_lowercase).filter(|new| new.len() <= ADDRESS);
        let new_address = new_address.or_else(|| address.clone());
        if before.is_none() || new_name != name || new_address != address {
            if let Some(mine) = &new_address {
                // The provider says now that it is this account's: whoever had it before has it no more.
                let had = tables::accounts().by("address").when(is("organisation", organisation));
                let changes = Changes::new().set("address", None::<String>);
                self.0.change_all(had.when(is("address", mine.as_str())), changes).await?;
            }
            let row = Object::new()
                .set("organisation", organisation)
                .set("account", who.subject.as_str())
                .set("name", new_name.clone())
                .set("address", new_address.clone());
            self.0.put(tables::accounts(), row).await?;
        }
        Ok(told(who.subject.clone(), new_name, new_address))
    }

    /// By an address the provider has checked – or by the account's id, which is never taken for an address.
    async fn find(&self, organisation: &str, address: &str) -> Result<Option<Account>> {
        let row = if address.contains('@') {
            let of = tables::accounts().by("address").when(is("organisation", organisation));
            self.0.find(of.when(is("address", address.to_lowercase()))).await?.into_iter().next()
        } else {
            self.0.get(tables::accounts().at([organisation, address])).await?
        };
        row.map(|row| Ok(told(row.get("account")?, row.get("name")?, row.get("address")?))).transpose()
    }
}

fn told(id: String, name: Option<String>, address: Option<String>) -> Account {
    let address = address.unwrap_or_else(|| id.clone());
    Account { name: name.unwrap_or_else(|| address.clone()), id, address }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn principal(subject: &str, name: Option<&str>, email: Option<&str>) -> Principal {
        let claims = serde_json::json!({
            "subject": subject, "tenant": null, "roles": [], "name": name, "email": email, "session": null,
        });
        serde_json::from_value(claims).unwrap()
    }

    #[tokio::test]
    async fn accounts_of_a_provider_are_known_once_they_were_here() {
        let db = Db::from(kernoid_db::memory::Memory::new());
        db.migrate(tables::part()).await.unwrap();
        let known = Known(db);
        assert_eq!(known.find(ALL, "ben@one.example").await.unwrap(), None);
        let ben = known.seen(ALL, &principal("b", Some("Ben"), Some("Ben@One.example"))).await.unwrap();
        assert_eq!((ben.name.as_str(), ben.address.as_str()), ("Ben", "ben@one.example"));
        // A token says less; nothing is forgotten.
        assert_eq!(known.seen(ALL, &principal("b", None, None)).await.unwrap(), ben);
        assert_eq!(known.find(ALL, "BEN@one.example").await.unwrap(), Some(ben));
        assert_eq!(known.find("other", "ben@one.example").await.unwrap(), None);

        // The address goes to another account: the first is found by its id only.
        known.seen(ALL, &principal("c", Some("Cleo"), Some("ben@one.example"))).await.unwrap();
        assert_eq!(known.find(ALL, "ben@one.example").await.unwrap().unwrap().id, "c");
        let ben = known.find(ALL, "b").await.unwrap().unwrap();
        assert_eq!((ben.name.as_str(), ben.address.as_str()), ("Ben", "b"));
        // An id that looks like an address is none.
        known.seen(ALL, &principal("ada@one.example", None, None)).await.unwrap();
        assert_eq!(known.find(ALL, "ada@one.example").await.unwrap(), None);
    }
}
