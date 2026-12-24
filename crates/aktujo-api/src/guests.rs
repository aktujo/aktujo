// SPDX-License-Identifier: AGPL-3.0-or-later
//! Guest links, served (`docs/rfc/0008-visibility.md`, section 8): pages made here, without scripts, under
//! `/g/<id>/<secret>` – what a link shows, a form for its password, and its files. Nothing else is served: no API,
//! no web app. The program serves them on an address of its own (`aktujo serve --guests`), which may face the
//! internet; OPEN: TLS – put a proxy that terminates it in front.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    middleware,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use kernoid_codec::percent;
use kernoid_config::{
    ForwardedHeaders,
    serve::{
        forwarded,
        gate::{self, Bodies, Gate},
        listener::{self, Connections, IDLE},
        shutdown_signal,
    },
};
use kernoid_markup::xml::escape;
use serde::Deserialize;

use aktujo_sdk::{GuestError, GuestView, Workspace};

/// What every guest page may load: nothing but itself, its own style and its own files.
const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src 'self'; frame-src 'self'; \
                      form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

/// The most connections open at the guests' address, which may face the internet: in all, and of one address – more
/// than a browser opens. A proxy in front has every guest's connections, so for the addresses in [`PROXIES`] only the
/// total counts.
const TOTAL: usize = 1000;
const PER_ADDRESS: usize = 100;
/// What one address may ask: so many requests a second after so many at once – guessing a password is slow, opening a
/// link with many files is not.
const REQUESTS: u32 = 10;
const BURST: u32 = 200;
/// The only body a guest sends is a password; an answer may have to fetch a file from the relay first.
const BODIES: Bodies = Bodies { most: 16 * 1024, memory: 4 * 1024 * 1024, timeout: Duration::from_secs(120) };
/// This machine and private networks, where a proxy is; the address it names in `X-Forwarded-For` is the guest's.
const PROXIES: [&str; 5] = ["127.0.0.0/8", "::1/128", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"];

type Shared = Arc<Mutex<Workspace>>;

/// The password, or its proof, given with a request.
#[derive(Debug, Default, Deserialize)]
struct Given {
    /// The proof of the password, as the page of the link puts it into its addresses.
    #[serde(default)]
    p: Option<String>,
}

/// The password typed into the form.
#[derive(Debug, Deserialize)]
struct Typed {
    password: String,
}

fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"referrer\" content=\"no-referrer\"><meta name=\"robots\" content=\"noindex\">\
         <title>{title}</title><style>\
         body{{font-family:system-ui,sans-serif;max-width:46rem;margin:2rem auto;padding:0 1rem;line-height:1.5}}\
         h1{{font-size:1.4rem}} ul{{padding-left:1.2rem}} small{{color:#666}}\
         input,button{{font:inherit;padding:.3rem .5rem}}\
         </style></head><body>{body}<p><small>Shared with aktujo.</small></p></body></html>",
        title = escape(title),
    );
    let mut response = (status, Html(html)).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

fn refused(error: GuestError, id: &str, secret: &str, wrong: bool) -> Response {
    match error {
        GuestError::Password => {
            let note = if wrong { "<p>That password is not right.</p>" } else { "" };
            page(
                StatusCode::UNAUTHORIZED,
                "Password",
                &format!(
                    "<h1>This link has a password</h1>{note}<form method=\"post\" action=\"/g/{id}/{secret}\">\
                     <label>Password <input type=\"password\" name=\"password\" autofocus required></label> \
                     <button>Open</button></form>",
                    id = escape(id),
                    secret = escape(secret),
                ),
            )
        }
        GuestError::Expired(day) => {
            page(StatusCode::GONE, "Expired", &format!("<h1>This link expired on {}</h1>", escape(&day)))
        }
        GuestError::Gone => {
            page(StatusCode::NOT_FOUND, "Not found", "<h1>This link does not exist or no longer works</h1>")
        }
        GuestError::App(_) => page(StatusCode::INTERNAL_SERVER_ERROR, "Error", "<h1>Something went wrong</h1>"),
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MiB", b as f64 / f64::from(1 << 20)),
        b if b >= 1 << 10 => format!("{:.0} KiB", b as f64 / 1024.0),
        b => format!("{b} B"),
    }
}

fn shown(view: &GuestView, id: &str, secret: &str) -> Response {
    let proof = view
        .proof
        .as_deref()
        .map(|p| format!("?p={}", percent::encode(p, &percent::NOT_UNRESERVED)))
        .unwrap_or_default();
    let mut body = format!("<h1>{}</h1>", escape(&view.title));
    if view.documents.is_empty() {
        body.push_str("<p>Nothing here.</p>");
    }
    for (d, document) in view.documents.iter().enumerate() {
        if view.documents.len() > 1 {
            body.push_str(&format!("<h2>{}</h2>", escape(&document.title)));
        }
        body.push_str("<ul>");
        for (v, file) in document.files.iter().enumerate() {
            let address = format!("/g/{}/{}/{d}/{v}{proof}", escape(id), escape(secret));
            body.push_str(&format!(
                "<li><a href=\"{address}\">{}</a> <small>{}, {}</small></li>",
                escape(&file.name),
                escape(&file.media_type),
                size(file.size),
            ));
        }
        body.push_str("</ul>");
    }
    if !view.download {
        body.push_str("<p><small>The files can be viewed here, not downloaded.</small></p>");
    }
    page(StatusCode::OK, &view.title, &body)
}

async fn link(
    State(shared): State<Shared>,
    Path((id, secret)): Path<(String, String)>,
    Query(given): Query<Given>,
) -> Response {
    let answer = tokio::task::spawn_blocking({
        let (id, secret) = (id.clone(), secret.clone());
        move || shared.lock().unwrap_or_else(|p| p.into_inner()).guest(&id, &secret, given.p.as_deref())
    })
    .await;
    match answer {
        Ok(Ok(view)) => shown(&view, &id, &secret),
        Ok(Err(error)) => refused(error, &id, &secret, false),
        Err(_) => refused(GuestError::Gone, &id, &secret, false),
    }
}

async fn unlock(
    State(shared): State<Shared>,
    Path((id, secret)): Path<(String, String)>,
    Form(typed): Form<Typed>,
) -> Response {
    let answer = tokio::task::spawn_blocking({
        let (id, secret) = (id.clone(), secret.clone());
        move || shared.lock().unwrap_or_else(|p| p.into_inner()).guest(&id, &secret, Some(&typed.password))
    })
    .await;
    match answer {
        Ok(Ok(view)) => shown(&view, &id, &secret),
        Ok(Err(error)) => refused(error, &id, &secret, true),
        Err(_) => refused(GuestError::Gone, &id, &secret, false),
    }
}

async fn file(
    State(shared): State<Shared>,
    Path((id, secret, document, version)): Path<(String, String, usize, usize)>,
    Query(given): Query<Given>,
) -> Response {
    let answer = tokio::task::spawn_blocking({
        let (id, secret) = (id.clone(), secret.clone());
        move || {
            shared.lock().unwrap_or_else(|p| p.into_inner()).guest_file(
                &id,
                &secret,
                given.p.as_deref(),
                document,
                version,
            )
        }
    })
    .await;
    let (file, bytes, download) = match answer {
        Ok(Ok(found)) => found,
        Ok(Err(error)) => return refused(error, &id, &secret, false),
        Err(_) => return refused(GuestError::Gone, &id, &secret, false),
    };
    let name: String =
        file.name.chars().map(|c| if c.is_ascii_graphic() && c != '"' || c == ' ' { c } else { '_' }).collect();
    let disposition = if download { "attachment" } else { "inline" };
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    let media_type =
        HeaderValue::from_str(&file.media_type).unwrap_or(HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_TYPE, media_type);
    if let Ok(value) = HeaderValue::from_str(&format!("{disposition}; filename=\"{name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    // Shown, not run: a file of a guest link is never a page of this server.
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; sandbox"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    response
}

/// The pages of guest links of a workspace – and nothing else.
pub fn guest_routes(workspace: Arc<Mutex<Workspace>>) -> Router {
    Router::new()
        .route("/g/{id}/{secret}", get(link).post(unlock))
        .route("/g/{id}/{secret}/{document}/{version}", get(file))
        .fallback(|| async { page(StatusCode::NOT_FOUND, "Not found", "<h1>Nothing here</h1>") })
        .with_state(workspace)
}

/// Puts what one address may ask around the pages.
fn limited(app: Router) -> Router {
    let trusted_proxies = PROXIES.iter().map(|network| network.parse().expect("a network")).collect();
    let listener = forwarded::Listener { trusted_proxies, headers: ForwardedHeaders::XForwarded, tls: false };
    app.layer(middleware::from_fn_with_state(Arc::new(Gate::new(REQUESTS, BURST, BODIES)), gate::layer))
        .layer(middleware::from_fn_with_state(listener, forwarded::layer))
}

/// Serves the pages of guest links at `address`, until interrupted; `ready` is told the address.
pub async fn serve_guests(app: Router, address: SocketAddr, ready: impl FnOnce(SocketAddr)) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    ready(listener.local_addr()?);
    let proxies = PROXIES.iter().map(|network| network.parse().expect("a network")).collect();
    let limits = Connections { total: TOTAL, per_address: PER_ADDRESS, proxies, idle: IDLE };
    listener::serve_within(listener, None, limited(app), limits, shutdown_signal(), crate::GRACE).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use aktujo_sdk::{NewFile, Target};
    use axum::body::Body;
    use tower::ServiceExt;

    async fn get_page(router: &Router, path: &str) -> (StatusCode, String) {
        let request = axum::http::Request::get(path).body(Body::empty()).unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn an_address_is_held_to_its_requests_also_behind_a_proxy() {
        let router = limited(guest_routes(Arc::new(Mutex::new(Workspace::in_memory("laptop").unwrap()))));
        let ask = |guest: &'static str, body: usize| {
            let peer = axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 4711)));
            let request = axum::http::Request::post("/g/a/b")
                .header("x-forwarded-for", guest)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .extension(peer)
                .body(Body::from(format!("password={}", "x".repeat(body))))
                .unwrap();
            let router = router.clone();
            async move { router.oneshot(request).await.unwrap().status() }
        };
        assert_eq!(ask("192.0.2.1", BODIES.most).await, StatusCode::PAYLOAD_TOO_LARGE);
        let mut refused = false;
        for _ in 0..BURST * 2 {
            match ask("192.0.2.1", 1).await {
                StatusCode::NOT_FOUND => {}
                status => {
                    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
                    refused = true;
                    break;
                }
            }
        }
        assert!(refused);
        assert_eq!(ask("192.0.2.2", 1).await, StatusCode::NOT_FOUND, "another guest is not held to it");
    }

    #[tokio::test]
    async fn a_guest_sees_what_a_link_shows_and_nothing_else() {
        let mut workspace = Workspace::in_memory("laptop").unwrap();
        let space = workspace.found_space("Home").unwrap();
        let file = NewFile { name: "<Cert>.pdf", media_type: "application/pdf", bytes: b"%PDF cert" };
        let document = workspace.add_document(&space, file).unwrap().document;
        let target = Target::Document(document);
        let open = workspace.make_link(&space, &target, false, None, None, false).unwrap();
        let closed = workspace.make_link(&space, &target, false, None, Some("sesame"), true).unwrap();
        let router = guest_routes(Arc::new(Mutex::new(workspace)));

        let (status, html) = get_page(&router, &open.path()).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("&lt;Cert&gt;.pdf") && !html.contains("<Cert>"), "{html}");
        let (status, bytes) = get_page(&router, &format!("{}/0/0", open.path())).await;
        assert_eq!((status, bytes.as_str()), (StatusCode::OK, "%PDF cert"));

        assert_eq!(get_page(&router, &closed.path()).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(get_page(&router, &format!("{}/0/0", closed.path())).await.0, StatusCode::UNAUTHORIZED);
        let request = axum::http::Request::post(closed.path())
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("password=sesame"))
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let html =
            String::from_utf8(axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
        let address = html.split("href=\"").nth(1).unwrap().split('"').next().unwrap().replace("&amp;", "&");
        assert_eq!(get_page(&router, &address).await.0, StatusCode::OK);

        assert_eq!(get_page(&router, &format!("/g/{}/00", open.link.id)).await.0, StatusCode::NOT_FOUND);
        assert_eq!(get_page(&router, "/api/v1/status").await.0, StatusCode::NOT_FOUND);
    }
}
