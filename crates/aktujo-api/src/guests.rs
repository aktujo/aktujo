// SPDX-License-Identifier: AGPL-3.0-or-later
//! Guest links, served (`docs/rfc/0008-visibility.md`, section 8): pages made here, without scripts, under
//! `/g/<id>/<secret>` – what a link shows, a form for its password, and its files. Nothing else is served: no API,
//! no web app. The program serves them on an address of its own (`aktujo serve --guests`), which may face the
//! internet; OPEN: TLS – put a proxy that terminates it in front.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Extension, Form, Router,
    extract::{FromRequestParts, Path, Query},
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    middleware,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use kernoid_codec::percent;
use kernoid_markup::xml::escape;
use kernoid_runtime::{
    ForwardedHeaders,
    serve::{
        forwarded,
        gate::{self, Bodies, Gate},
        listener::{self, Connections, IDLE},
        shutdown_signal,
    },
};
use serde::Deserialize;

use aktujo_service::{GuestError, GuestView, Pass, Workspace};

use crate::{Language, ranges::Wanted, shown_as};

/// What every guest page may load: nothing but itself, its own style and its own files.
const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src 'self'; frame-src 'self'; \
                      form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

/// What a file of a guest link may do: nothing.
const FILE_POLICY: &str = "default-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; sandbox";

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

/// How many wrong passwords one address may give for a link in [`WRONG_WITHIN`], and all together: whoever has a link
/// may mistype, not guess.
pub const WRONG_PER_ADDRESS: u32 = 10;
/// See [`WRONG_PER_ADDRESS`].
pub const WRONG_PER_LINK: u32 = 100;
/// See [`WRONG_PER_ADDRESS`].
pub const WRONG_WITHIN: Duration = Duration::from_secs(3600);

/// Counts the wrong passwords given for guest links. Asked with the workspace held, on a thread that may wait.
pub trait WrongPasswords: Send + Sync {
    /// How long until a password is taken again for `link` from `address`; `None`: it is taken now.
    fn wait(&self, link: &str, address: Option<IpAddr>) -> Option<Duration>;
    /// Counts one.
    fn count(&self, link: &str, address: Option<IpAddr>);
}

/// Counted in this process, until it ends – kernoid's limits count in a database, which one person's program does not
/// have for them.
#[derive(Debug, Default)]
struct Counted(Mutex<HashMap<(String, Option<IpAddr>), Wrong>>);

/// Since when, and how many.
type Wrong = (Instant, u32);

impl WrongPasswords for Counted {
    fn wait(&self, link: &str, address: Option<IpAddr>) -> Option<Duration> {
        let counts = self.0.lock().expect("no panic while held");
        let of = |address, most| {
            let (since, wrong) = counts.get(&(link.to_owned(), address))?;
            let left = WRONG_WITHIN.saturating_sub(since.elapsed());
            (*wrong >= most && !left.is_zero()).then_some(left)
        };
        of(None, WRONG_PER_LINK).max(address.and_then(|address| of(Some(address), WRONG_PER_ADDRESS)))
    }

    fn count(&self, link: &str, address: Option<IpAddr>) {
        let mut counts = self.0.lock().expect("no panic while held");
        // Only links whose secret was right are counted, and those that ended are forgotten: it stays small.
        counts.retain(|_, (since, _)| since.elapsed() < WRONG_WITHIN);
        for of in [None, address].into_iter().take(1 + usize::from(address.is_some())) {
            counts.entry((link.to_owned(), of)).or_insert((Instant::now(), 0)).1 += 1;
        }
    }
}

/// What whoever runs the server lets a guest link that does not allow downloading do with files that are neither PDFs nor
/// pictures. Those are shown in any case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum OtherFiles {
    /// They are not given, and the page says why.
    #[default]
    Refuse,
    /// They are downloaded: for them, the link does not keep guests from it.
    Download,
    /// They are shown as they are, without scripts. The guest's browser may connect to other servers a file names, and a
    /// file can look like a page of somebody else.
    Show,
}

impl std::str::FromStr for OtherFiles {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "refuse" => Ok(OtherFiles::Refuse),
            "download" => Ok(OtherFiles::Download),
            "show" => Ok(OtherFiles::Show),
            _ => Err("one of refuse, download, show"),
        }
    }
}

/// How a guest gets a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way<'a> {
    /// In the browser, as this media type.
    Shown(&'a str),
    /// To save, as this media type.
    Downloaded(&'a str),
    Refused,
}

impl<'a> Way<'a> {
    fn of(media_type: &'a str, download: bool, others: OtherFiles) -> Self {
        match (shown_as(media_type), others) {
            _ if download => Way::Downloaded(media_type),
            (Some(shown_as), _) => Way::Shown(shown_as),
            (None, OtherFiles::Refuse) => Way::Refused,
            (None, OtherFiles::Download) => Way::Downloaded(media_type),
            (None, OtherFiles::Show) => Way::Shown(media_type),
        }
    }
}

/// What the pages of guest links work with: an extension of each request.
#[derive(Clone)]
pub struct Guests {
    workspace: Arc<Mutex<Workspace>>,
    wrong: Arc<dyn WrongPasswords>,
    others: OtherFiles,
}

impl std::fmt::Debug for Guests {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guests").finish_non_exhaustive()
    }
}

impl Guests {
    /// The links of a workspace, and who counts wrong passwords.
    pub fn new(workspace: Arc<Mutex<Workspace>>, wrong: Arc<dyn WrongPasswords>) -> Self {
        Guests { workspace, wrong, others: OtherFiles::default() }
    }

    /// What links that do not allow downloading do with files that are neither PDFs nor pictures.
    pub fn other_files(mut self, others: OtherFiles) -> Self {
        self.others = others;
        self
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Guests {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Response> {
        parts.extensions.get::<Guests>().cloned().ok_or_else(|| refused(GuestError::Gone, false))
    }
}

/// What is given in an address.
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

/// The texts of the guests' pages that are there in every language of the interfaces (`aktujo-i18n`).
static TEXTS: LazyLock<Vec<(&str, HashMap<String, String>)>> = LazyLock::new(|| {
    let texts = |json| serde_json::from_str(json).expect("the texts are JSON");
    aktujo_i18n::LANGUAGES.iter().map(|(code, json)| (*code, texts(json))).collect()
});

/// A text in the language of the guest, English without it, and the language it is in.
fn text(language: &str, key: &str) -> (&'static str, &'static str) {
    let of = |(code, texts): &'static (&str, HashMap<String, String>)| Some((*code, texts.get(key)?.as_str()));
    TEXTS.iter().find(|(code, _)| *code == language).and_then(of).or_else(|| of(&TEXTS[0])).expect("a key of English")
}

/// The answer instead of a file that a link to view does not give.
fn not_shown(language: &str) -> Response {
    let ((code, title), (_, why)) = (text(language, "guest.notShown"), text(language, "guest.notShownWhy"));
    let body = format!("<div lang=\"{code}\"><h1>{}</h1><p>{}</p></div>", escape(title), escape(why));
    page(StatusCode::FORBIDDEN, title, &body)
}

fn refused(error: GuestError, wrong: bool) -> Response {
    match error {
        GuestError::Password => {
            let note = if wrong { "<p>That password is not right.</p>" } else { "" };
            page(
                StatusCode::UNAUTHORIZED,
                "Password",
                &format!(
                    "<h1>This link has a password</h1>{note}<form method=\"post\">\
                     <label>Password <input type=\"password\" name=\"password\" autofocus required></label> \
                     <button>Open</button></form>"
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

/// What a link shows; its files are beside its own address, wherever that is.
fn shown(view: &GuestView, secret: &str, language: &str, others: OtherFiles) -> Response {
    let proof = view
        .proof
        .as_deref()
        .map(|p| format!("?p={}", percent::encode(p, &percent::NOT_UNRESERVED)))
        .unwrap_or_default();
    let mut body = format!("<h1>{}</h1>", escape(&view.title));
    let mut other = false;
    if view.documents.is_empty() {
        body.push_str("<p>Nothing here.</p>");
    }
    for (d, document) in view.documents.iter().enumerate() {
        if view.documents.len() > 1 {
            body.push_str(&format!("<h2>{}</h2>", escape(&document.title)));
        }
        body.push_str("<ul>");
        for (v, file) in document.files.iter().enumerate() {
            let mut name = escape(&file.name).to_string();
            if Way::of(&file.media_type, view.download, others) != Way::Refused {
                name = format!("<a href=\"{}/{d}/{v}{proof}\">{name}</a>", escape(secret));
            }
            other |= !view.download && shown_as(&file.media_type).is_none();
            body.push_str(
                &format!("<li>{name} <small>{}, {}</small></li>", escape(&file.media_type), size(file.size),),
            );
        }
        body.push_str("</ul>");
    }
    if other {
        let key = match others {
            OtherFiles::Refuse => "guest.notShownWhy",
            OtherFiles::Download => "guest.othersDownloaded",
            OtherFiles::Show => "guest.othersShown",
        };
        let (code, why) = text(language, key);
        body.push_str(&format!("<p lang=\"{code}\">{}</p>", escape(why)));
    }
    if !view.download && !(other && others == OtherFiles::Download) {
        body.push_str("<p><small>The files can be viewed here, not downloaded.</small></p>");
    }
    page(StatusCode::OK, &view.title, &body)
}

/// Which link, by the names of the parts of its address – there may be others before them.
#[derive(Debug, Deserialize)]
struct Link {
    id: String,
    secret: String,
}

/// Which of its files.
#[derive(Debug, Deserialize)]
struct LinkFile {
    id: String,
    secret: String,
    document: usize,
    version: usize,
}

/// Why a password is not tried, or what the link says.
enum Refused {
    Wait(Duration),
    Link(GuestError),
}

impl Refused {
    fn page(self, wrong: bool) -> Response {
        match self {
            Refused::Link(error) => refused(error, wrong),
            Refused::Wait(wait) => {
                let minutes = wait.as_secs().div_ceil(60).max(1);
                let body = format!(
                    "<h1>Too many wrong passwords</h1><p>Try again in {minutes} minute{}.</p>",
                    if minutes == 1 { "" } else { "s" }
                );
                let mut response = page(StatusCode::TOO_MANY_REQUESTS, "Password", &body);
                response.headers_mut().insert(header::RETRY_AFTER, (minutes * 60).into());
                response
            }
        }
    }
}

/// Runs `look` on a thread that may wait for the workspace – again, if it needs something the relay of a server has to
/// send first ([`aktujo_service::fetching`]).
async fn looked<T: Send + 'static>(
    guests: Guests,
    look: impl Fn(&Guests, &Workspace) -> Result<T, Refused> + Send + 'static,
) -> Result<T, Refused> {
    let answer = tokio::task::spawn_blocking(move || {
        let lock = || guests.workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        aktujo_service::fetching(lock, |workspace| look(&guests, workspace))
    });
    answer.await.unwrap_or(Err(Refused::Link(GuestError::Gone)))
}

fn proof(given: &Given) -> Pass<'_> {
    given.p.as_deref().map_or(Pass::None, Pass::Proof)
}

async fn link(
    guests: Guests,
    Language(language): Language,
    Path(Link { id, secret }): Path<Link>,
    Query(given): Query<Given>,
) -> Response {
    let (at, others) = (secret.clone(), guests.others);
    let answer = looked(guests, move |_, w| w.guest(&id, &secret, proof(&given)).map_err(Refused::Link)).await;
    answer.map_or_else(|error| error.page(false), |view| shown(&view, &at, &language, others))
}

async fn unlock(
    guests: Guests,
    Language(language): Language,
    client: Option<Extension<forwarded::Client>>,
    Path(Link { id, secret }): Path<Link>,
    Form(typed): Form<Typed>,
) -> Response {
    let (address, at, others) = (client.map(|client| client.address), secret.clone(), guests.others);
    // The workspace is held until a wrong one is counted: guesses at once come one after another.
    let answer = looked(guests, move |guests, workspace| {
        if let Some(wait) = guests.wrong.wait(&id, address) {
            return Err(Refused::Wait(wait));
        }
        let answer = workspace.guest(&id, &secret, Pass::Password(&typed.password));
        if matches!(answer, Err(GuestError::Password)) {
            guests.wrong.count(&id, address);
        }
        answer.map_err(Refused::Link)
    });
    answer.await.map_or_else(|error| error.page(true), |view| shown(&view, &at, &language, others))
}

async fn file(
    guests: Guests,
    Language(language): Language,
    Path(LinkFile { id, secret, document, version }): Path<LinkFile>,
    Query(given): Query<Given>,
    asked: HeaderMap,
) -> Response {
    let (wanted, others) = (Wanted::of(&asked), guests.others);
    let answer = looked(guests, move |_, workspace| {
        let (file, download) =
            workspace.guest_original(&id, &secret, proof(&given), document, version).map_err(Refused::Link)?;
        if Way::of(&file.media_type, download, others) == Way::Refused {
            return Ok(None);
        }
        let found = wanted.find(workspace, &file).map_err(|error| Refused::Link(error.into()))?;
        Ok(Some((file, found, download)))
    });
    let (file, found, download) = match answer.await {
        Ok(Some(found)) => found,
        Ok(None) => return not_shown(&language),
        Err(error) => return error.page(false),
    };
    let name: String =
        file.name.chars().map(|c| if c.is_ascii_graphic() && c != '"' || c == ' ' { c } else { '_' }).collect();
    let (disposition, media_type) = match Way::of(&file.media_type, download, others) {
        Way::Shown(media_type) => ("inline", media_type),
        Way::Downloaded(media_type) => ("attachment", media_type),
        Way::Refused => return not_shown(&language),
    };
    let mut response = found.answer(&file);
    let headers = response.headers_mut();
    let media_type = HeaderValue::from_str(media_type).unwrap_or(HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_TYPE, media_type);
    if let Ok(value) = HeaderValue::from_str(&format!("{disposition}; filename=\"{name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    // Shown, not run: a file of a guest link is never a page of this server.
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(FILE_POLICY));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(header::X_DNS_PREFETCH_CONTROL, HeaderValue::from_static("off"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    response
}

/// The pages of guest links, below `/g`: each request brings its [`Guests`] in its extensions; without, there is no such
/// link.
pub fn guest_pages() -> Router {
    Router::new()
        .route("/g/{id}/{secret}", get(link).post(unlock))
        .route("/g/{id}/{secret}/{document}/{version}", get(file))
}

/// The pages of guest links of a workspace – and nothing else.
pub fn guest_routes(workspace: Arc<Mutex<Workspace>>) -> Router {
    guest_routes_with(workspace, OtherFiles::default())
}

/// As [`guest_routes`], with what links that do not allow downloading do with files that are neither PDFs nor pictures.
pub fn guest_routes_with(workspace: Arc<Mutex<Workspace>>, others: OtherFiles) -> Router {
    guest_pages()
        .fallback(|| async { page(StatusCode::NOT_FOUND, "Not found", "<h1>Nothing here</h1>") })
        .layer(Extension(Guests::new(workspace, Arc::new(Counted::default())).other_files(others)))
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
    use aktujo_service::{NewFile, Target};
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

    #[test]
    fn wrong_passwords_are_counted_by_address_and_in_all() {
        let counted = Counted::default();
        let guest = |n: u32| Some(IpAddr::from([192, 0, 2, u8::try_from(n).unwrap()]));
        for _ in 0..WRONG_PER_ADDRESS {
            assert_eq!(counted.wait("a", guest(1)), None);
            counted.count("a", guest(1));
        }
        assert!(counted.wait("a", guest(1)).is_some_and(|wait| wait <= WRONG_WITHIN));
        assert_eq!((counted.wait("a", guest(2)), counted.wait("b", guest(1))), (None, None));
        for n in 0..WRONG_PER_LINK - WRONG_PER_ADDRESS {
            counted.count("a", guest(2 + n % 50));
        }
        assert!(counted.wait("a", guest(99)).is_some() && counted.wait("a", None).is_some());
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

        let some = |path: String| {
            axum::http::Request::get(path).header(header::RANGE, "bytes=5-").body(Body::empty()).unwrap()
        };
        let response = router.clone().oneshot(some(format!("{}/0/0", open.path()))).await.unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 5-8/9");
        assert_eq!(&axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap()[..], b"cert");
        let response = router.clone().oneshot(some(format!("{}/0/0", closed.path()))).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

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
        // Beside the link's own address.
        let file = |address: &str| format!("/g/{}/{address}", closed.link.id);
        assert_eq!(get_page(&router, &file(&address)).await.0, StatusCode::OK);
        // The password itself is no proof of it: guessing in the address would not be counted.
        let guess = file(&address.replace(address.split_once("p=").unwrap().1, "sesame"));
        assert_eq!(get_page(&router, &guess).await.0, StatusCode::UNAUTHORIZED);

        assert_eq!(get_page(&router, &format!("/g/{}/00", open.link.id)).await.0, StatusCode::NOT_FOUND);
        assert_eq!(get_page(&router, "/api/v1/status").await.0, StatusCode::NOT_FOUND);
    }

    /// A file as a guest gets it: the status, the headers and the body.
    async fn get_file(router: &Router, path: &str, range: Option<&str>) -> (StatusCode, HeaderMap, String) {
        let mut request = axum::http::Request::get(path).header(header::ACCEPT_LANGUAGE, "de-AT,en;q=0.5");
        if let Some(range) = range {
            request = request.header(header::RANGE, range);
        }
        let response = router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn a_link_to_view_gives_only_pdfs_and_pictures() {
        let shown = [
            ("application/pdf", "application/pdf"),
            ("image/png", "image/png"),
            ("image/jpeg", "image/jpeg"),
            ("image/webp", "image/webp"),
            ("image/gif", "image/gif"),
            ("Image/PNG", "image/png"),
            ("image/png ; charset=utf-8", "image/png"),
            // A browser may take the last of several types: only the one found in the list is said.
            ("image/png;a=b, text/html", "image/png"),
        ];
        let kept = [
            "text/html",
            "TEXT/HTML; charset=utf-8",
            "application/xhtml+xml",
            "image/svg+xml",
            "Image/SVG+XML",
            "text/xml",
            "text/plain",
            "image/png, text/html",
            "image/",
            "application/octet-stream",
            "audio/mpeg",
            "no type",
        ];
        let mut workspace = Workspace::in_memory("laptop").unwrap();
        let space = workspace.found_space("Home").unwrap();
        let folder = workspace.make_folder(&space, "Shared", aktujo_service::Owner::Space, None).unwrap();
        let mut links = Vec::new();
        for media_type in kept.into_iter().chain(shown.iter().map(|(given, _)| *given)) {
            let bytes = format!("SECRET {media_type}");
            let file = NewFile { name: "file", media_type, bytes: bytes.as_bytes() };
            let document = workspace.add_document(&space, file).unwrap().document;
            workspace.file(&space, &document, &folder).unwrap();
            let target = Target::Document(document);
            let mut link =
                |exactly, download| workspace.make_link(&space, &target, exactly, None, None, download).unwrap().path();
            links.push((media_type, [link(false, false), link(true, false)], link(false, true)));
        }
        let folder = Target::Folder(folder);
        let folders = [false, true]
            .map(|exactly| workspace.make_link(&space, &folder, exactly, None, None, false).unwrap().path());
        let router = guest_routes(Arc::new(Mutex::new(workspace)));

        for (media_type, to_view, to_download) in &links {
            let said = shown.iter().find(|(given, _)| given == media_type).map(|(_, said)| *said);
            for (link, range) in
                to_view.iter().flat_map(|link| [None, Some("bytes=0-3"), Some("bytes=999-")].map(|range| (link, range)))
            {
                let (status, headers, body) = get_file(&router, &format!("{link}/0/0"), range).await;
                let at = format!("{media_type} {range:?}: {status} {headers:?} {body}");
                assert_eq!(headers["x-content-type-options"], "nosniff", "{at}");
                if let Some(said) = said {
                    assert!(status.is_success() || status == StatusCode::RANGE_NOT_SATISFIABLE, "{at}");
                    assert_eq!(headers[header::CONTENT_TYPE], said, "{at}");
                    assert!(headers[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with("inline"), "{at}");
                } else {
                    assert_eq!(status, StatusCode::FORBIDDEN, "{at}");
                    assert!(!body.contains("SECR") && !headers.contains_key(header::ETAG), "{at}");
                    assert!(body.contains("<div lang=\"de\"><h1>Diese Datei"), "{at}");
                }
            }
            // Where downloading is allowed every file is given, and never shown.
            let (status, headers, body) = get_file(&router, &format!("{to_download}/0/0"), None).await;
            assert_eq!((status, body), (StatusCode::OK, format!("SECRET {media_type}")));
            assert!(headers[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with("attachment"), "{media_type}");
            assert_eq!(headers["x-content-type-options"], "nosniff");
        }
        // The page of a link says so instead of leading there, in the language of the guest or in English.
        let (kept, picture) = (&links[0], links.last().unwrap());
        for (link, language, leads, said) in [
            (&kept.1[0], "de-AT", false, Some("<p lang=\"de\">Dieser Link")),
            (&kept.1[0], "fr", false, Some("<p lang=\"en\">This link")),
            (&kept.2, "de", true, None),
            (&picture.1[0], "de", true, None),
        ] {
            let request = axum::http::Request::get(link).header(header::ACCEPT_LANGUAGE, language);
            let response = router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let html = String::from_utf8(bytes.to_vec()).unwrap();
            assert_eq!(html.contains("<a href="), leads, "{html}");
            assert_eq!(html.contains("<p lang="), said.is_some(), "{html}");
            assert!(said.is_none_or(|said| html.contains(said)), "{html}");
        }
        // The same through a folder, as it is and as it was.
        for link in folders {
            let mut given = 0;
            for document in 0..links.len() {
                let (status, _, body) = get_file(&router, &format!("{link}/{document}/0"), None).await;
                given += usize::from(status == StatusCode::OK);
                assert_eq!(status == StatusCode::OK, body.starts_with("SECRET"), "{document}: {status} {body}");
            }
            assert_eq!(given, shown.len(), "{link}");
        }
    }

    #[tokio::test]
    async fn whoever_runs_the_server_says_what_becomes_of_other_files() {
        for (said, others) in
            [("download", OtherFiles::Download), ("show", OtherFiles::Show), ("refuse", OtherFiles::Refuse)]
        {
            assert_eq!(said.parse(), Ok(others));
        }
        for unknown in ["", "Show", "inline", "true"] {
            assert!(unknown.parse::<OtherFiles>().is_err(), "{unknown}");
        }
        assert_eq!(OtherFiles::default(), OtherFiles::Refuse);

        let mut workspace = Workspace::in_memory("laptop").unwrap();
        let space = workspace.found_space("Home").unwrap();
        let mut link = |name, media_type, download| {
            let file = NewFile { name, media_type, bytes: name.as_bytes() };
            let target = Target::Document(workspace.add_document(&space, file).unwrap().document);
            workspace.make_link(&space, &target, false, None, None, download).unwrap().path()
        };
        let (page, closed) = (link("page", "text/html", false), link("free", "text/html", true));
        let picture = link("picture", "image/PNG", false);
        let workspace = Arc::new(Mutex::new(workspace));
        for (others, given, note) in [
            (OtherFiles::Refuse, None, Some("Dieser Link erlaubt nur")),
            (OtherFiles::Download, Some("attachment"), Some("werden hier heruntergeladen")),
            (OtherFiles::Show, Some("inline"), Some("Gib darin nichts ein")),
        ] {
            let router = guest_routes_with(workspace.clone(), others);
            let cases = [
                (&page, given, note, "text/html"),
                (&closed, Some("attachment"), None, "text/html"),
                (&picture, Some("inline"), None, "image/png"),
            ];
            for (link, given, note, media_type) in cases {
                let (status, headers, _) = get_file(&router, &format!("{link}/0/0"), None).await;
                let at = format!("{others:?} {link} {status} {headers:?}");
                let Some(given) = given else {
                    assert_eq!(status, StatusCode::FORBIDDEN, "{at}");
                    continue;
                };
                assert_eq!(
                    (status, &headers[header::CONTENT_TYPE]),
                    (StatusCode::OK, &HeaderValue::from_static(media_type)),
                    "{at}"
                );
                assert!(headers[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with(given), "{at}");
                assert_eq!(headers[header::CONTENT_SECURITY_POLICY], FILE_POLICY, "{at}");
                assert_eq!(headers[header::REFERRER_POLICY], "no-referrer", "{at}");
                assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff", "{at}");
                let (_, _, html) = get_file(&router, link, None).await;
                assert!(html.contains("<a href="), "{html}");
                assert_eq!(html.contains("<p lang="), note.is_some(), "{html}");
                assert!(note.is_none_or(|note| html.contains(note)), "{html}");
            }
        }
    }
}
