//! One shared headless Chromium, launched lazily and relaunched if it dies.
//! Every request gets its own browser context (fresh cookies, cache and
//! headers), like `browser.new_context()` in the Python version.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, Mutex};
use tokio::time::{timeout, Instant};

use crate::cdp::{Connection, Event};

pub const NAV_TIMEOUT: Duration = Duration::from_secs(30);
/// Playwright's "networkidle": no requests in flight for this long.
const NETWORK_IDLE: Duration = Duration::from_millis(500);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Playwright's default viewport, which also sets the screenshot width.
const VIEWPORT: (u32, u32) = (1280, 720);

/// The flags Playwright 1.66 launches chrome-headless-shell with, so pages
/// render the same way they did under the Python service.
const CHROME_ARGS: &[&str] = &[
    "--disable-field-trial-config",
    "--disable-background-networking",
    "--disable-background-timer-throttling",
    "--disable-backgrounding-occluded-windows",
    "--disable-back-forward-cache",
    "--disable-breakpad",
    "--disable-component-extensions-with-background-pages",
    "--disable-component-update",
    "--no-default-browser-check",
    "--disable-default-apps",
    "--disable-dev-shm-usage",
    "--disable-extensions",
    "--disable-features=AvoidUnnecessaryBeforeUnloadCheckSync,DestroyProfileOnBrowserClose,HttpsUpgrades,HttpsFirstBalancedModeAutoEnable,LensOverlay,MediaRouter,PaintHolding,SuppressFullscreenFromUnfocusedView,ThirdPartyStoragePartitioning,AvoidCorsURLLoaderRestartOnRedirect,OptimizationHints,NetworkTimeServiceQuerying,AimEnabled,PreconnectToSearch",
    "--enable-features=CDPScreenshotNewSurface",
    "--allow-pre-commit-input",
    "--disable-hang-monitor",
    "--disable-ipc-flooding-protection",
    "--disable-popup-blocking",
    "--disable-prompt-on-repost",
    "--disable-renderer-backgrounding",
    "--force-color-profile=srgb",
    "--metrics-recording-only",
    "--no-first-run",
    "--password-store=basic",
    "--use-mock-keychain",
    "--no-service-autorun",
    "--disable-search-engine-choice-screen",
    "--enable-unsafe-swiftshader",
    "--disable-stack-profiler",
    "--disable-infobars",
    "--disable-sync",
    "--headless",
    "--hide-scrollbars",
    "--mute-audio",
    "--blink-settings=primaryHoverType=2,availableHoverTypes=2,primaryPointerType=4,availablePointerTypes=4",
    "--no-sandbox",
    "--no-startup-window",
    "--remote-debugging-port=0",
];

/// Finds the browser: $CHROME_PATH, else chrome-headless-shell (or chrome)
/// under $PLAYWRIGHT_BROWSERS_PATH (default /ms-playwright).
pub fn find_chrome() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("CHROME_PATH") {
        return Ok(PathBuf::from(p));
    }
    let root = std::env::var("PLAYWRIGHT_BROWSERS_PATH").unwrap_or_else(|_| "/ms-playwright".into());
    fn walk(dir: &Path, depth: u32) -> Option<PathBuf> {
        let entries = std::fs::read_dir(dir).ok()?;
        let mut dirs = vec![];
        for e in entries.flatten() {
            let p = e.path();
            match p.file_name().and_then(|n| n.to_str()) {
                Some("chrome-headless-shell") | Some("chrome") if p.is_file() => return Some(p),
                _ if p.is_dir() && depth > 0 => dirs.push(p),
                _ => {}
            }
        }
        dirs.sort();
        dirs.into_iter().find_map(|d| walk(&d, depth - 1))
    }
    walk(Path::new(&root), 3).ok_or_else(|| anyhow!("no Chromium found under {root}; set CHROME_PATH"))
}

pub struct Browser {
    conn: Arc<Connection>,
    _child: Child,
    _profile: tempfile::TempDir,
}

impl Browser {
    pub async fn launch(exe: &Path) -> Result<Self> {
        let profile = tempfile::Builder::new().prefix("simplz-chrome-").tempdir()?;
        let mut child = Command::new(exe)
            .args(CHROME_ARGS)
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {}", exe.display()))?;

        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let ws_url = timeout(LAUNCH_TIMEOUT, async {
            while let Some(line) = lines.next_line().await? {
                if let Some(url) = line.strip_prefix("DevTools listening on ") {
                    return Ok::<String, anyhow::Error>(url.trim().to_string());
                }
                tracing::debug!(target: "chrome", "{line}");
            }
            bail!("Chromium exited before opening the DevTools endpoint")
        })
        .await
        .map_err(|_| anyhow!("Chromium did not start within {LAUNCH_TIMEOUT:?}"))??;

        // Keep draining stderr so Chromium never blocks on a full pipe.
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(target: "chrome", "{line}");
            }
        });

        let conn = Connection::connect(&ws_url).await?;
        // ignore_https_errors=True on every context in the Python version.
        conn.send("Security.setIgnoreCertificateErrors", json!({ "ignore": true }), None).await?;
        tracing::info!("launched Chromium at {ws_url}");
        Ok(Self { conn, _child: child, _profile: profile })
    }

    pub fn is_alive(&self) -> bool {
        self.conn.is_alive()
    }

    pub async fn new_page(&self) -> Result<Page> {
        let conn = self.conn.clone();
        let ctx = conn.send("Target.createBrowserContext", json!({ "disposeOnDetach": true }), None).await?;
        let context_id = str_field(&ctx, "browserContextId")?;
        // From here on the guard disposes the context, whatever happens.
        let guard = ContextGuard { conn: conn.clone(), context_id, session_id: None };

        let target = conn
            .send(
                "Target.createTarget",
                json!({ "url": "about:blank", "browserContextId": guard.context_id }),
                None,
            )
            .await?;
        let target_id = str_field(&target, "targetId")?;
        let attached = conn
            .send("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None)
            .await?;
        let session_id = str_field(&attached, "sessionId")?;
        let events = conn.subscribe(&session_id);
        let mut guard = guard;
        guard.session_id = Some(session_id.clone());

        let page = Page { conn, session_id, frame_id: target_id, network_enabled: false, events, _guard: guard };
        let s = Some(page.session_id.as_str());
        tokio::try_join!(
            page.conn.send("Page.enable", json!({}), s),
            page.conn.send("Page.setLifecycleEventsEnabled", json!({ "enabled": true }), s),
            page.conn.send(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": VIEWPORT.0, "height": VIEWPORT.1, "deviceScaleFactor": 1, "mobile": false }),
                s,
            ),
        )?;
        Ok(page)
    }
}

/// Disposes the browser context when the page goes away, including when the
/// request is cancelled half way. Disposal runs in the background, so the
/// response does not wait for it.
struct ContextGuard {
    conn: Arc<Connection>,
    context_id: String,
    session_id: Option<String>,
}

impl Drop for ContextGuard {
    fn drop(&mut self) {
        if let Some(s) = &self.session_id {
            self.conn.unsubscribe(s);
        }
        let conn = self.conn.clone();
        let id = std::mem::take(&mut self.context_id);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = conn.send("Target.disposeBrowserContext", json!({ "browserContextId": id }), None).await;
            });
        }
    }
}

pub struct Page {
    conn: Arc<Connection>,
    session_id: String,
    frame_id: String,
    network_enabled: bool,
    events: mpsc::UnboundedReceiver<Event>,
    _guard: ContextGuard,
}

impl Page {
    async fn send(&self, method: &str, params: Value) -> Result<Value> {
        self.conn.send(method, params, Some(&self.session_id)).await
    }

    async fn enable_network(&mut self) -> Result<()> {
        if !self.network_enabled {
            self.send("Network.enable", json!({})).await?;
            self.network_enabled = true;
        }
        Ok(())
    }

    /// Sends this header with every request the page makes.
    pub async fn set_extra_http_headers(&mut self, headers: Value) -> Result<()> {
        self.enable_network().await?;
        self.send("Network.setExtraHTTPHeaders", json!({ "headers": headers })).await?;
        Ok(())
    }

    /// Replaces the document with `html` and waits for its load event, like
    /// Playwright's page.set_content.
    pub async fn set_content(&self, html: &str) -> Result<()> {
        let expr = format!(
            "(async (html) => {{
                document.open(); document.write(html); document.close();
                if (document.readyState !== 'complete')
                    await new Promise(r => window.addEventListener('load', r, {{ once: true }}));
            }})({})",
            serde_json::to_string(html)?
        );
        let res = timeout(
            NAV_TIMEOUT,
            self.send("Runtime.evaluate", json!({ "expression": expr, "awaitPromise": true, "returnByValue": true })),
        )
        .await
        .map_err(|_| anyhow!("set_content: timeout {}ms exceeded", NAV_TIMEOUT.as_millis()))??;
        if let Some(ex) = res.get("exceptionDetails") {
            bail!("set_content: {}", exception_text(ex));
        }
        Ok(())
    }

    /// Navigates and waits for the load event, then for the network to be
    /// idle (no requests for 500 ms), like goto() + wait_for_load_state("networkidle").
    ///
    /// Idleness is tracked the way Playwright does it, by counting in-flight
    /// requests, rather than with Chromium's own networkIdle lifecycle event,
    /// which is checked on a coarse timer and arrives ~0.5 s later.
    pub async fn goto(&mut self, url: &str) -> Result<()> {
        self.enable_network().await?;
        let nav = timeout(NAV_TIMEOUT, self.send("Page.navigate", json!({ "url": url })))
            .await
            .map_err(|_| anyhow!("goto: timeout {}ms exceeded navigating to {url}", NAV_TIMEOUT.as_millis()))??;
        if let Some(err) = nav.get("errorText").and_then(Value::as_str).filter(|e| !e.is_empty()) {
            bail!("goto: {err} at {url}");
        }
        let Some(loader_id) = nav.get("loaderId").and_then(Value::as_str).map(str::to_string) else {
            return Ok(()); // same-document navigation: nothing to wait for
        };

        let frame_id = self.frame_id.clone();
        let events = &mut self.events;
        let wait = async {
            let mut loaded = false;
            let mut inflight: HashSet<String> = HashSet::new();
            let mut quiet_since = Instant::now();
            loop {
                let idle_at = quiet_since + NETWORK_IDLE;
                let ev = tokio::select! {
                    ev = events.recv() => ev,
                    _ = tokio::time::sleep_until(idle_at), if loaded && inflight.is_empty() => {
                        return Ok::<(), anyhow::Error>(());
                    }
                };
                let Some(ev) = ev else { bail!("page closed while loading {url}") };
                let p = &ev.params;
                let request_id = || p["requestId"].as_str().unwrap_or_default().to_string();
                match ev.method.as_str() {
                    "Page.lifecycleEvent"
                        if p["name"] == "load" && p["frameId"] == frame_id.as_str() && p["loaderId"] == loader_id.as_str() =>
                    {
                        loaded = true
                    }
                    // A redirect reuses the request id, so it stays in flight.
                    "Network.requestWillBeSent" => {
                        inflight.insert(request_id());
                    }
                    "Network.loadingFinished" | "Network.loadingFailed" => {
                        if inflight.remove(&request_id()) && inflight.is_empty() {
                            quiet_since = Instant::now();
                        }
                    }
                    _ => {}
                }
            }
        };
        timeout(NAV_TIMEOUT * 2, wait)
            .await
            .map_err(|_| anyhow!("goto: timeout waiting for {url} to load and go network-idle"))?
    }

    /// A4, background graphics on, zero margins: Playwright's page.pdf(format="A4", print_background=True).
    pub async fn pdf(&self, landscape: bool) -> Result<Vec<u8>> {
        let res = self
            .send(
                "Page.printToPDF",
                json!({
                    "landscape": landscape,
                    "displayHeaderFooter": false,
                    "printBackground": true,
                    "scale": 1,
                    "paperWidth": 8.27,
                    "paperHeight": 11.7,
                    "marginTop": 0, "marginBottom": 0, "marginLeft": 0, "marginRight": 0,
                    "pageRanges": "",
                    "preferCSSPageSize": false,
                    "generateTaggedPDF": false,
                    "generateDocumentOutline": false,
                }),
            )
            .await?;
        decode_data(&res)
    }

    /// PNG of the whole page, not just the viewport.
    pub async fn screenshot_full_page(&self) -> Result<Vec<u8>> {
        // Same measurement as Playwright's fullPage screenshots.
        let size = self
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": "(() => { const b = document.body || document.documentElement, d = document.documentElement;
                        return {
                          w: Math.max(b.scrollWidth, d.scrollWidth, b.offsetWidth, d.offsetWidth, b.clientWidth, d.clientWidth),
                          h: Math.max(b.scrollHeight, d.scrollHeight, b.offsetHeight, d.offsetHeight, b.clientHeight, d.clientHeight) }; })()",
                    "returnByValue": true,
                }),
            )
            .await?;
        let v = &size["result"]["value"];
        let (w, h) = (v["w"].as_f64().unwrap_or(VIEWPORT.0 as f64), v["h"].as_f64().unwrap_or(VIEWPORT.1 as f64));
        let res = self
            .send(
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "clip": { "x": 0, "y": 0, "width": w, "height": h, "scale": 1 },
                    "captureBeyondViewport": true,
                    "fromSurface": true,
                }),
            )
            .await?;
        decode_data(&res)
    }
}

fn str_field(v: &Value, key: &str) -> Result<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string).ok_or_else(|| anyhow!("CDP reply without {key}"))
}

fn decode_data(v: &Value) -> Result<Vec<u8>> {
    let data = v.get("data").and_then(Value::as_str).ok_or_else(|| anyhow!("CDP reply without data"))?;
    Ok(base64::engine::general_purpose::STANDARD.decode(data)?)
}

fn exception_text(ex: &Value) -> String {
    ex["exception"]["description"].as_str().or_else(|| ex["text"].as_str()).unwrap_or("script error").to_string()
}

/// Owns the shared browser: launches it on first use and again after a crash.
pub struct BrowserManager {
    exe: PathBuf,
    current: Mutex<Option<Arc<Browser>>>,
}

impl BrowserManager {
    pub fn new(exe: PathBuf) -> Self {
        Self { exe, current: Mutex::new(None) }
    }

    pub async fn get(&self) -> Result<Arc<Browser>> {
        let mut current = self.current.lock().await;
        if let Some(b) = current.as_ref().filter(|b| b.is_alive()) {
            return Ok(b.clone());
        }
        if current.take().is_some() {
            tracing::warn!("browser connection lost, relaunching");
        }
        let browser = Arc::new(Browser::launch(&self.exe).await?);
        *current = Some(browser.clone());
        Ok(browser)
    }

    pub async fn shutdown(&self) {
        self.current.lock().await.take();
    }
}
