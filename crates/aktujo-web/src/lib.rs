// SPDX-License-Identifier: AGPL-3.0-or-later
//! The web app of aktujo, built in: its page, scripts, styles and fonts, served from the binary with a
//! Content-Security-Policy that allows nothing from elsewhere. Around a router – the API's in `aktujo serve` –, it
//! answers every path that router does not know. It talks to aktujo through the API only.

use axum::{
    Router,
    http::{HeaderMap, Uri},
    response::Response,
};
use kernoid_embed::{Folder, Web};

/// The web app, built by `pnpm build` in `web/` of the repository into this crate (`web/` here) and embedded; a build
/// without it says so.
pub static WEB_APP: Folder = kernoid_embed::folder!("web");

/// `router` with the web app around it: every path it does not know is a file of the app or the app itself.
pub fn around<S: Clone + Send + Sync + 'static>(router: Router<S>) -> Router<S> {
    router.fallback(async |uri: Uri, headers: HeaderMap| answer("/", uri.path(), &headers))
}

/// How the built page names its own files, and what it says about where it is: replaced by where that really is.
const HERE: &str = "\"./";

/// What the web app may load: itself only – no script, style, font or connection elsewhere, no frames.
const POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// The page shown where the web app is not built into the binary.
const NO_WEB_APP: &str = "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>aktujo</title><h1>aktujo</h1>\
<p>The API runs at <code>/api/v1</code>, described at <code>/api/v1/openapi.json</code>. This build has no web app \
– run <code>pnpm build</code> in <code>web/</code> and build again.</p>";

/// The answer to a request for `path` below `base` – `/`, or a path that begins and ends with one – with its `headers`:
/// a file of the web app; any other path is the app itself, which routes by the address. The app finds the API below
/// the same base.
pub fn answer(base: &str, path: &str, headers: &HeaderMap) -> Response {
    let here = format!("\"{base}");
    Web::new(&WEB_APP, POLICY).not_built(NO_WEB_APP).page(|html| html.replace(HERE, &here)).answer(path, headers)
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
        routing::get,
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    async fn get_page(router: &Router, uri: &str) -> Response {
        router.clone().oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn the_page_knows_where_it_is() {
        if WEB_APP.get("index.html").is_none() {
            return;
        }
        for (base, path) in [("/", "spaces/x"), ("/aktujo/", "")] {
            let page = answer(base, path, &HeaderMap::new()).into_body().collect().await.unwrap().to_bytes();
            let page = String::from_utf8(page.to_vec()).unwrap();
            assert!(page.contains(&format!("content=\"{base}\"")), "{page}");
            assert!(page.contains(&format!("src=\"{base}assets/")) && !page.contains(HERE), "{page}");
        }
    }

    #[tokio::test]
    async fn the_router_first_then_the_app() {
        let router = around(Router::new().route("/api/v1/status", get(|| async { "ok" })));
        let api = get_page(&router, "/api/v1/status").await;
        assert_eq!(api.into_body().collect().await.unwrap().to_bytes(), "ok");
        for path in ["/", "/spaces/x/documents/y"] {
            let page = get_page(&router, path).await;
            assert_eq!(page.status(), 200);
            assert!(page.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/html"));
            assert_eq!(page.headers()[header::CONTENT_SECURITY_POLICY], POLICY);
            assert_eq!(page.headers()[header::CACHE_CONTROL], "no-cache");
        }
        if WEB_APP.get("index.html").is_some() {
            // A file of another build is not there; the page in its place would be taken for the script.
            assert_eq!(get_page(&router, "/assets/of-another-build.js").await.status(), StatusCode::NOT_FOUND);
        }
    }
}
