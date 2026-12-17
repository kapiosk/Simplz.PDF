//! Simplz.PDF: HTML or a URL in, PDF or PNG out, rendered by headless Chromium.
//! A Rust port of the FastAPI/Playwright service with the same HTTP contract.

mod browser;
mod cdp;

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use browser::{BrowserManager, Page};

type AppState = Arc<BrowserManager>;

// --- errors -----------------------------------------------------------------

/// Error bodies match FastAPI's: {"detail": ...}.
#[derive(Debug)]
struct ApiError(StatusCode, Value);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "detail": self.1 }))).into_response()
    }
}

fn internal(route: &str, e: anyhow::Error) -> ApiError {
    tracing::error!("Error in {route}: {e:#}");
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, Value::String(format!("{e:#}")))
}

fn missing_data_url() -> ApiError {
    ApiError(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!([{ "type": "missing", "loc": ["query", "dataUrl"], "msg": "Field required", "input": null }]),
    )
}

// --- request parsing --------------------------------------------------------

/// Pydantic's lax boolean parsing, which FastAPI applies to `landscape: bool = Header(False)`.
fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
        "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
        _ => None,
    }
}

fn landscape_header(headers: &HeaderMap) -> Result<bool, ApiError> {
    let Some(raw) = headers.get("landscape") else { return Ok(false) };
    let s = raw.to_str().unwrap_or_default();
    parse_bool(s).ok_or_else(|| {
        ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!([{
                "type": "bool_parsing", "loc": ["header", "landscape"],
                "msg": "Input should be a valid boolean, unable to interpret input", "input": s,
            }]),
        )
    })
}

/// The Authorization header's value, forwarded to the target as `Bearer <value>`.
fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .map(|v| format!("Bearer {v}"))
}

fn data_url(q: &HashMap<String, String>) -> Result<&str, ApiError> {
    match q.get("dataUrl") {
        None => Err(missing_data_url()),
        Some(u) if u.is_empty() => Err(ApiError(StatusCode::BAD_REQUEST, json!("Missing dataUrl parameter"))),
        Some(u) => Ok(u),
    }
}

fn inline(body: Vec<u8>, media_type: &'static str, filename: &str) -> Response {
    (
        [
            (header::CONTENT_TYPE, media_type.to_string()),
            (header::CONTENT_DISPOSITION, format!("inline; filename=\"{filename}\"")),
        ],
        body,
    )
        .into_response()
}

// --- rendering --------------------------------------------------------------

async fn render_html(state: &AppState, html: &str) -> anyhow::Result<Vec<u8>> {
    let page = state.get().await?.new_page().await?;
    page.set_content(html).await?;
    page.pdf(false).await
}

async fn open_url(state: &AppState, url: &str, auth: Option<String>) -> anyhow::Result<Page> {
    let mut page = state.get().await?.new_page().await?;
    if let Some(auth) = auth {
        page.set_extra_http_headers(json!({ "Authorization": auth })).await?;
    }
    page.goto(url).await?;
    Ok(page)
}

// --- handlers ---------------------------------------------------------------

async fn index() -> &'static str {
    "PostMe! PDF!!"
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn test_pdf(State(state): State<AppState>) -> Result<Response, ApiError> {
    let pdf = render_html(&state, "<p>Test</p>").await.map_err(|e| internal("/Test", e))?;
    Ok(inline(pdf, "application/pdf", "test.pdf"))
}

async fn pdf_from_html(State(state): State<AppState>, body: Bytes) -> Result<Response, ApiError> {
    let html = std::str::from_utf8(&body).map_err(|e| internal("/PDF", anyhow::anyhow!("body is not valid UTF-8: {e}")))?;
    let pdf = render_html(&state, html).await.map_err(|e| internal("/PDF", e))?;
    Ok(inline(pdf, "application/pdf", "document.pdf"))
}

async fn pdf_from_url(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let url = data_url(&q)?;
    let landscape = landscape_header(&headers)?;
    let pdf = async {
        let page = open_url(&state, url, bearer(&headers)).await?;
        page.pdf(landscape).await
    }
    .await
    .map_err(|e| internal("/PDFURL", e))?;
    Ok(inline(pdf, "application/pdf", "document.pdf"))
}

async fn image_from_url(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let url = data_url(&q)?;
    let png = async {
        let page = open_url(&state, url, bearer(&headers)).await?;
        page.screenshot_full_page().await
    }
    .await
    .map_err(|e| internal("/PDFToImage", e))?;
    Ok(inline(png, "image/png", "screenshot.png"))
}

fn app(state: AppState) -> Router {
    let max_body = std::env::var("MAX_BODY_BYTES").ok().and_then(|v| v.parse().ok()).unwrap_or(256 << 20);
    Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .route("/Test", get(test_pdf))
        .route("/PDF", post(pdf_from_html))
        .route("/PDFURL", get(pdf_from_url))
        .route("/PDFToImage", get(image_from_url))
        .fallback(|| async { ApiError(StatusCode::NOT_FOUND, json!("Not Found")) })
        .method_not_allowed_fallback(|| async { ApiError(StatusCode::METHOD_NOT_ALLOWED, json!("Method Not Allowed")) })
        .layer(DefaultBodyLimit::max(max_body))
        .with_state(state)
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! { _ = ctrl_c => {}, _ = term.recv() => {} }
    }
    #[cfg(not(unix))]
    let _ = ctrl_c.await;
}

/// `simplz-pdf --self-test`: launch Chromium and print a PDF, then exit.
/// The Docker build runs it to prove the image can render.
async fn self_test(state: AppState) -> anyhow::Result<()> {
    let pdf = render_html(&state, "<p>Test</p>").await?;
    anyhow::ensure!(pdf.starts_with(b"%PDF-"), "self-test did not produce a PDF");
    println!("self-test ok: {} byte PDF", pdf.len());
    state.shutdown().await;
    Ok(())
}

fn port() -> String {
    std::env::var("PORT").unwrap_or_else(|_| "5501".into())
}

/// `simplz-pdf --healthcheck`: GET /health on the running service and exit 0
/// if it answers {"status":"ok"}, 1 otherwise. The image's HEALTHCHECK runs
/// it, since the image has no curl, wget or Python.
async fn healthcheck(addr: &str) -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let check = async {
        let mut conn = tokio::net::TcpStream::connect(addr).await?;
        // HTTP/1.0: the server closes the connection after the response.
        conn.write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n").await?;
        let mut resp = Vec::new();
        conn.read_to_end(&mut resp).await?;
        Ok::<_, anyhow::Error>(String::from_utf8_lossy(&resp).into_owned())
    };
    let resp = tokio::time::timeout(std::time::Duration::from_secs(3), check)
        .await
        .map_err(|_| anyhow::anyhow!("no answer from {addr} within 3s"))??;
    let status = resp.lines().next().unwrap_or_default();
    anyhow::ensure!(status.split_whitespace().nth(1) == Some("200"), "unhealthy: {status}");
    anyhow::ensure!(resp.contains(r#""status":"ok""#), "unhealthy: unexpected body");
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().any(|a| a == "--healthcheck") {
        return healthcheck(&format!("127.0.0.1:{}", port())).await;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let state: AppState = Arc::new(BrowserManager::new(browser::find_chrome()?));

    if std::env::args().any(|a| a == "--self-test") {
        return self_test(state).await;
    }

    // Start Chromium now rather than on the first request; a failure here is
    // not fatal, the first request will try again.
    let warm = state.clone();
    tokio::spawn(async move {
        if let Err(e) = warm.get().await {
            tracing::error!("could not pre-launch Chromium: {e:#}");
        }
    });

    let addr = format!(
        "{}:{}",
        std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".into()),
        port()
    );
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("listening on {addr}");
    axum::serve(listener, app(state.clone())).with_graceful_shutdown(shutdown_signal()).await?;
    state.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_booleans_like_pydantic() {
        for t in ["true", "True", "TRUE", "1", "yes", "on", "t", "y"] {
            assert_eq!(parse_bool(t), Some(true), "{t}");
        }
        for f in ["false", "False", "0", "no", "off", "f", "n"] {
            assert_eq!(parse_bool(f), Some(false), "{f}");
        }
        for bad in ["", "sideways", "2", "truee"] {
            assert_eq!(parse_bool(bad), None, "{bad}");
        }
    }

    #[test]
    fn landscape_defaults_to_false_and_rejects_garbage() {
        let mut h = HeaderMap::new();
        assert!(!landscape_header(&h).unwrap());
        h.insert("landscape", "yes".parse().unwrap());
        assert!(landscape_header(&h).unwrap());
        h.insert("landscape", "sideways".parse().unwrap());
        assert_eq!(landscape_header(&h).err().unwrap().0, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn bearer_only_for_non_empty_authorization() {
        let mut h = HeaderMap::new();
        assert_eq!(bearer(&h), None);
        h.insert(header::AUTHORIZATION, "".parse().unwrap());
        assert_eq!(bearer(&h), None);
        h.insert(header::AUTHORIZATION, "tok".parse().unwrap());
        assert_eq!(bearer(&h).as_deref(), Some("Bearer tok"));
    }

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        addr
    }

    #[tokio::test]
    async fn healthcheck_passes_against_the_service() {
        // /health never touches the browser, so no Chromium is needed here.
        let state = Arc::new(BrowserManager::new("/nonexistent/chrome".into()));
        let addr = serve(app(state)).await;
        healthcheck(&addr).await.unwrap();
    }

    #[tokio::test]
    async fn healthcheck_fails_on_wrong_status_or_body() {
        let not_found = serve(Router::new()).await;
        assert!(healthcheck(&not_found).await.is_err());
        let bad_body = serve(Router::new().route("/health", get(|| async { "nope" }))).await;
        assert!(healthcheck(&bad_body).await.is_err());
    }

    #[tokio::test]
    async fn healthcheck_fails_when_nothing_listens() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        assert!(healthcheck(&addr).await.is_err());
    }

    #[test]
    fn data_url_missing_vs_empty() {
        let mut q = HashMap::new();
        assert_eq!(data_url(&q).err().unwrap().0, StatusCode::UNPROCESSABLE_ENTITY);
        q.insert("dataUrl".to_string(), String::new());
        assert_eq!(data_url(&q).err().unwrap().0, StatusCode::BAD_REQUEST);
        q.insert("dataUrl".to_string(), "http://x".to_string());
        assert_eq!(data_url(&q).ok(), Some("http://x"));
    }
}
