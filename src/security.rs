use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, header};
use sha2::{Digest, Sha256};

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
