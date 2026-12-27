// SPDX-License-Identifier: AGPL-3.0-or-later
//! A server whose accounts are at an OpenID provider: everything it keeps is in one folder, a file of SQLite and the
//! originals beside it. What kernoid's server does with accounts of its own – listening, bounds, sessions, cleaning up –
//! is put together here from kernoid's parts.

use std::{path::Path, sync::Arc, time::Duration};

use axum::{Router, http::StatusCode, middleware, response::Redirect, routing::get};
use kernoid_auth::{
    relying::RelyingParty,
    sessions::{self, DbSessions},
    web::Auth,
};
use kernoid_blob::objects::FolderObjects;
use kernoid_db::{Db, sqlite::SqliteDb};
use kernoid_platform::limits;
use kernoid_relay::Relay;
use kernoid_runtime::serve::{
    certificates::FileCertificates,
    forwarded,
    gate::{self, Bodies, Gate},
    https, listener,
};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use crate::{
    Result, ServerError,
    settings::{Http, Provided},
    signing_in::{AtProvider, Known},
    tables,
};

/// The file in the folder.
const FILE: &str = "aktujo.db";
/// The folder with the large originals beside it.
const ORIGINALS: &str = "originals";
/// How often sessions that ended and originals nothing needs are removed.
const CLEAN_UP: Duration = Duration::from_secs(5 * 60);
/// How long requests may still take once the server is told to stop.
const GRACE: Duration = Duration::from_secs(30);
/// What transfers no file: as kernoid's own server has it.
const QUICK: Bodies = Bodies { most: 2 * 1024 * 1024, memory: 64 * 1024 * 1024, timeout: Duration::from_secs(30) };
/// Requests of one address in a second, on average and at once.
const REQUESTS: (u32, u32) = (50, 1000);
/// Connections at once, in all and of one address.
const CONNECTIONS: (usize, usize) = (1000, 100);

/// The front of the server: who signs in, and what listens.
#[derive(Debug, Clone)]
pub(crate) struct Front {
    auth: Auth,
    role: Option<String>,
    db: Db,
    http: Http,
}

/// The folder with every table made, and where the large originals are.
pub(crate) async fn open(folder: &Path) -> Result<(SqliteDb, Arc<FolderObjects>)> {
    let failed = |error: &dyn std::fmt::Display| ServerError::Folder(folder.display().to_string(), error.to_string());
    let made = folder.to_owned();
    let objects = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&made)?;
        #[cfg(unix)]
        std::fs::set_permissions(&made, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        FolderObjects::open(&made.join(ORIGINALS)).map_err(std::io::Error::other)
    });
    let objects = objects.await?.map_err(|error| failed(&error))?;
    let sqlite = SqliteDb::open(folder.join(FILE)).await.map_err(|error| failed(&error))?;
    let db = Db::from(sqlite.clone());
    kernoid_relay::migrate(&db).await?;
    kernoid_relay::node::migrate(&db).await?;
    limits::migrate(&db).await.map_err(|error| failed(&error))?;
    sessions::migrate(&db).await?;
    db.migrate(tables::part()).await?;
    Ok((sqlite, Arc::new(objects)))
}

impl Front {
    pub(crate) fn new(settings: &Provided, public_url: &str, db: Db) -> Result<Self> {
        let relying = RelyingParty::new(settings.provider.relying(public_url)?)?;
        let auth =
            Auth::new(relying, Arc::new(DbSessions::new(db.clone()))).with_after_logout(format!("{public_url}/"));
        Ok(Front { auth, role: settings.provider.role.clone(), db, http: settings.http.clone() })
    }

    pub(crate) fn signing_in(&self) -> AtProvider {
        AtProvider { auth: self.auth.clone(), role: self.role.clone(), known: Known(self.db.clone()) }
    }

    /// Everything, in the bounds that kernoid's server has around a program.
    pub(crate) fn router(&self, home: &str, quick: Router, transfers: Router) -> Router {
        let gate = Gate::new(REQUESTS.0, REQUESTS.1, QUICK);
        let listener = forwarded::Listener {
            trusted_proxies: self.http.trusted_proxies.clone(),
            headers: self.http.forwarded_headers,
            tls: self.http.tls.is_some(),
        };
        let db = self.db.clone();
        let ready = async move || match db.count(tables::process().all(), 1).await {
            Ok(_) => (StatusCode::OK, "ok"),
            Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "the database does not answer"),
        };
        let home = home.to_owned();
        quick
            .merge(Auth::routes().with_state(self.auth.clone()))
            .route("/", get(async move || Redirect::temporary(&home)))
            .layer(middleware::from_fn_with_state(Arc::new(gate), gate::layer))
            .merge(transfers)
            .route("/healthz", get(async || "ok"))
            .route("/readyz", get(ready))
            .layer(middleware::from_fn_with_state(listener, forwarded::layer))
    }

    pub(crate) async fn serve(&self, app: Router, shutdown: CancellationToken) -> Result<()> {
        let tls = match &self.http.tls {
            Some(tls) => {
                let files = FileCertificates::load(&tls.certificate, &tls.key);
                let files = Arc::new(files.map_err(|error| ServerError::Listen(error.to_string()))?);
                tokio::spawn(files.clone().keep_fresh(shutdown.clone().cancelled_owned()));
                let config = https(|builder| Ok(builder.with_cert_resolver(files)));
                Some(TlsAcceptor::from(config.map_err(|error| ServerError::Listen(error.to_string()))?))
            }
            None => None,
        };
        let failed = |error: std::io::Error| ServerError::Listen(format!("{}: {error}", self.http.listen));
        let listener = TcpListener::bind(self.http.listen).await.map_err(failed)?;
        tracing::info!(address = %listener.local_addr().map_err(failed)?, tls = tls.is_some(), "listening");
        let connections = listener::Connections {
            total: CONNECTIONS.0,
            per_address: CONNECTIONS.1,
            proxies: self.http.trusted_proxies.clone(),
            ..listener::Connections::default()
        };
        let stop = shutdown.cancelled_owned();
        listener::serve_within(listener, tls, app, connections, stop, GRACE).await.map_err(failed)
    }

    /// Removes what is over, now and then, until `shutdown`.
    pub(crate) async fn clean_up(self, relay: Relay, shutdown: CancellationToken) {
        let sessions = DbSessions::new(self.db.clone());
        loop {
            for (what, removed) in [
                ("sessions that ended", sessions.clean_up().await),
                ("requests to join that nobody answered", relay.remove_expired_requests().await),
                ("originals that nothing needs", relay.remove_unneeded_objects().await),
            ] {
                match removed {
                    Ok(0) => {}
                    Ok(removed) => tracing::info!(removed, "{what} removed"),
                    Err(error) => tracing::warn!(%error, "{what} were not removed"),
                }
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(CLEAN_UP) => {}
            }
        }
    }
}
