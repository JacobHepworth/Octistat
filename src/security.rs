use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, header};
use sha2::{Digest, Sha256};

use crate::sync::PlexPin;

pub const MIN_PASSWORD_LEN: usize = 12;
pub const LOGIN_MAX_FAILURES: u32 = 5;
pub const LOGIN_WINDOW: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieSecureMode {
    Auto,
    Always,
    Never,
}

impl CookieSecureMode {
    pub fn from_env(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("1" | "true" | "yes" | "always") => Self::Always,
            Some("0" | "false" | "no" | "never") => Self::Never,
            _ => Self::Auto,
        }
    }
}

#[derive(Clone, Default)]
pub struct LoginGuard {
    inner: Arc<Mutex<HashMap<String, AttemptWindow>>>,
}

#[derive(Clone)]
struct AttemptWindow {
    failures: u32,
    started: Instant,
}

impl LoginGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check(&self, key: &str) -> Result<(), u64> {
        let mut guard = self.inner.lock().expect("login guard poisoned");
        prune_expired(&mut guard);
        if let Some(window) = guard.get(key)
            && window.failures >= LOGIN_MAX_FAILURES
        {
            let retry = LOGIN_WINDOW
                .saturating_sub(window.started.elapsed())
                .as_secs()
                .max(1);
            return Err(retry);
        }
        Ok(())
    }

    pub fn record_failure(&self, key: &str) {
        let mut guard = self.inner.lock().expect("login guard poisoned");
        prune_expired(&mut guard);
        let window = guard.entry(key.to_string()).or_insert(AttemptWindow {
            failures: 0,
            started: Instant::now(),
        });
        if window.started.elapsed() >= LOGIN_WINDOW {
            window.failures = 0;
            window.started = Instant::now();
        }
        window.failures = window.failures.saturating_add(1);
    }

    pub fn record_success(&self, key: &str) {
        let mut guard = self.inner.lock().expect("login guard poisoned");
        guard.remove(key);
    }
}

/// How long somebody has to confirm a sign-in at plex.tv.
pub const PLEX_VISIT_LIFETIME: Duration = Duration::from_secs(15 * 60);
const PLEX_VISITS_PER_CLIENT: usize = 32;
const PLEX_VISITS: usize = 1024;

/// Sign-ins under way at plex.tv. Only the browser holding the key in its cookie can finish one,
/// and only once.
#[derive(Clone, Default)]
pub struct PlexVisits {
    inner: Arc<Mutex<HashMap<String, PlexVisit>>>,
}

struct PlexVisit {
    pin: PlexPin,
    client: String,
    started: Instant,
}

impl PlexVisits {
    /// Remembers a PIN under `key`. A client with too many open visits loses its oldest one.
    /// Returns false when there is no room left.
    pub fn insert(&self, key: &str, client: &str, pin: PlexPin) -> bool {
        let mut visits = self.inner.lock().expect("plex visits poisoned");
        visits.retain(|_, v| v.started.elapsed() < PLEX_VISIT_LIFETIME);
        if visits.values().filter(|v| v.client == client).count() >= PLEX_VISITS_PER_CLIENT {
            let oldest = visits
                .iter()
                .filter(|(_, v)| v.client == client)
                .min_by_key(|(_, v)| v.started)
                .map(|(key, _)| key.clone());
            oldest.and_then(|key| visits.remove(&key));
        }
        if visits.len() >= PLEX_VISITS {
            return false;
        }
        visits.insert(
            key.to_owned(),
            PlexVisit {
                pin,
                client: client.to_owned(),
                started: Instant::now(),
            },
        );
        true
    }

    pub fn take(&self, key: &str) -> Option<PlexPin> {
        let mut visits = self.inner.lock().expect("plex visits poisoned");
        visits
            .remove(key)
            .filter(|v| v.started.elapsed() < PLEX_VISIT_LIFETIME)
            .map(|v| v.pin)
    }
}

/// The address a browser used to open Octistat, without a path, if the request names a usable one.
pub fn public_origin(headers: &HeaderMap, https: bool, trust_proxy: bool) -> Option<String> {
    let host = trust_proxy
        .then(|| headers.get("x-forwarded-host"))
        .flatten()
        .or_else(|| headers.get(header::HOST))?
        .to_str()
        .ok()?
        .split(',')
        .next()?
        .trim();
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b"-._:[]".contains(&b);
    if host.is_empty() || !host.bytes().all(allowed) {
        return None;
    }
    Some(format!("{}://{host}", if https { "https" } else { "http" }))
}

fn prune_expired(guard: &mut HashMap<String, AttemptWindow>) {
    guard.retain(|_, window| window.started.elapsed() < LOGIN_WINDOW);
}

pub fn generate_setup_token() -> String {
    format!(
        "ocssetup_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub fn setup_token_matches(expected: &str, provided: Option<&str>) -> bool {
    let Some(provided) = provided.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    hash_token(expected) == hash_token(provided)
}

fn hash_token(raw: &str) -> [u8; 32] {
    Sha256::digest(raw.as_bytes()).into()
}

pub fn env_flag(name: &str) -> bool {
    matches!(
        std::env::var(name)
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

pub fn client_key(connect: Option<SocketAddr>, headers: &HeaderMap, trust_proxy: bool) -> String {
    if trust_proxy
        && let Some(forwarded) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|v| !v.is_empty())
    {
        return forwarded.to_string();
    }
    connect
        .map(|addr| addr.ip().to_string())
        .unwrap_or_else(|| "direct".to_string())
}

pub fn connect_addr(extensions: &axum::http::Extensions) -> Option<SocketAddr> {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| *addr)
}

pub fn request_is_https(headers: &HeaderMap, trust_proxy: bool) -> bool {
    if trust_proxy
        && let Some(proto) = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
    {
        return proto.eq_ignore_ascii_case("https");
    }
    false
}

pub fn cookie_should_be_secure(
    mode: CookieSecureMode,
    headers: &HeaderMap,
    trust_proxy: bool,
) -> bool {
    match mode {
        CookieSecureMode::Always => true,
        CookieSecureMode::Never => false,
        CookieSecureMode::Auto => request_is_https(headers, trust_proxy),
    }
}

pub fn validate_outbound_http_url(raw: &str) -> Result<reqwest::Url> {
    let parsed = reqwest::Url::parse(raw.trim())
        .map_err(|_| anyhow::anyhow!("URL must be a valid http or https address"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        bail!("URL must use http or https");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("URL must not include credentials");
    }
    let Some(host) = parsed.host_str() else {
        bail!("URL must include a host");
    };
    let host_l = host.to_ascii_lowercase();
    if matches!(
        host_l.as_str(),
        "metadata.google.internal" | "metadata.google.com" | "metadata"
    ) {
        bail!("URL host is not allowed");
    }
    if let Ok(ip) = host.parse::<IpAddr>()
        && is_blocked_metadata_ip(ip)
    {
        bail!("URL host is not allowed");
    }
    Ok(parsed)
}

/// Advice to add when a server at this address does not answer. Empty unless it is a loopback one,
/// which inside a container leads back to Octistat itself.
pub fn loopback_hint(raw: &str) -> &'static str {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return "";
    };
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_matches(['[', ']']);
    if host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
        ". If Octistat runs in Docker, localhost is its own container. Use the server's network address instead, such as http://192.168.1.10:8096"
    } else {
        ""
    }
}

fn is_blocked_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets == [169, 254, 169, 254] || octets == [169, 254, 170, 2]
        }
        IpAddr::V6(v6) => v6.segments() == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254],
    }
}

pub fn apply_security_headers(headers: &mut HeaderMap, https: bool) {
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ),
    );
    headers.insert(
        header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    if https {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_metadata_and_non_http_urls() {
        assert!(validate_outbound_http_url("http://192.168.1.10:8096").is_ok());
        assert!(validate_outbound_http_url("https://jellyfin.example").is_ok());
        assert!(validate_outbound_http_url("file:///etc/passwd").is_err());
        assert!(validate_outbound_http_url("http://169.254.169.254/latest").is_err());
        assert!(validate_outbound_http_url("http://metadata.google.internal/").is_err());
        assert!(validate_outbound_http_url("http://user:pass@jellyfin.local").is_err());
    }

    #[test]
    fn plex_visits_finish_once_and_make_room_for_the_same_client() {
        let visits = PlexVisits::default();
        let pin = |id| PlexPin {
            id,
            code: "code".into(),
        };
        assert!(visits.insert("other", "5.6.7.8", pin(0)));
        for n in 0..=PLEX_VISITS_PER_CLIENT {
            assert!(visits.insert(&format!("key{n}"), "1.2.3.4", pin(n as i64)));
        }
        assert!(visits.take("key0").is_none());
        assert_eq!(visits.take("key1").unwrap().id, 1);
        assert!(visits.take("key1").is_none());
        assert!(visits.take("other").is_some());
    }

    #[test]
    fn public_origin_trusts_forwarded_hosts_only_behind_a_proxy() {
        let mut headers = HeaderMap::new();
        assert!(public_origin(&headers, false, false).is_none());
        headers.insert("host", HeaderValue::from_static("nas.local:8097"));
        headers.insert(
            "x-forwarded-host",
            HeaderValue::from_static("stats.example"),
        );
        let origin = |https, proxy| public_origin(&headers, https, proxy).unwrap();
        assert_eq!(origin(false, false), "http://nas.local:8097");
        assert_eq!(origin(true, true), "https://stats.example");
        headers.insert("host", HeaderValue::from_static("evil.example/path?"));
        assert!(public_origin(&headers, false, false).is_none());
    }

    #[test]
    fn login_guard_locks_after_repeated_failures() {
        let guard = LoginGuard::new();
        for _ in 0..LOGIN_MAX_FAILURES {
            assert!(guard.check("1.2.3.4").is_ok());
            guard.record_failure("1.2.3.4");
        }
        assert!(guard.check("1.2.3.4").is_err());
        guard.record_success("1.2.3.4");
        assert!(guard.check("1.2.3.4").is_ok());
    }
}
