// SPDX-License-Identifier: AGPL-3.0-or-later
//! The first setup of an empty server: its host, one organisation, its administrator – kernoid's `bootstrap`, run once
//! however often it is called.

use kernoid_accounts::{Address, DomainName, bootstrap::Bootstrap};

use crate::{Accounts, Result, ServerError, Settings, prepare};

/// Who changes are written by that the operator makes.
const OPERATOR: &str = "operator";

/// The first organisation of a server and its administrator.
#[derive(Debug, Clone)]
pub struct First {
    /// The organisation's name.
    pub organisation: String,
    /// The administrator's address; the organisation has its domain.
    pub administrator: String,
    /// Their name; the part of the address before the @, if not given.
    pub name: Option<String>,
}

/// What the first setup made.
#[derive(Debug, Clone)]
pub struct Made {
    /// Nothing was changed: it was there.
    pub created: bool,
    /// The link at which the administrator chooses a password, once – shown by the run that made it only.
    pub link: Option<String>,
}

/// Makes the tables and sets up what `first` says, for the host of `public_url`.
pub async fn set_up(settings: &Settings, first: First) -> Result<Made> {
    let Accounts::Kernoid(config) = &settings.accounts else { return Err(ServerError::Elsewhere) };
    let administrator = Address::parse(&first.administrator)?;
    let (local, domain) = administrator.as_str().split_once('@').unwrap_or_default();
    let domain = DomainName::parse(domain)?;
    let name = first.name.unwrap_or_else(|| local.to_owned());
    let host = settings.host();
    let wanted = Bootstrap {
        host: DomainName::parse(host)?,
        instance_name: host.to_owned(),
        domain,
        tenant_name: first.organisation,
        administrator,
        administrator_name: name,
        link: None,
        service: None,
    };
    let stores = prepare(config, &[]).await?;
    let done = stores.identity().bootstrap(wanted, OPERATOR).await?;
    let link = done.link.map(|link| link.url(&format!("{}/login", settings.public_url)));
    stores.db.close().await;
    Ok(Made { created: done.created, link })
}
