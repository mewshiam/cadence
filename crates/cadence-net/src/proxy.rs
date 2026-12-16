//! The one HTTP client every media component (providers, artwork, radio, updates) must use.
//!
//! The client is built with the proxy as its only route: environment proxies (`HTTP_PROXY`,
//! `NO_PROXY`, …) are disabled explicitly and, while the proxy is enabled, no request can leave
//! the machine without passing through it. When the proxy cannot be reached the request fails
//! with [`Error::Proxy`]; the client never retries the same URL directly. TeamSpeak traffic does
//! not use this crate at all (see `cadence-ts3`), and the dashboard only listens locally.

use std::error::Error as _;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use cadence_core::{Error, ProxySettings, ProxyStatus, Result, Settings};
use tokio::sync::watch;
use url::Url;

/// Endpoint used to probe the proxy; a 204 response is all that is needed.
pub const PROBE_URL: &str = "https://www.gstatic.com/generate_204";
/// Default `User-Agent` for media requests; providers override it where a service expects a browser.
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36 Cadence/0.2";

/// Shared proxy health, published to the dashboard and consulted by the playback engine.
#[derive(Clone)]
pub struct ProxyMonitor {
    state: Arc<watch::Sender<ProxyStatus>>,
}

impl ProxyMonitor {
    fn new(status: ProxyStatus) -> Self {
        Self {
            state: Arc::new(watch::Sender::new(status)),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<ProxyStatus> {
        self.state.subscribe()
    }

    pub fn get(&self) -> ProxyStatus {
        self.state.borrow().clone()
    }

    /// The proxy settings changed: describe the new route until it has been probed.
    fn reconfigured(&self, settings: &ProxySettings) {
        self.state.send_modify(|status| {
            status.enabled = settings.enabled;
            status.endpoint = settings.endpoint.clone();
            status.protocol = settings.protocol.as_str().to_string();
            status.ok = !settings.enabled;
            status.message = if settings.enabled {
                "settings changed, proxy not checked yet".into()
            } else {
                "proxy disabled in settings: media connects directly".into()
            };
            status.latency_ms = None;
            status.last_checked = None;
            status.consecutive_failures = 0;
        });
    }

    fn record_success(&self, latency_ms: Option<u128>) {
        self.state.send_modify(|status| {
            status.ok = true;
            status.message = "proxy reachable".into();
            status.latency_ms = latency_ms.map(|v| v as u64);
            status.last_checked = Some(chrono::Utc::now());
            status.consecutive_failures = 0;
        });
    }

    fn record_failure(&self, message: impl Into<String>) {
        let message = message.into();
        self.state.send_modify(|status| {
            status.ok = false;
            status.consecutive_failures += 1;
            status.message = message.clone();
            status.last_checked = Some(chrono::Utc::now());
        });
        tracing::warn!(target: "cadence::proxy", consecutive_failures = self.state.borrow().consecutive_failures, "{message}");
    }
}

/// An HTTP client together with the proxy settings it was built for. Both are replaced
/// together, so a request never mixes a client with settings it was not built for.
struct Route {
    http: reqwest::Client,
    settings: ProxySettings,
}

/// Build the HTTP client for a proxy configuration.
fn build_http(settings: &ProxySettings) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        // Never consult HTTP_PROXY / HTTPS_PROXY / NO_PROXY / system settings.
        .no_proxy()
        .connect_timeout(Duration::from_secs(15))
        // Cuts connections that stop delivering data (media downloads have no total timeout).
        .read_timeout(Duration::from_secs(30))
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if let Err(e) = crate::ssrf::check_url_literal(attempt.url()) {
                attempt.error(e.to_string())
            } else {
                attempt.follow()
            }
        }));
    if settings.enabled {
        let proxy_url = settings.proxy_url()?;
        let proxy = reqwest::Proxy::all(&proxy_url).map_err(|e| {
            Error::Proxy(format!(
                "invalid proxy configuration `{}`: {e}",
                redact(&proxy_url)
            ))
        })?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|e| Error::Proxy(format!("cannot create the media HTTP client: {e}")))
}

/// HTTP client whose only route is the configured proxy.
///
/// The route can be replaced at runtime with [`Self::reconfigure`]; every clone of the client
/// (providers, cache, artwork, radio, updates) then uses the new proxy for the requests that
/// start afterwards.
#[derive(Clone)]
pub struct MediaHttpClient {
    route: Arc<RwLock<Route>>,
    monitor: ProxyMonitor,
    max_attempts: u32,
    probe_url: Url,
    ssrf_check: bool,
}

impl MediaHttpClient {
    /// Build the client from the proxy settings. Schemes: `socks5h` resolves names on the proxy
    /// (remote DNS), `socks5` resolves locally; `http`/`https` proxies support basic authentication.
    pub fn new(settings: &ProxySettings) -> Result<Self> {
        let http = build_http(settings)?;
        let status = ProxyStatus {
            enabled: settings.enabled,
            endpoint: settings.endpoint.clone(),
            protocol: settings.protocol.as_str().to_string(),
            ok: !settings.enabled,
            message: if settings.enabled {
                "not checked yet".into()
            } else {
                "proxy disabled in settings: media connects directly".into()
            },
            latency_ms: None,
            last_checked: None,
            consecutive_failures: 0,
        };
        if !settings.enabled {
            tracing::warn!(target: "cadence::proxy", "proxy disabled: media requests will connect directly (explicit setting)");
        }
        Ok(Self {
            route: Arc::new(RwLock::new(Route {
                http,
                settings: settings.clone(),
            })),
            monitor: ProxyMonitor::new(status),
            max_attempts: 3,
            probe_url: Url::parse(PROBE_URL).expect("constant URL"),
            ssrf_check: true,
        })
    }

    /// Switch to other proxy settings with immediate effect. A download that is already running
    /// finishes on the route it started with; nothing else is rebuilt, so the change costs no
    /// restart. An invalid configuration is rejected and the current route stays in use.
    pub fn reconfigure(&self, settings: &ProxySettings) -> Result<()> {
        let http = build_http(settings)?;
        let mut route = self
            .route
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *route = Route {
            http,
            settings: settings.clone(),
        };
        drop(route);
        self.monitor.reconfigured(settings);
        if settings.enabled {
            tracing::info!(target: "cadence::proxy", "media route switched to {}", self.route_description());
        } else {
            tracing::warn!(target: "cadence::proxy", "proxy disabled: media requests will connect directly (explicit setting)");
        }
        Ok(())
    }

    /// The client and settings of the current route. Requests work on this copy, so the lock is
    /// never held while one is running.
    fn route(&self) -> (reqwest::Client, ProxySettings) {
        let route = self
            .route
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (route.http.clone(), route.settings.clone())
    }

    /// Client for the proxy section of the runtime settings.
    pub fn from_settings(settings: &Settings) -> Result<Self> {
        Self::new(&settings.proxy)
    }

    pub fn with_max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = attempts.max(1);
        self
    }

    /// Replace the probe endpoint (tests point it at a local server).
    pub fn with_probe_url(mut self, url: Url) -> Self {
        self.probe_url = url;
        self
    }

    /// Skip the private-address check so tests can talk to servers on loopback.
    #[cfg(feature = "test-utils")]
    #[doc(hidden)]
    pub fn without_ssrf_check(mut self) -> Self {
        self.ssrf_check = false;
        self
    }

    pub fn monitor(&self) -> ProxyMonitor {
        self.monitor.clone()
    }

    pub fn settings(&self) -> ProxySettings {
        self.route().1
    }

    /// Human-readable route description shown in the dashboard ("SOCKS5 127.0.0.1:10808, remote DNS").
    pub fn route_description(&self) -> String {
        let settings = self.settings();
        if !settings.enabled {
            return "direct (proxy disabled)".into();
        }
        format!(
            "{} {}{}",
            settings.protocol.as_str().to_uppercase(),
            settings.endpoint,
            if settings.remote_dns {
                ", remote DNS"
            } else {
                ""
            }
        )
    }

    /// `GET` a checked URL, following the retry policy.
    pub async fn get(&self, url: &Url) -> Result<reqwest::Response> {
        self.request(reqwest::Method::GET, url, &[]).await
    }

    pub async fn get_with_headers(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
    ) -> Result<reqwest::Response> {
        self.request(reqwest::Method::GET, url, headers).await
    }

    pub async fn post_json(
        &self,
        url: &Url,
        body: &serde_json::Value,
        headers: &[(&str, &str)],
    ) -> Result<reqwest::Response> {
        self.request_full(url, |request| request.post(url.clone()).json(body), headers)
            .await
    }

    pub async fn request(
        &self,
        method: reqwest::Method,
        url: &Url,
        headers: &[(&str, &str)],
    ) -> Result<reqwest::Response> {
        self.request_full(
            url,
            |request| request.request(method.clone(), url.clone()),
            headers,
        )
        .await
    }

    /// Send a request, retrying transient failures with the configured interval.
    async fn request_full(
        &self,
        url: &Url,
        build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
        headers: &[(&str, &str)],
    ) -> Result<reqwest::Response> {
        let (http, settings) = self.route();
        if self.ssrf_check {
            crate::ssrf::check_url(url, settings.enabled && settings.remote_dns).await?;
        }
        let mut last_error = None;
        for attempt in 1..=self.max_attempts {
            let started = Instant::now();
            let mut builder = build(&http).timeout(Duration::from_secs(30));
            for (name, value) in headers {
                builder = builder.header(*name, *value);
            }
            match builder.send().await {
                Ok(response) => {
                    let status = response.status();
                    if status == reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED {
                        let message = format!(
                            "the proxy at {} requires authentication that was not accepted",
                            settings.endpoint
                        );
                        self.monitor.record_failure(message.clone());
                        return Err(Error::Proxy(message));
                    }
                    if status.is_server_error()
                        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
                        || status == reqwest::StatusCode::REQUEST_TIMEOUT
                    {
                        last_error = Some(Error::Network(format!(
                            "{} responded {}",
                            redact(url.as_ref()),
                            status
                        )));
                        if attempt < self.max_attempts {
                            tokio::time::sleep(retry_delay(&settings)).await;
                            continue;
                        }
                        return Err(last_error.unwrap());
                    }
                    if settings.enabled {
                        self.monitor
                            .record_success(Some(started.elapsed().as_millis()));
                    }
                    return Ok(response);
                }
                Err(e) => {
                    let error = self.classify(&e, url);
                    if attempt < self.max_attempts && !matches!(error, Error::Proxy(_)) {
                        last_error = Some(error);
                        tokio::time::sleep(retry_delay(&settings)).await;
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| Error::Network("request failed".into())))
    }

    /// Turn a reqwest error into a clear proxy or network error and update the shared status.
    fn classify(&self, e: &reqwest::Error, url: &Url) -> Error {
        let detail = e
            .source()
            .map(|s| s.to_string())
            .unwrap_or_else(|| e.to_string());
        if e.is_timeout() {
            let message = format!(
                "request through the proxy timed out after {} s ({}): {detail}",
                30,
                redact(url.as_ref())
            );
            self.monitor.record_failure(message.clone());
            return Error::Proxy(message);
        }
        let settings = self.settings();
        if e.is_connect() && settings.enabled {
            let message = format!(
                "cannot reach the {} proxy at {}: {detail}. Media playback is paused until the proxy is available; \
                 Cadence never connects directly while a proxy is configured",
                settings.protocol.as_str(), settings.endpoint
            );
            self.monitor.record_failure(message.clone());
            return Error::Proxy(message);
        }
        Error::Network(format!(
            "request to {} failed: {detail}",
            redact(url.as_ref())
        ))
    }

    /// Start a long download (a whole audio file) through the proxy route.
    ///
    /// Unlike [`Self::get_with_headers`] the request has no total timeout, because media files of
    /// several minutes are expected; a connection that stops delivering data is cut by the
    /// client's read timeout instead. There are no automatic retries: a partly consumed body
    /// cannot be replayed, so the caller restarts the whole download.
    pub async fn open_stream(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
    ) -> Result<reqwest::Response> {
        let (http, settings) = self.route();
        if self.ssrf_check {
            crate::ssrf::check_url(url, settings.enabled && settings.remote_dns).await?;
        }
        let started = Instant::now();
        let mut builder = http.get(url.clone());
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let response = builder.send().await.map_err(|e| self.classify(&e, url))?;
        let status = response.status();
        if status == reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED {
            let message = format!(
                "the proxy at {} requires authentication that was not accepted",
                settings.endpoint
            );
            self.monitor.record_failure(message.clone());
            return Err(Error::Proxy(message));
        }
        if !status.is_success() {
            return Err(Error::Network(format!(
                "{} responded {}",
                redact(url.as_ref()),
                status
            )));
        }
        if settings.enabled {
            self.monitor
                .record_success(Some(started.elapsed().as_millis()));
        }
        Ok(response)
    }

    /// Download a whole (small) resource such as artwork or a playlist.
    pub async fn bytes(&self, url: &Url, headers: &[(&str, &str)]) -> Result<bytes::Bytes> {
        let response = self.get_with_headers(url, headers).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::Network(format!(
                "{} responded {}",
                redact(url.as_ref()),
                status
            )));
        }
        let limit = 32 * 1024 * 1024;
        if let Some(length) = response.content_length() {
            if length > limit as u64 {
                return Err(Error::InvalidInput("response is larger than 32 MiB".into()));
            }
        }
        let mut stream = response.bytes_stream();
        let mut buffer = bytes::BytesMut::new();
        while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
            let chunk = chunk.map_err(|e| Error::Network(format!("download interrupted: {e}")))?;
            buffer.extend_from_slice(&chunk);
            if buffer.len() > limit {
                return Err(Error::InvalidInput("response is larger than 32 MiB".into()));
            }
        }
        Ok(buffer.freeze())
    }

    /// Probe the proxy with a small request and publish the result.
    pub async fn test_proxy(&self) -> ProxyStatus {
        let (http, settings) = self.route();
        if !settings.enabled {
            let mut status = self.monitor.get();
            status.ok = true;
            status.message = "proxy disabled: media connects directly".into();
            status.latency_ms = None;
            status.last_checked = Some(chrono::Utc::now());
            return status;
        }
        let started = Instant::now();
        match http
            .get(self.probe_url.clone())
            .timeout(Duration::from_secs(15))
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => {
                let latency = started.elapsed().as_millis();
                self.monitor.record_success(Some(latency));
                let mut status = self.monitor.get();
                status.message = format!("proxy reachable, {} ms", latency);
                status
            }
            Ok(response) => {
                let message = format!(
                    "proxy answered with HTTP {} for the probe request",
                    response.status()
                );
                self.monitor.record_failure(message.clone());
                self.monitor.get()
            }
            Err(e) => {
                let _ = self.classify(&e, &self.probe_url);
                self.monitor.get()
            }
        }
    }
}

fn retry_delay(settings: &ProxySettings) -> Duration {
    Duration::from_secs(settings.retry_seconds.max(1))
}

/// Remove userinfo and long query strings from a URL before it appears in logs or error messages.
pub fn redact(url: &str) -> String {
    match Url::parse(url) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            let mut text = parsed.to_string();
            if let Some(query) = parsed.query() {
                if query.len() > 24 {
                    text = text.replace(query, &format!("{}…", &query[..12]));
                }
            }
            text
        }
        Err(_) => url.chars().take(96).collect(),
    }
}
