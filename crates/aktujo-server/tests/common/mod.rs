// SPDX-License-Identifier: AGPL-3.0-or-later
//! A server on a database of its own, for one test. `AKTUJO_TEST_POSTGRES` is the URL of a PostgreSQL in which
//! databases may be made; without it these tests do nothing.
#![allow(dead_code, reason = "each test program uses its part")]

use std::{path::PathBuf, time::Duration};

use aktujo_server::{First, Program, Server, Settings};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use kernoid_accounts::Address;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

pub const HOST: &str = "docs.example.org";
pub const PASSWORD: &str = "correct horse battery staple";

/// Where a server of a test keeps everything.
pub struct Place {
    postgres: String,
    database: String,
    pub folder: PathBuf,
}

impl Place {
    /// A new, empty place; `None` without a PostgreSQL.
    pub async fn new() -> Option<Place> {
        let Ok(postgres) = std::env::var("AKTUJO_TEST_POSTGRES") else {
            eprintln!("AKTUJO_TEST_POSTGRES is not set: not tested");
            return None;
        };
        let id = Uuid::new_v4().simple().to_string();
        let place = Place {
            database: format!("aktujo_{id}"),
            folder: std::env::temp_dir().join(format!("aktujo-server-{id}")),
            postgres,
        };
        std::fs::create_dir_all(&place.folder).unwrap();
        place.admin(&format!("CREATE DATABASE {}", place.database)).await;
        // The role the server works as owns nothing, as in earnest.
        place.admin(&format!("CREATE ROLE {} LOGIN PASSWORD 'test'", place.database)).await;
        Some(place)
    }

    async fn admin(&self, statement: &str) {
        let mut admin = PgConnection::connect(&self.postgres).await.unwrap();
        sqlx::query(AssertSqlSafe(statement.to_owned())).execute(&mut admin).await.unwrap();
        admin.close().await.unwrap();
    }

    /// A statement in the server's database, past the server.
    pub async fn execute(&self, statement: &str) -> u64 {
        let (server, _) = self.postgres.rsplit_once('/').unwrap();
        let mut owner = PgConnection::connect(&format!("{server}/{}", self.database)).await.unwrap();
        let done = sqlx::query(AssertSqlSafe(statement.to_owned())).execute(&mut owner).await.unwrap();
        owner.close().await.unwrap();
        done.rows_affected()
    }

    pub fn settings(&self) -> Settings {
        let (server, _) = self.postgres.rsplit_once('/').unwrap();
        let host = server.rsplit(['@', '/']).next().unwrap();
        let toml = format!(
            r#"
            public_url = "https://{HOST}"
            key_file = '{folder}/key'
            [kernoid.http]
            listen = "127.0.0.1:0"
            [kernoid.database]
            url = "postgres://{database}:test@{host}/{database}"
            migrate_url = "{server}/{database}"
            max_connections = 5
            [kernoid.blob]
            kind = "folder"
            path = '{folder}/originals'
            [kernoid.encryption]
            main_key = "{main}"
            "#,
            folder = self.folder.display(),
            database = self.database,
            main = "11".repeat(32),
        );
        Settings::read(&toml, vec![]).unwrap()
    }

    /// The server with its first organisation, whose administrator is `ada@one.example`.
    pub async fn server(&self) -> Running {
        self.server_with(Program::new()).await
    }

    /// The same, with a program built on it.
    pub async fn server_with(&self, program: Program) -> Running {
        let first =
            First { organisation: "One".into(), administrator: "ada@one.example".into(), name: Some("Ada".into()) };
        let made = aktujo_server::set_up(&self.settings(), first).await.unwrap();
        let running = self.start_with(program).await;
        if made.created {
            let identity = &running.server.kernoid().unwrap().state().identity;
            let ada = identity.account_by_address(&Address::parse("ada@one.example").unwrap()).await.unwrap().unwrap();
            identity.set_password(ada.id, PASSWORD, "test").await.unwrap();
        }
        running
    }

    pub async fn start(&self) -> Running {
        self.start_with(Program::new()).await
    }

    pub async fn start_with(&self, program: Program) -> Running {
        let server = Server::start_with(self.settings(), program.in_process(), CancellationToken::new()).await.unwrap();
        Running { app: server.router(), server }
    }

    /// Removes the database and the folder.
    pub async fn remove(self) {
        self.admin(&format!("DROP DATABASE {} WITH (FORCE)", self.database)).await;
        self.admin(&format!("DROP ROLE {}", self.database)).await;
        std::fs::remove_dir_all(&self.folder).unwrap();
    }
}

pub struct Running {
    pub server: Server,
    pub app: Router,
}

impl Running {
    /// Another organisation with an administrator, `<name>@<domain>`; its tenant.
    pub async fn organisation(&self, name: &str, domain: &str) -> Uuid {
        let identity = &self.server.kernoid().unwrap().state().identity;
        let instance = identity.instance_by_host(HOST).await.unwrap().unwrap().id;
        let tenant = identity.add_tenant(instance, name, "test").await.unwrap();
        let domain = kernoid_accounts::DomainName::parse(domain).unwrap();
        identity.add_tenant_domain(instance, tenant, &domain, "test").await.unwrap();
        identity.trust_tenant_domain(instance, tenant, &domain, "test").await.unwrap();
        tenant
    }

    /// An account; its id.
    pub async fn account(&self, tenant: Uuid, address: &str, name: &str) -> Uuid {
        let identity = &self.server.kernoid().unwrap().state().identity;
        let account = identity.add_account(tenant, &Address::parse(address).unwrap(), name, "test").await.unwrap();
        identity.set_password(account, PASSWORD, "test").await.unwrap();
        account
    }

    /// The tenant of the first organisation.
    pub async fn first(&self) -> Uuid {
        let identity = &self.server.kernoid().unwrap().state().identity;
        identity.account_by_address(&Address::parse("ada@one.example").unwrap()).await.unwrap().unwrap().tenant
    }

    /// Signs in with [`PASSWORD`]; the token.
    pub async fn sign_in(&self, address: &str) -> String {
        let body = json!({ "address": address, "password": PASSWORD });
        let (status, answer) = self.send("POST", "/v1/sessions", "", body).await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        answer["token"].as_str().unwrap().to_owned()
    }

    /// Sends JSON – none for `null` – with a token, or without for `""`.
    pub async fn send(&self, method: &str, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        let body = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
        let (status, answer) = self.send_bytes(method, path, token, "application/json", body).await;
        (status, serde_json::from_slice(&answer).unwrap_or(Value::Null))
    }

    pub async fn send_bytes(
        &self,
        method: &str,
        path: &str,
        token: &str,
        media_type: &str,
        body: Vec<u8>,
    ) -> (StatusCode, Vec<u8>) {
        let mut request = Request::builder().method(method).uri(path).header("host", HOST);
        request = request.header("content-type", media_type);
        if !token.is_empty() {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let answer = self.app.clone().oneshot(request.body(Body::from(body)).unwrap()).await.unwrap();
        let status = answer.status();
        (status, axum::body::to_bytes(answer.into_body(), usize::MAX).await.unwrap().to_vec())
    }
}

/// Runs what waits for a node where it may.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work).await.unwrap()
}

/// Deletes an account as an administrator does.
pub async fn delete(running: &Running, token: &str, account: &str) {
    let path = format!("/v1/accounts/{account}");
    let (status, answer) = running.send("PATCH", &path, token, json!({"active": false})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(running.send("DELETE", &path, token, Value::Null).await.0, StatusCode::NO_CONTENT);
}

pub async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    for _ in 0..300 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{what} did not happen in time");
}
