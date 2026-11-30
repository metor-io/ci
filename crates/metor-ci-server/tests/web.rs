//! Serving the web GUI (plan 07 §5, D66).

mod common;

use common::*;
use metor_ci_server::config::WebAssets;
use metor_ci_server::testing::{TestServer, spawn_test_server, spawn_test_server_with};
use reqwest::Method;
use sqlx::PgPool;

const JS: &str = "/metor-ci-web-0123456789abcdef.js";

async fn fixture_server(pool: PgPool) -> TestServer {
    let dist = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/dist");
    spawn_test_server_with(pool, |c| c.web = WebAssets::Dir(dist.into())).await
}

async fn get(server: &TestServer, path: &str, headers: &[(&str, &str)]) -> Resp {
    call_with(&server.url, Method::GET, path, None, None, headers).await
}

fn header<'a>(r: &'a Resp, name: &str) -> &'a str {
    r.headers
        .get(name)
        .map_or("", |v| v.to_str().unwrap_or_default())
}

#[sqlx::test(migrations = false)]
async fn db_files_types_and_caching(pool: PgPool) {
    let server = fixture_server(pool).await;
    let cases = [
        ("/", "text/html; charset=utf-8", "no-cache"),
        ("/index.html", "text/html; charset=utf-8", "no-cache"),
        (
            JS,
            "text/javascript; charset=utf-8",
            "public, max-age=31536000, immutable",
        ),
        (
            "/metor-ci-web-0123456789abcdef.wasm",
            "application/wasm",
            "public, max-age=31536000, immutable",
        ),
        (
            "/fonts/inter-89abcdef.ttf",
            "font/ttf",
            "public, max-age=31536000, immutable",
        ),
        ("/favicon.ico", "image/x-icon", "no-cache"),
    ];
    for (path, ty, cache) in cases {
        let r = get(&server, path, &[]).await;
        assert_eq!(r.status, 200, "{path}");
        assert_eq!(header(&r, "content-type"), ty, "{path}");
        assert_eq!(header(&r, "cache-control"), cache, "{path}");
        assert_eq!(header(&r, "content-encoding"), "", "{path}");
    }
}

#[sqlx::test(migrations = false)]
async fn db_precompressed_siblings(pool: PgPool) {
    let server = fixture_server(pool).await;
    for (accept, encoding, body) in [
        ("gzip, br", "br", "br-bytes"),
        ("gzip", "gzip", "gz-bytes"),
        ("br;q=0, gzip", "gzip", "gz-bytes"),
        ("identity", "", "export default 1;\n"),
    ] {
        let r = get(&server, JS, &[("accept-encoding", accept)]).await;
        assert_eq!(r.status, 200, "{accept}");
        assert_eq!(header(&r, "content-encoding"), encoding, "{accept}");
        assert_eq!(header(&r, "content-type"), "text/javascript; charset=utf-8");
        assert_eq!(header(&r, "vary"), "accept-encoding");
        assert_eq!(r.body.as_str(), Some(body), "{accept}");
    }
}

#[sqlx::test(migrations = false)]
async fn db_spa_fallback_and_reserved_paths(pool: PgPool) {
    let server = fixture_server(pool).await;
    let index = get(&server, "/", &[]).await.body;
    for path in [
        "/projects/default/jobs/42",
        "/runners",
        "/settings/appearance",
    ] {
        let r = get(&server, path, &[]).await;
        assert_eq!((r.status, &r.body), (200, &index), "{path}");
        assert_eq!(header(&r, "cache-control"), "no-cache", "{path}");
    }
    for path in [
        "/missing.js",
        "/fonts/missing.ttf",
        "/metrics",
        "/api",
        "/api/v2/jobs",
    ] {
        assert_eq!(get(&server, path, &[]).await.status, 404, "{path}");
    }
    // Unknown API routes stay coded JSON errors.
    let r = get(&server, "/api/v1/nope", &[]).await;
    assert_eq!((r.status, r.code()), (404, "MCI-3004"));
    assert_eq!(header(&r, "content-type"), "application/json");
    let r = call(&server.url, Method::POST, "/", None, None).await;
    assert_eq!(r.status, 405);
}

/// Without the `web` feature the server explains how to get the GUI.
#[cfg(not(feature = "web"))]
#[sqlx::test(migrations = false)]
async fn db_not_built_page(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let r = get(&server, "/", &[]).await;
    assert_eq!(r.status, 200);
    assert!(header(&r, "content-type").starts_with("text/html"));
    assert!(r.body.as_str().unwrap().contains("just build-web"));
    assert_eq!(
        get(&server, "/projects/default/jobs/42", &[]).await.status,
        404
    );
    let r = get(&server, "/api/v1/nope", &[]).await;
    assert_eq!((r.status, r.code()), (404, "MCI-3004"));
}

/// The embedded bundle is whatever the build found; either way the API keeps its own 404s.
#[cfg(feature = "web")]
#[sqlx::test(migrations = false)]
async fn db_embedded_bundle_keeps_api_errors(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    assert_eq!(get(&server, "/", &[]).await.status, 200);
    let r = get(&server, "/api/v1/nope", &[]).await;
    assert_eq!((r.status, r.code()), (404, "MCI-3004"));
    // `METOR_CI_WEB_DIST=$PWD/crates/metor-ci-server/tests/fixtures/dist cargo nextest run
    // --features web` embeds the fixture bundle, so this checks embedding end to end.
    if option_env!("METOR_CI_WEB_DIST").is_some_and(|d| d.ends_with("tests/fixtures/dist")) {
        let r = get(&server, JS, &[("accept-encoding", "br")]).await;
        assert_eq!((r.status, header(&r, "content-encoding")), (200, "br"));
        let r = get(&server, "/projects/default/jobs/42", &[]).await;
        assert!(r.body.as_str().unwrap().contains("fixture"));
    }
}
