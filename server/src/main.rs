mod api;
mod crypto;
mod storage;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
use tower_http::compression::CompressionLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use crypto::{CryptoState, SharedCryptoState};
use storage::Storage;

/// Fallback admin HTML embedded in the binary, used when ui/dist is not found.
const FALLBACK_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head><meta charset="UTF-8"><title>Copywraith Admin</title></head>
<body style="font-family:sans-serif;text-align:center;padding:40px">
<h2>Copywraith Server</h2>
<p>The admin UI has not been built yet.</p>
<p>Run <code>cd server/ui && npm install && npm run build</code> to build it.</p>
<p><a href="/api/health">API Health Check</a></p>
</body>
</html>"#;

/// API documentation without third-party scripts running in the admin origin.
const SWAGGER_UI_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>Copywraith API Docs</title>
</head>
<body>
  <p>Download the <a href="/api-docs/openapi.json">OpenAPI specification</a>.</p>
</body>
</html>"#;

/// Bounds concurrent Argon2id derivations (64 MiB each) so a burst of stale
/// passwords cannot exhaust memory or CPU while still running off the async
/// workers.
pub const MAX_CONCURRENT_PASSWORD_CHECKS: usize = 2;

pub struct AppState {
    pub storage: Storage,
    pub crypto: SharedCryptoState,
    /// Serialises password setup and change-password operations.
    pub auth_op: tokio::sync::Mutex<()>,
    /// Limits simultaneous Argon2id derivations.
    pub password_checks: Arc<tokio::sync::Semaphore>,
}

impl AppState {
    pub fn new(storage: Storage, crypto: SharedCryptoState) -> Self {
        Self {
            storage,
            crypto,
            auth_op: tokio::sync::Mutex::new(()),
            password_checks: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_PASSWORD_CHECKS)),
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "copywraith_server=info,tower_http=debug".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let data_dir = std::env::var("COPYWRAITH_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("./data"));

    std::fs::create_dir_all(&data_dir)?;

    let storage = Storage::new(&data_dir)?;

    let crypto_state = CryptoState::load(&data_dir)?;
    if crypto_state.is_initialized() {
        tracing::info!("Password protection enabled (auth.json found)");
    } else {
        tracing::warn!("No password configured -- password setup required before use");
    }

    let state = Arc::new(AppState::new(storage, Mutex::new(crypto_state)));

    // Resolve UI dist directory: check env var, then common relative paths
    let ui_dir = resolve_ui_dir();
    let app = build_app(state, ui_dir.as_deref());

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(3742);

    let host: [u8; 4] = std::env::var("COPYWRAITH_HOST")
        .ok()
        .and_then(|h| h.parse::<std::net::Ipv4Addr>().ok().map(|ip| ip.octets()))
        .unwrap_or([127, 0, 0, 1]); // default to localhost-only

    let addr = SocketAddr::from((host, port));
    tracing::info!("Copywraith server listening on {}", addr);
    tracing::info!("Admin UI available at http://localhost:{}/", port);
    tracing::info!(
        "API docs available at http://localhost:{}/swagger-ui/ and http://localhost:{}/api-docs/openapi.json",
        port,
        port
    );

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

fn build_app(state: Arc<AppState>, ui_dir: Option<&std::path::Path>) -> Router {
    let router = Router::new()
        .route("/swagger-ui", get(swagger_ui))
        .route("/swagger-ui/", get(swagger_ui))
        .route("/api-docs/openapi.json", get(openapi_json))
        .nest("/api", api::router());

    let router = if let Some(dist_path) = ui_dir {
        tracing::info!("Serving admin UI from {}", dist_path.display());
        let index_file = dist_path.join("index.html");
        router.fallback_service(ServeDir::new(dist_path).fallback(ServeFile::new(index_file)))
    } else {
        tracing::warn!("Admin UI dist directory not found; serving fallback page");
        router.route("/", get(fallback_ui))
    };

    router
        .layer(compression_layer())
        .layer(TraceLayer::new_for_http().make_span_with(
            |request: &axum::http::Request<axum::body::Body>| {
                // Search queries can contain clipboard secrets.
                tracing::info_span!("http_request", method = %request.method(), path = request.uri().path())
            },
        ))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

/// The admin UI only loads its own bundled scripts, styles, fonts and images
/// (plus masked entry images exposed as blob: or data: URLs).
const ADMIN_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(ADMIN_CSP),
    );
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    response
}

/// Gzip for API and admin UI responses, negotiated per request.
///
/// Entry lists carry every text flavor in full and clients poll them, so they
/// are what this is for. Images (skipped by the default predicate) and file
/// blobs (`application/octet-stream`, often archives or PDFs of up to 64 MiB)
/// are usually already compressed, so gzipping them only costs CPU.
fn compression_layer() -> CompressionLayer<impl Predicate> {
    CompressionLayer::new().compress_when(
        DefaultPredicate::new().and(NotForContentType::const_new("application/octet-stream")),
    )
}

/// Try to find the built UI dist directory.
/// Checks: $COPYWRAITH_UI_DIR, then ./server/ui/dist, then ./ui/dist.
fn resolve_ui_dir() -> Option<PathBuf> {
    // Explicit env override
    if let Ok(dir) = std::env::var("COPYWRAITH_UI_DIR") {
        let p = PathBuf::from(dir);
        if p.join("index.html").exists() {
            return Some(p);
        }
    }

    // Running from repo root: cargo run -p copywraith-server
    let candidates = ["server/ui/dist", "ui/dist"];
    for candidate in &candidates {
        let p = PathBuf::from(candidate);
        if p.join("index.html").exists() {
            return Some(p);
        }
    }

    None
}

/// Fallback when the UI dist hasn't been built
async fn fallback_ui() -> axum::response::Html<&'static str> {
    axum::response::Html(FALLBACK_HTML)
}

/// OpenAPI specification in JSON format.
async fn openapi_json() -> axum::Json<utoipa::openapi::OpenApi> {
    axum::Json(api::openapi())
}

/// Swagger UI page (loads assets from unpkg CDN).
async fn swagger_ui() -> axum::response::Html<&'static str> {
    axum::response::Html(SWAGGER_UI_HTML)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use tower::ServiceExt;

    fn test_app() -> (tempfile::TempDir, Router) {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new(
            Storage::new(dir.path()).unwrap(),
            Mutex::new(CryptoState::load(dir.path()).unwrap()),
        ));
        (dir, build_app(state, None))
    }

    async fn content_encoding(accept_encoding: Option<&str>) -> Option<String> {
        let (_dir, app) = test_app();
        let mut request = Request::get("/api-docs/openapi.json");
        if let Some(value) = accept_encoding {
            request = request.header(header::ACCEPT_ENCODING, value);
        }

        let response = app
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response
            .headers()
            .get(header::CONTENT_ENCODING)
            .map(|value| value.to_str().unwrap().to_string())
    }

    #[tokio::test]
    async fn responses_carry_restrictive_security_headers() {
        let (_dir, app) = test_app();
        for path in ["/api/health", "/", "/api-docs/openapi.json"] {
            let response = app
                .clone()
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let headers = response.headers();
            let csp = headers
                .get("content-security-policy")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("");
            assert!(csp.contains("default-src 'self'"), "{path}: {csp}");
            assert!(csp.contains("script-src 'self'"), "{path}: {csp}");
            assert!(csp.contains("img-src 'self' data: blob:"), "{path}: {csp}");
            assert!(csp.contains("frame-ancestors 'none'"), "{path}: {csp}");
            assert!(csp.contains("object-src 'none'"), "{path}: {csp}");
            assert_eq!(
                headers
                    .get("x-content-type-options")
                    .and_then(|value| value.to_str().ok()),
                Some("nosniff"),
                "{path}"
            );
            assert_eq!(
                headers
                    .get("x-frame-options")
                    .and_then(|value| value.to_str().ok()),
                Some("DENY"),
                "{path}"
            );
            assert_eq!(
                headers
                    .get("referrer-policy")
                    .and_then(|value| value.to_str().ok()),
                Some("no-referrer"),
                "{path}"
            );
            assert_eq!(
                headers
                    .get("cross-origin-resource-policy")
                    .and_then(|value| value.to_str().ok()),
                Some("same-origin"),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn foreign_origin_cannot_read_api_responses() {
        let (_dir, app) = test_app();
        let response = app
            .oneshot(
                Request::get("/api/auth/status")
                    .header(header::ORIGIN, "https://attacker.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }

    #[tokio::test]
    async fn responses_are_gzipped_for_clients_that_accept_it() {
        assert_eq!(
            content_encoding(Some("gzip")).await.as_deref(),
            Some("gzip")
        );
    }

    #[tokio::test]
    async fn responses_stay_plain_for_clients_that_do_not() {
        assert_eq!(content_encoding(None).await, None);
    }

    #[tokio::test]
    async fn file_blobs_are_not_recompressed() {
        let app = Router::new()
            .route(
                "/blob",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/octet-stream")],
                        vec![b'x'; 4096],
                    )
                }),
            )
            .layer(compression_layer());

        let response = app
            .oneshot(
                Request::get("/blob")
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
    }
}
