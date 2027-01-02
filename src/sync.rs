use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicI64, Ordering},
};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use futures_util::{FutureExt, StreamExt, stream::FuturesUnordered};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Notify, broadcast, watch};
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

use crate::db::{Database, LiveCheckpoint};
use crate::models::{
    ActiveStream, LibraryRecord, MediaItemRecord, MediaServer, MediaType, NewPlaybackSession,
    PlayMethod, ServerKind, TrackedUser, WebhookConfig, is_plex_product,
};

mod plex;
mod posters;

pub use plex::{PlexAccount, PlexPin};
pub use posters::Poster;

/// After 15 minutes of continuous server outage, finalize any lingering live streams
/// so ghost "LIVE" badges do not remain stuck indefinitely.
const STALE_OFFLINE_SESSION_SECS: i64 = 900;

/// Window in seconds within which a client reconnect / session-ID rotation by the same user
/// on the exact same media item is stitched seamlessly into the ongoing watch session.
const RECONNECT_STITCH_WINDOW_SECS: i64 = 90;

#[derive(Clone)]
pub struct TelemetryEngine {
    db: Database,
    http: Client,
    /// Never follows redirects by itself, for requests that carry somebody's credentials.
    http_direct: Client,
    plex_tv: Arc<str>,
    active_streams: Arc<RwLock<Vec<ActiveStream>>>,
    tracker: Arc<Mutex<SessionTracker>>,
    events_tx: broadcast::Sender<String>,
    wake_notify: Arc<Notify>,
    shutdown: watch::Sender<bool>,
    last_heartbeat_epoch: Arc<AtomicI64>,
    syncing_metadata: Arc<Mutex<HashSet<String>>>,
    posters: Arc<Mutex<posters::PosterCache>>,
}

struct SessionTracker {
    active: HashMap<String, TrackedLiveSession>,
    // A reconnect can span an empty poll. Keep the fingerprint briefly without showing
    // a stopped stream as live or leaving a checkpoint behind.
    recent: Vec<TrackedLiveSession>,
}

/// What the server knows about a player's ability to show an on-screen message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageDelivery {
    Sent,
    /// The player can show messages, but has no open connection to receive one.
    NotConnected,
    /// The player never declared support for on-screen messages.
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrackedLiveSession {
    session_key: String,
    fingerprint: String,
    server_id: String,
    server_kind: String,
    jellyfin_session_id: String,
    user_id: String,
    username: String,
    item_id: String,
    #[serde(default)]
    library_id: Option<String>,
    item_name: String,
    series_name: Option<String>,
    season_name: Option<String>,
    season_number: Option<i32>,
    episode_number: Option<i32>,
    #[serde(default)]
    production_year: Option<i32>,
    media_type: MediaType,
    play_method: PlayMethod,
    is_paused: bool,
    position_secs: i64,
    runtime_secs: i64,
    active_watch_secs: i64,
    paused_secs: i64,
    client_name: String,
    device_name: String,
    ip_address: Option<String>,
    video_codec: Option<String>,
    audio_codec: Option<String>,
    target_video_codec: Option<String>,
    target_audio_codec: Option<String>,
    resolution: String,
    container: Option<String>,
    bitrate_kbps: Option<i64>,
    transcode_speed: Option<f64>,
    started_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
    #[serde(skip)]
    recovering: bool,
    #[serde(default)]
    webhook_start_sent: bool,
    #[serde(default)]
    persisted_to_history: bool,
    #[serde(default)]
    messages_unsupported: bool,
}

#[derive(Debug, Clone)]
pub struct SystemInfoResponse {
    pub id: Option<String>,
    pub server_name: Option<String>,
    pub product_name: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MediaAuthResult {
    pub user_id: String,
    pub username: String,
    pub is_admin: bool,
    pub is_disabled: bool,
    pub access_token: String,
    pub server_id: Option<String>,
}

/// Why a media server did not confirm a username and password.
#[derive(Debug)]
pub enum SignInError {
    Invalid,
    /// The server knows the account, but one of its rules keeps it out.
    NotAllowed,
    /// The server gave no usable answer, which says nothing about the credentials.
    Unavailable(String),
}

impl std::fmt::Display for SignInError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "Invalid Jellyfin/Ferrofin username or password",
            Self::NotAllowed => {
                "Jellyfin/Ferrofin does not allow this account to sign in here. It may be disabled, or limited by device, time of day, remote access or number of sessions"
            }
            Self::Unavailable(reason) => reason,
        })
    }
}

impl std::error::Error for SignInError {}

#[derive(Debug, Clone)]
struct ParsedSessionDto {
    id: String,
    user_id: Option<String>,
    user_name: Option<String>,
    client: Option<String>,
    device_name: Option<String>,
    remote_end_point: Option<String>,
    position_ticks: Option<i64>,
    is_paused: bool,
    play_method: Option<String>,
    /// Set when the server states kbps outright. Otherwise the unit is inferred.
    bitrate_kbps: Option<i64>,
    item: ParsedNowPlayingDto,
    transcode: Option<ParsedTranscodeDto>,
    messages_unsupported: bool,
}

#[derive(Debug, Clone)]
struct ParsedNowPlayingDto {
    genres: Option<String>,
    id: String,
    parent_id: Option<String>,
    name: Option<String>,
    item_type: Option<String>,
    series_name: Option<String>,
    season_name: Option<String>,
    parent_index_number: Option<i32>,
    index_number: Option<i32>,
    production_year: Option<i32>,
    run_time_ticks: Option<i64>,
    container: Option<String>,
    bitrate: Option<i64>,
    width: Option<i64>,
    height: Option<i64>,
    media_streams: Vec<ParsedMediaStreamDto>,
}

#[derive(Debug, Clone)]
struct ParsedMediaStreamDto {
    stream_type: Option<String>,
    codec: Option<String>,
    width: Option<i64>,
    height: Option<i64>,
    video_range: Option<String>,
    video_range_type: Option<String>,
    bit_rate: Option<i64>,
}

#[derive(Debug, Clone)]
struct ParsedTranscodeDto {
    audio_codec: Option<String>,
    video_codec: Option<String>,
    bitrate: Option<i64>,
    framerate: Option<f64>,
    is_video_direct: Option<bool>,
    is_audio_direct: Option<bool>,
}

struct GenreLookup {
    id: String,
    genres: Option<String>,
    parent: Option<String>,
}

impl TelemetryEngine {
    pub fn new(db: Database) -> Self {
        let builder = || {
            Client::builder()
                .timeout(Duration::from_secs(10))
                .connect_timeout(Duration::from_secs(5))
                .pool_idle_timeout(Duration::from_secs(30))
                .tcp_keepalive(Duration::from_secs(30))
                .user_agent(concat!("Octistat/", env!("CARGO_PKG_VERSION")))
        };
        let http_direct = builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("Failed to build HTTP client");
        let http = builder()
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    return attempt.error("too many redirects");
                }
                if crate::security::validate_outbound_http_url(attempt.url().as_str()).is_err() {
                    return attempt.stop();
                }
                attempt.follow()
            }))
            .build()
            .expect("Failed to build HTTP client");
        let (events_tx, _) = broadcast::channel(64);

        // Hydrate any in-flight live sessions persisted in SQLite prior to restart/crash
        let mut initial_map = HashMap::new();
        let mut initial_active = Vec::new();
        if let Ok(raw_list) = db.load_live_session_checkpoints() {
            for json_str in raw_list {
                if let Ok(mut sess) = serde_json::from_str::<TrackedLiveSession>(&json_str) {
                    sess.recovering = true;
                    initial_active.push(to_active_stream_view(&sess));
                    initial_map.insert(sess.session_key.clone(), sess);
                }
            }
            initial_active.sort_by_key(|a| a.started_at);
            if !initial_map.is_empty() {
                info!(
                    "Restored {} in-flight live stream checkpoint(s) from SQLite",
                    initial_map.len()
                );
            }
        }

        Self {
            db,
            http,
            http_direct,
            plex_tv: plex::PLEX_TV.into(),
            active_streams: Arc::new(RwLock::new(initial_active)),
            tracker: Arc::new(Mutex::new(SessionTracker {
                active: initial_map,
                recent: Vec::new(),
            })),
            events_tx,
            wake_notify: Arc::new(Notify::new()),
            shutdown: watch::Sender::new(false),
            last_heartbeat_epoch: Arc::new(AtomicI64::new(0)),
            syncing_metadata: Arc::new(Mutex::new(HashSet::new())),
            posters: Arc::default(),
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<String> {
        self.events_tx.subscribe()
    }

    pub fn active_streams(&self) -> Vec<ActiveStream> {
        self.active_streams
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn set_demo_active_streams(&self, streams: Vec<ActiveStream>) {
        if let Ok(mut guard) = self.active_streams.write() {
            *guard = streams;
        }
        let _ = self.events_tx.send("active_updated".to_string());
    }

    /// Immediately wakes the background polling supervisor (e.g. when a server is added, updated, or toggled).
    pub fn notify_servers_changed(&self) {
        self.wake_notify.notify_one();
    }

    pub fn request_shutdown(&self) {
        self.shutdown.send_replace(true);
    }

    pub async fn shutdown_requested(&self) {
        let _ = self
            .shutdown
            .subscribe()
            .wait_for(|shutdown| *shutdown)
            .await;
    }

    /// Seconds elapsed since the background recording supervisor last beat, or `None` if not started.
    pub fn recorder_heartbeat_age_secs(&self) -> Option<i64> {
        let hb = self.last_heartbeat_epoch.load(Ordering::Relaxed);
        if hb <= 0 {
            None
        } else {
            Some((Utc::now().timestamp() - hb).max(0))
        }
    }

    pub fn recorder_loop_alive(&self) -> bool {
        self.recorder_heartbeat_age_secs()
            .is_some_and(|age| age <= 30)
    }

    /// Finalizes and flushes any active sessions belonging to `server_id` (used when pausing or deleting a server).
    pub async fn finalize_server_sessions(&self, server_id: &str) {
        let now = Utc::now();
        let mut sessions = self.tracker.lock().await;
        sessions.recent.retain(|s| s.server_id != server_id);
        let tracker = &mut sessions.active;
        let keys: Vec<String> = tracker
            .iter()
            .filter(|(_, v)| v.server_id == server_id)
            .map(|(k, _)| k.clone())
            .collect();
        if keys.is_empty() {
            return;
        }
        for k in keys {
            if let Some(finished) = tracker.remove(&k) {
                let _ = self.db.delete_live_session_checkpoint(&k);
                let _ = self.finalize_completed_session(finished, now, 5);
            }
        }
        self.refresh_active_snapshot(tracker);
    }

    /// Persists all in-flight session checkpoints and upserts eligible watch records into SQLite
    /// during graceful shutdown (`SIGTERM` / `Ctrl+C`) so container restarts never drop watch progress.
    pub async fn flush_for_shutdown(&self) {
        let sessions = self.tracker.lock().await;
        let tracker = &sessions.active;
        for sess in tracker.values() {
            let history = (should_record_to_history(sess) || sess.persisted_to_history)
                .then(|| build_playback_record(sess));
            if let Err(err) = self.persist_checkpoint(sess, history.as_ref()) {
                error!("Failed to flush live session checkpoint: {err}");
            }
        }
        if let Err(err) = self.db.checkpoint_wal_passive() {
            error!("Failed to checkpoint SQLite WAL: {err}");
        }
        info!(
            "Flushed {} active stream checkpoint(s) to SQLite for clean shutdown",
            tracker.len()
        );
    }

    /// Spawns the panic-supervised, non-blocking background telemetry loop.
    /// - Polls `/Sessions` (or Plex `/status/sessions`) concurrently per enabled server according to each server's `poll_interval_secs`.
    /// - Runs periodic `/Users` + `/Library/VirtualFolders` metadata syncs in detached tasks so library
    ///   item scans never block or delay real-time session recording.
    /// - Automatically recovers from panics, transient server outages, and stale ghost sessions.
    pub fn spawn_background_loop(self) -> tokio::task::JoinHandle<()> {
        self.last_heartbeat_epoch
            .store(Utc::now().timestamp(), Ordering::Relaxed);

        tokio::spawn(async move {
            loop {
                let outcome = tokio::select! {
                    _ = self.shutdown_requested() => break,
                    result = AssertUnwindSafe(self.run_supervisor_loop()).catch_unwind() => result,
                };
                match outcome {
                    Ok(()) => break,
                    Err(_) => {
                        error!(
                            "Telemetry background supervisor caught an unexpected panic — restarting recorder immediately"
                        );
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
            self.last_heartbeat_epoch.store(0, Ordering::Relaxed);
        })
    }

    async fn run_supervisor_loop(&self) {
        let mut next_session_poll: HashMap<String, Instant> = HashMap::new();
        let mut next_metadata_sync: HashMap<String, Instant> = HashMap::new();
        let mut polling = HashSet::new();
        let mut polls = FuturesUnordered::new();

        loop {
            self.last_heartbeat_epoch
                .store(Utc::now().timestamp(), Ordering::Relaxed);

            let servers = match self.db.list_servers() {
                Ok(s) => s,
                Err(err) => {
                    error!("Failed to query media_servers in telemetry loop: {err}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };

            let enabled_servers: Vec<MediaServer> =
                servers.into_iter().filter(|s| s.enabled).collect();
            let enabled_ids: HashSet<String> =
                enabled_servers.iter().map(|s| s.id.clone()).collect();

            // Clean scheduling entries & finalize sessions for any server that was disabled or deleted
            next_session_poll.retain(|id, _| enabled_ids.contains(id));
            next_metadata_sync.retain(|id, _| enabled_ids.contains(id));
            self.reap_disabled_or_stale_sessions(&enabled_servers).await;

            let now_inst = Instant::now();

            for srv in &enabled_servers {
                // 1. Check if session poll is due for this server
                let poll_due = next_session_poll
                    .get(&srv.id)
                    .is_none_or(|due_at| now_inst >= *due_at);
                if poll_due && polling.insert(srv.id.clone()) {
                    let interval_secs = srv.poll_interval_secs.clamp(2, 120) as u64;
                    next_session_poll.insert(
                        srv.id.clone(),
                        now_inst + Duration::from_secs(interval_secs),
                    );
                    let server = srv.clone();
                    polls.push(async move {
                        let _ = self.poll_server_sessions(&server).await;
                        server.id
                    });
                }

                // 2. Check if metadata sync is due (runs in its own detached task — NEVER blocks session polling!)
                let meta_due = next_metadata_sync
                    .get(&srv.id)
                    .is_none_or(|due_at| now_inst >= *due_at);
                if meta_due {
                    next_metadata_sync.insert(srv.id.clone(), now_inst + Duration::from_secs(600));
                    self.spawn_detached_metadata_sync(srv.clone());
                }
            }

            // Drive requests independently so one unreachable server cannot stall the others.
            let sleep_dur = next_session_poll
                .values()
                .filter_map(|due| due.checked_duration_since(Instant::now()))
                .min()
                .unwrap_or(Duration::from_secs(1))
                .min(Duration::from_secs(1));

            tokio::select! {
                Some(id) = polls.next(), if !polls.is_empty() => {
                    polling.remove(&id);
                }
                _ = tokio::time::sleep(sleep_dur) => {}
                _ = self.wake_notify.notified() => {
                    // Immediate re-evaluation when server config changes; make all enabled servers due immediately
                    next_session_poll.clear();
                }
            }
        }
    }

    fn spawn_detached_metadata_sync(&self, srv: MediaServer) {
        let eng = self.clone();
        tokio::spawn(async move {
            {
                let mut active = eng.syncing_metadata.lock().await;
                if !active.insert(srv.id.clone()) {
                    return; // Already running for this server
                }
            }
            tokio::select! {
                _ = eng.shutdown_requested() => {}
                result = eng.sync_server_metadata(&srv) => {
                    if let Err(err) = result {
                        warn!("Metadata sync failed for '{}' ({}): {err}", srv.name, srv.url);
                    }
                }
            }
            let mut active = eng.syncing_metadata.lock().await;
            active.remove(&srv.id);
        });
    }

    fn handle_poll_failure(&self, srv: &MediaServer, err: &anyhow::Error) {
        let msg = format!("{err:#}");
        let failures = self.db.record_server_poll_error(&srv.id, &msg).unwrap_or(1);
        let lower = msg.to_ascii_lowercase();
        let is_auth_err = lower.contains("401")
            || lower.contains("403")
            || lower.contains("unauthorized")
            || lower.contains("forbidden");

        if is_auth_err {
            if failures == 1 || failures % 12 == 0 {
                error!(
                    "CRITICAL AUTH ERROR polling '{}' ({}) [failure #{}]: {}. Sign in with an admin account or update the server API key on /import so recording can resume!",
                    srv.name, srv.url, failures, msg
                );
            }
        } else if failures == 1 || failures == 5 || failures % 30 == 0 {
            warn!(
                "Session poll failed for '{}' ({}) [consecutive failure #{}]: {}",
                srv.name, srv.url, failures, msg
            );
        }
    }

    async fn reap_disabled_or_stale_sessions(&self, enabled_servers: &[MediaServer]) {
        let now = Utc::now();
        let enabled_ids: HashSet<&str> = enabled_servers.iter().map(|s| s.id.as_str()).collect();
        let mut sessions = self.tracker.lock().await;
        sessions.recent.retain(|s| {
            enabled_ids.contains(s.server_id.as_str())
                && (now - s.last_seen_at).num_seconds() <= RECONNECT_STITCH_WINDOW_SECS
        });
        let tracker = &mut sessions.active;
        if tracker.is_empty() {
            return;
        }

        let keys_to_reap: Vec<(String, i64)> = tracker
            .iter()
            .filter_map(|(k, sess)| {
                if !enabled_ids.contains(sess.server_id.as_str()) {
                    return Some((k.clone(), 5));
                }
                let age = (now - sess.last_seen_at).num_seconds();
                if age >= STALE_OFFLINE_SESSION_SECS {
                    return Some((k.clone(), 0));
                }
                None
            })
            .collect();

        if keys_to_reap.is_empty() {
            return;
        }

        for (k, poll_iv) in keys_to_reap {
            if let Some(finished) = tracker.remove(&k) {
                warn!(
                    "Finalizing stale live session '{}' ({} watching '{}') after server became inactive/unreachable",
                    k, finished.username, finished.item_name
                );
                let _ = self.db.delete_live_session_checkpoint(&k);
                let end_ts = finished.last_seen_at;
                let _ = self.finalize_completed_session(finished, end_ts, poll_iv);
            }
        }
        self.refresh_active_snapshot(tracker);
    }

    fn auth_header(api_key: &str) -> String {
        format!(
            "MediaBrowser Client=\"Octistat\", Device=\"Octistat Rust Server\", DeviceId=\"octistat-01\", Version=\"{}\", Token=\"{}\"",
            env!("CARGO_PKG_VERSION"),
            api_key.trim()
        )
    }

    /// Attempts to provision (or reuse an existing) permanent server-level `"Octistat"` API key via
    /// Jellyfin's `/Auth/Keys` endpoint so background recording never stops if the admin logs out
    /// of their personal user session. Falls back gracefully (`None`) on servers like Ferrofin if
    /// `/Auth/Keys` is not implemented.
    pub async fn try_provision_permanent_api_key(
        &self,
        server_url: &str,
        admin_access_token: &str,
    ) -> Option<String> {
        let base = server_url.trim().trim_end_matches('/');
        let tok = admin_access_token.trim();
        if base.is_empty() || tok.is_empty() {
            return None;
        }

        // 1. Check if an "Octistat" permanent key already exists
        if let Some(existing) = self.find_octistat_api_key(base, tok).await
            && self.verify_token_works(base, &existing).await
        {
            info!("Reusing existing permanent 'Octistat' server API key on {base}");
            return Some(existing);
        }

        // 2. Mint a dedicated "Octistat" API key (`POST /Auth/Keys?app=Octistat`)
        let create_url = format!("{base}/Auth/Keys?app=Octistat");
        let resp = self
            .http
            .post(&create_url)
            .header("X-Emby-Token", tok)
            .header("Authorization", Self::auth_header(tok))
            .send()
            .await
            .ok()?;

        if !resp.status().is_success() {
            return None;
        }

        // Some implementations return the created key directly in the POST body; otherwise read `/Auth/Keys`
        if let Ok(val) = resp.json::<Value>().await
            && let Some(direct_tok) = val_str(&val, &["AccessToken", "accessToken", "Key", "key"])
            && !direct_tok.is_empty()
            && self.verify_token_works(base, &direct_tok).await
        {
            info!("Provisioned permanent 'Octistat' server API key on {base}");
            return Some(direct_tok);
        }

        if let Some(minted) = self.find_octistat_api_key(base, tok).await
            && self.verify_token_works(base, &minted).await
        {
            info!("Provisioned permanent 'Octistat' server API key on {base}");
            return Some(minted);
        }

        None
    }

    async fn find_octistat_api_key(&self, base: &str, admin_tok: &str) -> Option<String> {
        let resp = self
            .http
            .get(format!("{base}/Auth/Keys"))
            .header("X-Emby-Token", admin_tok)
            .header("Authorization", Self::auth_header(admin_tok))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: Value = resp.json().await.ok()?;
        let items = extract_json_array(&body, &["Items", "items", "Keys", "keys"])?;
        // Prefer the newest Octistat key (iterate in reverse)
        for entry in items.iter().rev() {
            let app = val_str(entry, &["AppName", "appName", "App", "app"]).unwrap_or_default();
            if app.eq_ignore_ascii_case("octistat")
                && let Some(key) = val_str(entry, &["AccessToken", "accessToken", "Key", "key"])
                && !key.trim().is_empty()
            {
                return Some(key.trim().to_string());
            }
        }
        None
    }

    async fn verify_token_works(&self, base: &str, candidate_token: &str) -> bool {
        let Ok(resp) = self
            .http
            .get(format!("{base}/System/Info"))
            .header("X-Emby-Token", candidate_token.trim())
            .header("Authorization", Self::auth_header(candidate_token))
            .send()
            .await
        else {
            return false;
        };
        resp.status().is_success()
    }

    /// Returns true only when the server definitively rejects the saved credential (HTTP 401).
    /// Network failures and other statuses are inconclusive, so they never discard a working key.
    pub(crate) async fn saved_key_rejected(&self, server: &MediaServer) -> bool {
        let base = server.url.trim().trim_end_matches('/');
        self.http
            .get(format!("{base}/Sessions"))
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            .send()
            .await
            .is_ok_and(|resp| resp.status() == reqwest::StatusCode::UNAUTHORIZED)
    }

    /// Authenticates a user's username & password directly against a Jellyfin or Ferrofin server
    /// via `POST /Users/AuthenticateByName`.
    pub async fn authenticate_by_name(
        &self,
        server_url: &str,
        username: &str,
        password: &str,
    ) -> Result<MediaAuthResult, SignInError> {
        let unavailable = |reason: &str| SignInError::Unavailable(reason.to_owned());
        let base = server_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Err(unavailable("Server URL cannot be empty"));
        }
        let url = format!("{base}/Users/AuthenticateByName");
        // Use matching Client/Device/DeviceId so returned AccessTokens remain valid for background polling!
        let client_hdr = concat!(
            "MediaBrowser Client=\"Octistat\", Device=\"Octistat Rust Server\", DeviceId=\"octistat-01\", Version=\"",
            env!("CARGO_PKG_VERSION"),
            "\""
        );

        let credentials = serde_json::json!({
            "Username": username.trim(),
            "Pw": password,
        });
        let mut url =
            reqwest::Url::parse(&url).map_err(|_| unavailable("Server URL is not valid"))?;
        let mut hops = 0;
        let resp = loop {
            let resp = self
                .http_direct
                .post(url.clone())
                .header("Authorization", client_hdr)
                .header("X-Emby-Authorization", client_hdr)
                .json(&credentials)
                .send()
                .await
                .map_err(|_| {
                    SignInError::Unavailable(format!(
                        "Could not reach Jellyfin/Ferrofin server at {base}{}",
                        crate::security::loopback_hint(base)
                    ))
                })?;
            if !resp.status().is_redirection() {
                break resp;
            }
            // HTTP clients turn a POST into a GET after a 301 or 302, so polling works through a
            // redirecting proxy while sign-in fails. Repeat the POST, but only to the same host
            // and never from HTTPS to HTTP, because it carries a password.
            hops += 1;
            url = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .and_then(|to| url.join(to).ok())
                .filter(|to| {
                    hops <= 5
                        && to.host_str() == url.host_str()
                        && (to.scheme() == "https" || to.scheme() == url.scheme())
                        && crate::security::validate_outbound_http_url(to.as_str()).is_ok()
                })
                .ok_or_else(|| {
                    SignInError::Unavailable(format!(
                        "{base} redirects sign-ins elsewhere. Use the server's final address"
                    ))
                })?;
        };

        match resp.status() {
            reqwest::StatusCode::UNAUTHORIZED => return Err(SignInError::Invalid),
            reqwest::StatusCode::FORBIDDEN => return Err(SignInError::NotAllowed),
            status if !status.is_success() => {
                return Err(SignInError::Unavailable(format!(
                    "Server returned HTTP {status} from /Users/AuthenticateByName"
                )));
            }
            _ => {}
        }

        let parsed: Value = resp
            .json()
            .await
            .map_err(|_| unavailable("Unexpected JSON from /Users/AuthenticateByName"))?;

        let user_obj = parsed
            .get("User")
            .or_else(|| parsed.get("user"))
            .ok_or_else(|| unavailable("Missing User object in /Users/AuthenticateByName"))?;

        let raw_uid = val_str(user_obj, &["Id", "id"])
            .ok_or_else(|| unavailable("Missing User.Id in /Users/AuthenticateByName"))?;
        let uname = val_str(user_obj, &["Name", "name", "Username", "username"])
            .unwrap_or_else(|| username.trim().to_string());

        let policy = user_obj.get("Policy").or_else(|| user_obj.get("policy"));
        let is_admin = policy
            .and_then(|p| val_bool(p, &["IsAdministrator", "isAdministrator", "is_admin"]))
            .or_else(|| {
                val_bool(
                    user_obj,
                    &["IsAdministrator", "isAdministrator", "is_admin"],
                )
            })
            .unwrap_or(false);
        let is_disabled = policy
            .and_then(|p| val_bool(p, &["IsDisabled", "isDisabled", "is_disabled"]))
            .unwrap_or(false);

        if is_disabled {
            return Err(SignInError::NotAllowed);
        }

        let access_token =
            val_str(&parsed, &["AccessToken", "accessToken", "Token", "token"]).unwrap_or_default();
        if access_token.is_empty() {
            return Err(unavailable("Server did not return an AccessToken"));
        }

        let server_id = val_str(&parsed, &["ServerId", "serverId", "server_id"]);

        Ok(MediaAuthResult {
            user_id: normalize_uuid_str(&raw_uid),
            username: uname,
            is_admin,
            is_disabled,
            access_token,
            server_id,
        })
    }

    /// Detects the product & version of a configured server.
    pub async fn probe_server(
        &self,
        server: &MediaServer,
    ) -> Result<(String, String, Option<String>)> {
        if server.kind == ServerKind::Plex {
            return self.probe_plex(&server.url).await;
        }
        match self.probe_media_browser(server).await {
            Err(err) if server.kind == ServerKind::Auto => {
                self.probe_plex(&server.url).await.map_err(|_| err)
            }
            result => result,
        }
    }

    /// The name a Jellyfin or Ferrofin server gives itself, which needs no sign-in.
    pub async fn reported_server_name(&self, server_url: &str) -> Option<String> {
        let url = format!("{server_url}/System/Info/Public");
        let resp = self.http.get(url).send().await.ok()?;
        let info: Value = resp.error_for_status().ok()?.json().await.ok()?;
        val_str(&info, &["ServerName", "serverName"])
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
    }

    /// Probes `/System/Info` on a Jellyfin or Ferrofin server.
    async fn probe_media_browser(
        &self,
        server: &MediaServer,
    ) -> Result<(String, String, Option<String>)> {
        let base = server.url.trim_end_matches('/');
        let url = format!("{base}/System/Info");
        let resp = self
            .http
            .get(&url)
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            .send()
            .await
            .with_context(|| format!("Unable to reach {url}"))?;

        let server_hdr = resp
            .headers()
            .get("server")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        let status = resp.status();
        if !status.is_success() {
            anyhow::bail!("Server returned HTTP {status} for /System/Info");
        }

        let info_val: Value = resp
            .json()
            .await
            .context("Invalid JSON from /System/Info")?;

        let info = SystemInfoResponse {
            id: val_str(&info_val, &["Id", "id", "ServerId", "serverId"]),
            server_name: val_str(&info_val, &["ServerName", "serverName"]),
            product_name: val_str(&info_val, &["ProductName", "productName"]),
            version: val_str(&info_val, &["Version", "version"]),
        };

        let raw_prod = info.product_name.unwrap_or_default();
        let product = if server.kind == ServerKind::Ferrofin
            || raw_prod.to_ascii_lowercase().contains("ferrofin")
            || server_hdr.to_ascii_lowercase().contains("ferrofin")
        {
            "Ferrofin".to_string()
        } else if raw_prod.trim().is_empty() {
            "Jellyfin".to_string()
        } else {
            raw_prod
        };
        let version = info.version.unwrap_or_else(|| "unknown".to_string());
        Ok((product, version, info.id))
    }

    /// Performs a full user + library metadata sync against a configured media server.
    pub async fn sync_server_metadata(&self, server: &MediaServer) -> Result<(usize, usize)> {
        let (product, version, remote_server_id) = self.probe_server(server).await?;
        // Publish detection immediately, without waiting for library scans or resetting poll errors.
        self.db.update_server_product(server, &product, &version)?;
        if is_plex_product(&product) {
            let counts = self.sync_plex_metadata(server).await?;
            self.finish_metadata_sync(server, true).await;
            info!(
                "Synced {} ({product}) — {} users, {} libraries",
                server.name, counts.0, counts.1
            );
            return Ok(counts);
        }
        let origin = if product.to_ascii_lowercase().contains("ferrofin") {
            "ferrofin"
        } else {
            "jellyfin"
        };
        let effective_server_id = remote_server_id.unwrap_or_else(|| server.id.clone());
        let base = server.url.trim_end_matches('/');

        // 1. Sync /Users (accept array or {"Items": [...]})
        let users_val: Value = self
            .http
            .get(format!("{base}/Users"))
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .context("Failed to decode /Users response")?;

        let mut synced_users = 0usize;
        if let Some(users_arr) =
            extract_json_array(&users_val, &["Items", "items", "Users", "users"])
        {
            for u in users_arr {
                let Some(raw_id) = val_str(u, &["Id", "id"]) else {
                    continue;
                };
                let Some(name) = val_str(u, &["Name", "name", "Username", "username"]) else {
                    continue;
                };
                let policy = u.get("Policy").or_else(|| u.get("policy"));
                let is_admin = policy
                    .and_then(|p| val_bool(p, &["IsAdministrator", "isAdministrator", "is_admin"]))
                    .or_else(|| val_bool(u, &["IsAdministrator", "isAdministrator", "is_admin"]))
                    .unwrap_or(false);
                let is_disabled = policy
                    .and_then(|p| val_bool(p, &["IsDisabled", "isDisabled", "is_disabled"]))
                    .unwrap_or(false);
                let last_seen = val_str(u, &["LastActivityDate", "lastActivityDate"])
                    .as_deref()
                    .and_then(crate::db::parse_dt_opt);

                let tracked = TrackedUser {
                    user_id: normalize_uuid_str(&raw_id),
                    server_id: effective_server_id.clone(),
                    username: name,
                    friendly_name: None,
                    email: None,
                    origin: origin.to_string(),
                    is_current_server_user: true,
                    is_admin,
                    is_active: !is_disabled,
                    merged_into: None,
                    created_at: Utc::now(),
                    last_seen_at: last_seen,
                    is_demo: false,
                };
                self.db.upsert_user(&tracked)?;
                synced_users += 1;
            }
        }

        // 2. Sync /Library/VirtualFolders
        let folders_val: Value = self
            .http
            .get(format!("{base}/Library/VirtualFolders"))
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .unwrap_or(Value::Null);

        let mut synced_libs = 0usize;
        if let Some(folders_arr) = extract_json_array(
            &folders_val,
            &["Items", "items", "VirtualFolders", "folders"],
        ) {
            for f in folders_arr {
                let Some(name) = val_str(f, &["Name", "name"]) else {
                    continue;
                };
                let lib_id = val_str(f, &["ItemId", "itemId", "Id", "id"])
                    .map(|s| normalize_uuid_str(&s))
                    .unwrap_or_else(|| {
                        format!(
                            "{}:{}",
                            server.id,
                            name.to_ascii_lowercase().replace(' ', "_")
                        )
                    });
                let ctype = val_str(f, &["CollectionType", "collectionType"])
                    .unwrap_or_else(|| "mixed".to_string());

                let item_count = if let Ok(resp) = self
                    .http
                    .get(format!(
                        "{base}/Items?ParentId={lib_id}&Recursive=true&IncludeItemTypes=Movie,Episode,Audio&Limit=0"
                    ))
                    .header("X-Emby-Token", server.api_key.trim())
                    .header("Authorization", Self::auth_header(&server.api_key))
                    .send()
                    .await
                    && let Ok(cnt_val) = resp.json::<Value>().await
                {
                    val_i64(&cnt_val, &["TotalRecordCount", "totalRecordCount"]).unwrap_or(0)
                } else {
                    0
                };

                self.db.upsert_library(&LibraryRecord {
                    library_id: lib_id,
                    server_id: effective_server_id.clone(),
                    name,
                    collection_type: ctype,
                    item_count,
                    total_runtime_secs: 0,
                    total_size_bytes: 0,
                    is_demo: false,
                })?;
                synced_libs += 1;
            }
        }

        self.finish_metadata_sync(server, false).await;

        info!(
            "Synced {} ({}) — {} users, {} libraries",
            server.name, product, synced_users, synced_libs
        );
        Ok((synced_users, synced_libs))
    }

    async fn finish_metadata_sync(&self, server: &MediaServer, is_plex: bool) {
        // Genre enrichment is optional. A failed metadata request must not stop recording.
        if let Err(err) = self.sync_missing_genres(server, is_plex).await {
            tracing::debug!("Genre lookup skipped for {}: {err}", server.name);
        }

        // Run automatic exact-name matching if any imported Tautulli/Jellystat users match newly synced server users
        let _ = self.db.auto_match_imported_users();
    }

    async fn fetch_genres(
        &self,
        server: &MediaServer,
        ids: &[String],
    ) -> Result<Option<Vec<GenreLookup>>> {
        let body = self
            .http
            .get(format!("{}/Items", server.url.trim_end_matches('/')))
            .query(&[("Ids", ids.join(",")), ("Fields", "Genres".to_owned())])
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        Ok(extract_json_array(&body, &["Items", "items"]).map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some(GenreLookup {
                        id: normalize_uuid_str(&val_str(item, &["Id", "id"])?),
                        genres: item_genres(item),
                        parent: val_str(item, &["SeriesId", "seriesId"])
                            .map(|id| normalize_uuid_str(&id)),
                    })
                })
                .collect()
        }))
    }

    // Backfill one small batch per metadata sync, outside the live polling loop.
    async fn sync_missing_genres(&self, server: &MediaServer, is_plex: bool) -> Result<()> {
        let now = Utc::now().timestamp();
        let ids = self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT s.item_id FROM playback_sessions s
                 LEFT JOIN item_genres g ON g.server_id=s.server_id AND g.item_id=s.item_id
                 WHERE s.server_id=?1 AND s.is_demo=0 AND s.item_id NOT IN ('','unknown_item')
                   AND (g.genres IS NULL OR (g.genres='[]' AND g.checked_at<?2))
                 GROUP BY s.item_id ORDER BY COALESCE(g.checked_at,0), MAX(s.started_epoch) DESC LIMIT 50")?;
            Ok(stmt.query_map(rusqlite::params![server.id, now-86400], |r|r.get::<_,String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        if ids.is_empty() {
            return Ok(());
        }

        let mut found = HashMap::new();
        let mut parents = HashMap::new();
        let mut batch = ids.clone();
        // Episodes often carry only a SeriesId. Resolve their parent genres in one request.
        for level in 0..2 {
            if batch.is_empty() {
                break;
            }
            let items = if is_plex {
                self.fetch_plex_genres(server, &batch).await?
            } else {
                let Some(items) = self.fetch_genres(server, &batch).await? else {
                    return Ok(());
                };
                items
            };
            for item in items {
                if !batch.contains(&item.id) {
                    continue;
                }
                if let Some(tags) = item.genres {
                    found.insert(item.id, tags);
                } else if level == 0
                    && let Some(parent) = item.parent
                {
                    parents.insert(item.id, parent);
                }
            }
            batch = parents.values().cloned().collect();
            batch.sort();
            batch.dedup();
        }
        self.db.with_conn(|conn|{
            let tx=conn.transaction()?;
            for id in ids {
                let tags=found.get(&id).or_else(||parents.get(&id).and_then(|key|found.get(key)))
                    .map(String::as_str).unwrap_or("[]");
                tx.execute("INSERT INTO item_genres(server_id,item_id,genres,is_demo,checked_at)
                    VALUES(?1,?2,?3,0,?4) ON CONFLICT(server_id,item_id) DO UPDATE SET
                    genres=excluded.genres,checked_at=excluded.checked_at WHERE item_genres.genres='[]'",
                    rusqlite::params![server.id,id,tags,now])?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Polls active sessions on a Jellyfin, Ferrofin or Plex server, updates the durable live-session state machine,
    /// continuously checkpoints & upserts in-progress watch records into SQLite, records concurrency samples,
    /// and finalizes completed watch sessions.
    pub async fn poll_server_sessions(&self, server: &MediaServer) -> Result<usize> {
        let response = self.fetch_sessions(server).await;
        let mut tracker = self.tracker.lock().await;
        let product = self.db.product_for_current_poll(server)?;
        response
            .and_then(|parsed| self.apply_sessions(server, &product, parsed, &mut tracker))
            .inspect_err(|err| self.handle_poll_failure(server, err))
    }

    async fn fetch_sessions(&self, server: &MediaServer) -> Result<Vec<ParsedSessionDto>> {
        if server.is_plex() {
            return self.fetch_plex_sessions(server).await;
        }
        let result = self.fetch_media_browser_sessions(server).await;
        // The first poll can run before metadata sync has identified an auto-detected server.
        if result.is_err()
            && server.kind == ServerKind::Auto
            && server.detected_product.is_none()
            && let Ok((product, version, _)) = self.probe_plex(&server.url).await
        {
            self.db.update_server_product(server, &product, &version)?;
            return self.fetch_plex_sessions(server).await;
        }
        result
    }

    async fn fetch_media_browser_sessions(
        &self,
        server: &MediaServer,
    ) -> Result<Vec<ParsedSessionDto>> {
        // Parse individually so one malformed entry never aborts the poll.
        Ok(self
            .fetch_raw_sessions(server)
            .await?
            .iter()
            .filter_map(parse_playing_session_dto)
            .collect())
    }

    async fn fetch_raw_sessions(&self, server: &MediaServer) -> Result<Vec<Value>> {
        let base = server.url.trim_end_matches('/');
        let body: Value = self
            .http
            .get(format!("{base}/Sessions"))
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            .send()
            .await
            .with_context(|| format!("Failed connecting to {base}/Sessions"))?
            .error_for_status()
            .with_context(|| format!("HTTP error from {base}/Sessions"))?
            .json()
            .await
            .context("Failed to decode /Sessions JSON payload")?;
        let raw_sessions =
            extract_json_array(&body, &["Items", "items", "Sessions", "sessions", "data"])
                .context("Unexpected /Sessions JSON root shape (expected array or Items object)")?;
        Ok(raw_sessions.to_vec())
    }

    fn apply_sessions(
        &self,
        server: &MediaServer,
        server_kind_label: &str,
        active_parsed: Vec<ParsedSessionDto>,
        sessions: &mut SessionTracker,
    ) -> Result<usize> {
        let now = Utc::now();
        let SessionTracker {
            active: tracker,
            recent,
        } = sessions;
        recent.retain(|s| (now - s.last_seen_at).num_seconds() <= RECONNECT_STITCH_WINDOW_SECS);
        let poll_iv = server.poll_interval_secs.clamp(2, 120);
        // The first poll can beat auto-detection. Correct even streams ending on this tick.
        for session in tracker
            .values_mut()
            .chain(recent.iter_mut())
            .filter(|s| s.server_id == server.id)
        {
            if session.server_kind != server_kind_label {
                server_kind_label.clone_into(&mut session.server_kind);
            }
        }
        let user_origin = if is_plex_product(server_kind_label) {
            "plex"
        } else if server_kind_label.to_ascii_lowercase().contains("ferrofin")
            || server.kind == ServerKind::Ferrofin
        {
            "ferrofin"
        } else {
            "jellyfin"
        };

        let active_jf_session_ids: HashSet<String> =
            active_parsed.iter().map(|s| s.id.clone()).collect();

        let mut seen_keys = HashSet::new();

        for sess in active_parsed {
            let item = sess.item;
            let user_id = sess
                .user_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(normalize_uuid_str)
                .unwrap_or_else(|| "unknown".to_string());
            let username = sess
                .user_name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Unknown".to_string());
            let item_id = normalize_uuid_str(&item.id);
            let library_id = item
                .parent_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(normalize_uuid_str);
            let session_key = format!("{}:{}:{}", server.id, sess.id, item_id);
            seen_keys.insert(session_key.clone());

            let is_paused = sess.is_paused;
            let play_method = sess
                .play_method
                .as_deref()
                .map(PlayMethod::from_loose)
                .unwrap_or(PlayMethod::DirectPlay);
            let position_secs = sess
                .position_ticks
                .map(|t| (t / 10_000_000).max(0))
                .unwrap_or(0);
            let runtime_secs = item
                .run_time_ticks
                .map(|t| (t / 10_000_000).max(0))
                .unwrap_or(0);

            let (v_codec, a_codec, res, stream_bitrate) =
                extract_media_stream_specs(&item.media_streams, item.width, item.height);
            let bitrate_kbps = sess
                .transcode
                .as_ref()
                .and_then(|t| t.bitrate)
                .or(item.bitrate)
                .or(stream_bitrate)
                .map(|b| if b > 100_000 { b / 1000 } else { b });
            let bitrate_kbps = sess.bitrate_kbps.or(bitrate_kbps).filter(|b| *b > 0);
            let media_type = item
                .item_type
                .as_deref()
                .map(MediaType::from_loose)
                .unwrap_or(MediaType::Movie);
            let item_title = item.name.unwrap_or_else(|| "Untitled".to_string());

            // Check if the same Jellyfin session ID switched to a different item (e.g. binge auto-play);
            // if so, finalize the previous item immediately before tracking the new one.
            let switched_keys: Vec<String> = tracker
                .iter()
                .filter(|(k, v)| {
                    v.server_id == server.id
                        && v.jellyfin_session_id == sess.id
                        && *k != &session_key
                })
                .map(|(k, _)| k.clone())
                .collect();
            for sk in switched_keys {
                if let Some(finished) = tracker.remove(&sk) {
                    let _ = self.db.delete_live_session_checkpoint(&sk);
                    self.finalize_completed_session(finished, now, poll_iv)?;
                }
            }

            // Reconnect stitching: if a client reconnected with a new `sess.id` for the SAME user + item
            // within RECONNECT_STITCH_WINDOW_SECS (and the old `sess.id` is gone), adopt the existing session
            // instead of splitting a single continuous watch into two fragments!
            if user_id != "unknown" && !tracker.contains_key(&session_key) {
                let matches_playback = |v: &TrackedLiveSession| {
                    v.server_id == server.id
                        && v.user_id == user_id
                        && v.item_id == item_id
                        && (now - v.last_seen_at).num_seconds() <= RECONNECT_STITCH_WINDOW_SECS
                        && !(v.position_secs > 45 && position_secs < 10)
                };
                let previous = tracker
                    .values()
                    .filter(|v| {
                        matches_playback(v)
                            && !active_jf_session_ids.contains(&v.jellyfin_session_id)
                    })
                    .max_by_key(|v| v.last_seen_at)
                    .map(|v| v.session_key.clone());
                let candidate = previous.and_then(|key| tracker.remove(&key)).or_else(|| {
                    let i = recent.iter().rposition(|v| {
                        matches_playback(v)
                            && position_secs >= v.position_secs.saturating_sub(5)
                            && (v.jellyfin_session_id == sess.id
                                || !active_jf_session_ids.contains(&v.jellyfin_session_id))
                    })?;
                    Some(recent.remove(i))
                });
                if let Some(mut adopted) = candidate {
                    adopted.session_key = session_key.clone();
                    adopted.jellyfin_session_id = sess.id.clone();
                    adopted.recovering = true;
                    tracker.insert(session_key.clone(), adopted);
                }
            }

            if let Some(existing) = tracker.get_mut(&session_key) {
                let raw_elapsed = (now - existing.last_seen_at).num_seconds().max(0);
                let normal_window = (poll_iv * 3).max(45);
                let recovering = std::mem::take(&mut existing.recovering);
                let pos_delta = (position_secs - existing.position_secs).max(0);
                if (recovering || raw_elapsed > normal_window)
                    && pos_delta > 0
                    && pos_delta <= raw_elapsed + 30
                {
                    // Use the playhead even on a short restart, but never count a large seek.
                    existing.active_watch_secs += pos_delta;
                    if is_paused {
                        existing.paused_secs += (raw_elapsed - pos_delta).clamp(0, 3600);
                    }
                } else if raw_elapsed <= normal_window {
                    if is_paused {
                        existing.paused_secs += raw_elapsed;
                    } else if !recovering || sess.position_ticks.is_none() {
                        existing.active_watch_secs += raw_elapsed;
                    }
                } else if !is_paused {
                    existing.active_watch_secs += poll_iv.clamp(1, 15);
                }

                existing.is_paused = is_paused;
                existing.play_method = play_method;
                existing.position_secs = position_secs;
                if runtime_secs > 0 {
                    existing.runtime_secs = runtime_secs;
                }
                existing.last_seen_at = now;
                existing.messages_unsupported = sess.messages_unsupported;
                if sess.remote_end_point.is_some() {
                    existing.ip_address = sess.remote_end_point;
                }
                if bitrate_kbps.is_some() {
                    existing.bitrate_kbps = bitrate_kbps;
                }
                existing.transcode_speed = sess.transcode.as_ref().and_then(|t| t.framerate);
                if let Some(ref tc) = sess.transcode {
                    if tc.is_video_direct != Some(true) && tc.video_codec.is_some() {
                        existing.target_video_codec = tc.video_codec.clone();
                    }
                    if tc.is_audio_direct != Some(true) && tc.audio_codec.is_some() {
                        existing.target_audio_codec = tc.audio_codec.clone();
                    }
                }
            } else {
                // Brand-new active stream!
                // Ensure the user and media item exist in SQLite immediately even before periodic metadata sync
                if user_id != "unknown" {
                    let _ = self.db.upsert_user(&TrackedUser {
                        user_id: user_id.clone(),
                        server_id: server.id.clone(),
                        username: username.clone(),
                        friendly_name: None,
                        email: None,
                        origin: user_origin.to_string(),
                        is_current_server_user: true,
                        is_admin: false,
                        is_active: true,
                        merged_into: None,
                        created_at: now,
                        last_seen_at: Some(now),
                        is_demo: false,
                    });
                }
                let _ = self.db.upsert_media_item(&MediaItemRecord {
                    item_id: item_id.clone(),
                    server_id: server.id.clone(),
                    library_id: library_id.clone(),
                    title: item_title.clone(),
                    media_type,
                    series_name: item.series_name.clone(),
                    season_name: item.season_name.clone(),
                    season_number: item.parent_index_number,
                    episode_number: item.index_number,
                    production_year: item.production_year,
                    runtime_secs: (runtime_secs > 0).then_some(runtime_secs),
                    container: item.container.clone(),
                    video_codec: v_codec.clone(),
                    audio_codec: a_codec.clone(),
                    resolution: Some(res.clone()),
                    bitrate_kbps,
                    genres: item.genres.clone(),
                    is_demo: false,
                });

                // If playback just started from 0:00 within the last 2 poll intervals, backdate `started_at`
                // and credit the exact `position_secs` already watched prior to the first poll!
                let fresh_from_start = position_secs > 0 && position_secs <= (poll_iv * 2).max(20);
                let started_at = if fresh_from_start {
                    now - chrono::Duration::seconds(position_secs)
                } else {
                    now
                };
                let initial_watch_secs = if is_paused {
                    0
                } else if fresh_from_start {
                    position_secs.max(1)
                } else {
                    poll_iv.clamp(2, 15)
                };

                let fingerprint = compute_live_fingerprint(
                    &server.id,
                    &sess.id,
                    &user_id,
                    &item_id,
                    started_at.timestamp(),
                );

                tracker.insert(
                    session_key.clone(),
                    TrackedLiveSession {
                        session_key: session_key.clone(),
                        fingerprint,
                        server_id: server.id.clone(),
                        server_kind: server_kind_label.to_owned(),
                        jellyfin_session_id: sess.id,
                        user_id,
                        username,
                        item_id,
                        library_id,
                        item_name: item_title,
                        series_name: item.series_name,
                        season_name: item.season_name,
                        season_number: item.parent_index_number,
                        episode_number: item.index_number,
                        production_year: item.production_year,
                        media_type,
                        play_method,
                        is_paused,
                        position_secs,
                        runtime_secs,
                        active_watch_secs: initial_watch_secs,
                        paused_secs: 0,
                        client_name: sess.client.unwrap_or_else(|| "Jellyfin Client".to_string()),
                        device_name: sess.device_name.unwrap_or_else(|| "Device".to_string()),
                        ip_address: sess.remote_end_point,
                        video_codec: v_codec,
                        audio_codec: a_codec,
                        target_video_codec: sess.transcode.as_ref().and_then(|t| {
                            if t.is_video_direct == Some(true) {
                                None
                            } else {
                                t.video_codec.clone()
                            }
                        }),
                        target_audio_codec: sess.transcode.as_ref().and_then(|t| {
                            if t.is_audio_direct == Some(true) {
                                None
                            } else {
                                t.audio_codec.clone()
                            }
                        }),
                        resolution: res,
                        container: item.container,
                        bitrate_kbps,
                        transcode_speed: sess.transcode.as_ref().and_then(|t| t.framerate),
                        started_at,
                        last_seen_at: now,
                        recovering: false,
                        webhook_start_sent: false,
                        persisted_to_history: false,
                        messages_unsupported: sess.messages_unsupported,
                    },
                );
            }

            // Durably checkpoint every active session & continuously upsert into `playback_sessions`!
            if let Some(tracked) = tracker.get_mut(&session_key) {
                let history = (should_record_to_history(tracked) || tracked.persisted_to_history)
                    .then(|| build_playback_record(tracked));
                let send_start = history.is_some() && !tracked.webhook_start_sent;
                tracked.persisted_to_history = history.is_some();
                tracked.webhook_start_sent |= send_start;
                if let Err(err) = self.persist_checkpoint(tracked, history.as_ref()) {
                    if send_start {
                        tracked.webhook_start_sent = false;
                    }
                    return Err(err);
                }
                if let Some(record) = history.filter(|_| send_start) {
                    let eng = self.clone();
                    let summary = format!(
                        "**{}** started watching **{}** ({} · {})",
                        record.username,
                        record.item_name,
                        record.play_method.label(),
                        record.client_name
                    );
                    let is_tc = record.play_method == PlayMethod::Transcode;
                    tokio::spawn(async move {
                        eng.dispatch_webhooks("start", "Playback Started", &summary, is_tc)
                            .await;
                    });
                }
            }
        }

        // Finalize sessions for this server that are no longer reported in `/Sessions`
        let finished_keys: Vec<String> = tracker
            .iter()
            .filter(|(k, v)| v.server_id == server.id && !seen_keys.contains(*k))
            .map(|(k, _)| k.clone())
            .collect();
        for fk in finished_keys {
            if let Some(mut finished) = tracker.remove(&fk) {
                self.finalize_completed_session(finished.clone(), now, poll_iv)?;
                self.db.delete_live_session_checkpoint(&fk)?;
                // A stop event was sent, so a subsequent reconnect can send a new start.
                finished.webhook_start_sent = false;
                recent.push(finished);
            }
        }

        let count_for_server = self.refresh_active_snapshot_for_server(tracker, &server.id, now);

        let prev_failures = self
            .db
            .record_server_poll_success_with_prev_failures(&server.id, None, None)?;
        if prev_failures > 0 {
            info!(
                "Recovered live session recording for '{}' after {} failed poll(s)",
                server.name, prev_failures
            );
        }

        Ok(count_for_server)
    }

    fn persist_checkpoint(
        &self,
        s: &TrackedLiveSession,
        history: Option<&NewPlaybackSession>,
    ) -> Result<()> {
        let json_str = serde_json::to_string(s)?;
        self.db.save_live_progress(
            LiveCheckpoint {
                session_key: &s.session_key,
                fingerprint: &s.fingerprint,
                server_id: &s.server_id,
                jellyfin_session_id: &s.jellyfin_session_id,
                user_id: &s.user_id,
                item_id: &s.item_id,
                started_epoch: s.started_at.timestamp(),
                last_seen_epoch: s.last_seen_at.timestamp(),
                state_json: &json_str,
            },
            history,
        )
    }

    fn refresh_active_snapshot(&self, tracker: &HashMap<String, TrackedLiveSession>) {
        let mut live_snapshot: Vec<ActiveStream> =
            tracker.values().map(to_active_stream_view).collect();
        live_snapshot.sort_by_key(|a| a.started_at);
        if let Ok(mut guard) = self.active_streams.write() {
            *guard = live_snapshot;
        }
        let _ = self.events_tx.send("active_updated".to_string());
    }

    fn refresh_active_snapshot_for_server(
        &self,
        tracker: &HashMap<String, TrackedLiveSession>,
        server_id: &str,
        now: DateTime<Utc>,
    ) -> usize {
        let mut live_snapshot: Vec<ActiveStream> =
            tracker.values().map(to_active_stream_view).collect();
        live_snapshot.sort_by_key(|a| a.started_at);

        let count_for_server = live_snapshot
            .iter()
            .filter(|s| s.server_id == server_id)
            .count();
        let tc_count = live_snapshot
            .iter()
            .filter(|s| s.server_id == server_id && s.play_method == PlayMethod::Transcode)
            .count() as i64;
        let dp_count = live_snapshot
            .iter()
            .filter(|s| s.server_id == server_id && s.play_method == PlayMethod::DirectPlay)
            .count() as i64;
        let total_mbps: f64 = live_snapshot
            .iter()
            .filter(|s| s.server_id == server_id)
            .map(|s| s.bitrate_mbps)
            .sum();

        if count_for_server > 0 {
            let _ = self.db.record_concurrency_sample(
                server_id,
                now,
                count_for_server as i64,
                tc_count,
                dp_count,
                total_mbps,
                false,
            );
        }

        if let Ok(mut guard) = self.active_streams.write() {
            *guard = live_snapshot;
        }
        let _ = self.events_tx.send("active_updated".to_string());
        count_for_server
    }

    fn finalize_completed_session(
        &self,
        mut s: TrackedLiveSession,
        stopped_observed_at: DateTime<Utc>,
        poll_interval_secs: i64,
    ) -> Result<()> {
        // Account for watch time between the final poll tick and stream stop
        if !s.is_paused && poll_interval_secs > 0 {
            let since_last = (stopped_observed_at - s.last_seen_at).num_seconds().max(0);
            if since_last <= (poll_interval_secs * 3).max(45) {
                let tail_credit = if s.runtime_secs > 0 {
                    let rem = s.runtime_secs - s.position_secs;
                    if rem > 0 && rem <= poll_interval_secs.max(10) {
                        s.position_secs = s.runtime_secs;
                        rem
                    } else {
                        (since_last / 2).clamp(0, poll_interval_secs)
                    }
                } else {
                    (since_last / 2).clamp(0, poll_interval_secs)
                };
                s.active_watch_secs += tail_credit;
                s.last_seen_at += chrono::Duration::seconds(tail_credit.min(since_last));
            }
        }

        if !should_record_to_history(&s) && !s.persisted_to_history {
            return Ok(());
        }

        let record = build_playback_record(&s);
        self.db.upsert_live_playback_session(&record)?;

        // Fire stop webhooks asynchronously if configured
        let eng = self.clone();
        let summary = format!(
            "**{}** finished watching **{}** ({} · {})",
            record.username,
            record.item_name,
            crate::charts::fmt_duration_short(record.duration_secs),
            record.play_method.label()
        );
        let is_tc = record.play_method == PlayMethod::Transcode;
        tokio::spawn(async move {
            eng.dispatch_webhooks("stop", "Playback Completed", &summary, is_tc)
                .await;
        });

        Ok(())
    }

    /// Stops/terminates an active playback stream (`POST /Sessions/{id}/Playing/Stop`, or Plex's terminate endpoint).
    pub async fn stop_active_stream(
        &self,
        server: &MediaServer,
        jellyfin_session_id: &str,
    ) -> Result<()> {
        if server.is_plex() {
            return self.stop_plex_stream(server, jellyfin_session_id).await;
        }
        let base = server.url.trim_end_matches('/');
        let url = format!("{base}/Sessions/{jellyfin_session_id}/Playing/Stop");
        self.http
            .post(&url)
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            .send()
            .await?
            .error_for_status()
            .context("Server rejected stream stop command")?;
        Ok(())
    }

    /// Sends an on-screen OSD message to an active Jellyfin or Ferrofin client (`POST /Sessions/{id}/Message`).
    pub async fn send_stream_message(
        &self,
        server: &MediaServer,
        jellyfin_session_id: &str,
        header_text: &str,
        text: &str,
    ) -> Result<MessageDelivery> {
        if server.is_plex() {
            anyhow::bail!("Plex does not support on-screen messages");
        }
        let text = text.trim();
        if text.is_empty() {
            anyhow::bail!("Enter a message to send");
        }
        // Always send, even if the player looks unreachable: this only decides what to report.
        let delivery = match self.fetch_raw_sessions(server).await {
            Ok(sessions) => sessions
                .iter()
                .find(|s| val_str(s, &["Id", "id"]).as_deref() == Some(jellyfin_session_id))
                .map_or(MessageDelivery::Sent, message_delivery),
            Err(err) => {
                debug!("Could not check message support: {err:#}");
                MessageDelivery::Sent
            }
        };
        let base = server.url.trim_end_matches('/');
        let url = format!("{base}/Sessions/{jellyfin_session_id}/Message");
        self.http
            .post(&url)
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            // No TimeoutMs: with one, web-based players show a toast without the header that
            // vanishes after 3 seconds. Without one they show a dialog until it is dismissed.
            .json(&serde_json::json!({
                "Header": header_text,
                "Text": text
            }))
            .send()
            .await?
            .error_for_status()
            .context("Server rejected OSD message")?;
        Ok(delivery)
    }

    /// Pulls historical watch sessions directly from a Jellyfin server's *Playback Reporting* plugin
    /// (`/user_usage_stats/submit_custom_query`) if installed.
    pub async fn pull_playback_reporting_history(&self, server: &MediaServer) -> Result<usize> {
        #[derive(Deserialize)]
        struct PrQueryResp {
            results: Option<Vec<Vec<serde_json::Value>>>,
        }

        if server.is_plex() {
            anyhow::bail!(
                "Plex has no Playback Reporting plugin. Import a Tautulli backup instead"
            );
        }

        let base = server.url.trim_end_matches('/');
        let url = format!("{base}/user_usage_stats/submit_custom_query");
        let resp = self
            .http
            .post(&url)
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            .json(&serde_json::json!({
                "CustomQueryString": "SELECT DateCreated, UserId, ItemId, ItemType, ItemName, PlaybackMethod, ClientName, DeviceName, PlayDuration FROM PlaybackActivity ORDER BY DateCreated DESC LIMIT 50000"
            }))
            .send()
            .await
            .context("Failed reaching /user_usage_stats/submit_custom_query")?;

        if !resp.status().is_success() {
            anyhow::bail!(
                "Playback Reporting plugin endpoint returned HTTP {} (ensure the Playback Reporting plugin is installed on this server)",
                resp.status()
            );
        }

        let parsed: PrQueryResp = resp
            .json()
            .await
            .context("Unexpected JSON from Playback Reporting plugin")?;
        let rows = parsed.results.unwrap_or_default();
        if rows.is_empty() {
            return Ok(0);
        }

        let mut tsv_buf = String::with_capacity(rows.len() * 96);
        for r in rows {
            if r.len() < 9 {
                continue;
            }
            let cell = |idx: usize| -> String {
                match &r[idx] {
                    serde_json::Value::String(s) => s.replace(['\t', '\n', '\r'], " "),
                    serde_json::Value::Number(n) => n.to_string(),
                    _ => String::new(),
                }
            };
            tsv_buf.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                cell(0),
                cell(1),
                cell(2),
                cell(3),
                cell(4),
                cell(5),
                cell(6),
                cell(7),
                cell(8)
            ));
        }

        let report = crate::importer::import_bytes(
            &self.db,
            &format!("{}_playback_reporting.tsv", server.name),
            tsv_buf.as_bytes(),
            &crate::importer::ImportOptions {
                override_server_id: Some(server.id.clone()),
                auto_match_users: true,
            },
        )?;
        Ok(report.sessions_imported)
    }

    pub async fn send_webhook_payload(
        &self,
        wh: &WebhookConfig,
        title: &str,
        message: &str,
    ) -> Result<()> {
        let body = match wh.kind.as_str() {
            "discord" => serde_json::json!({
                "username": "Octistat Telemetry",
                "embeds": [{
                    "title": title,
                    "description": message,
                    "color": 2282478
                }]
            }),
            "slack" => serde_json::json!({
                "text": format!("*{title}*\n{message}")
            }),
            _ => serde_json::json!({
                "source": "octistat",
                "title": title,
                "message": message,
                "timestamp": Utc::now().to_rfc3339()
            }),
        };

        self.http
            .post(&wh.url)
            .json(&body)
            .send()
            .await?
            .error_for_status()
            .context("Webhook endpoint returned non-2xx status")?;
        Ok(())
    }

    pub async fn dispatch_webhooks(
        &self,
        event: &str,
        title: &str,
        message: &str,
        is_transcode: bool,
    ) {
        let Ok(hooks) = self.db.list_webhooks() else {
            return;
        };
        for wh in hooks {
            if !wh.enabled {
                continue;
            }
            let should_send = (event == "start" && wh.on_play_start)
                || (event == "stop" && wh.on_play_stop)
                || (is_transcode && wh.on_transcode);
            if should_send {
                let _ = self.send_webhook_payload(&wh, title, message).await;
            }
        }
    }
}

fn compute_live_fingerprint(
    server_id: &str,
    jellyfin_session_id: &str,
    user_id: &str,
    item_id: &str,
    started_epoch: i64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!(
        "live:{server_id}:{jellyfin_session_id}:{user_id}:{item_id}:{started_epoch}"
    ));
    format!("live:{}", hex::encode(&hasher.finalize()[..16]))
}

fn compute_completion_pct(s: &TrackedLiveSession) -> f64 {
    if s.runtime_secs > 0 {
        ((s.position_secs.max(s.active_watch_secs) as f64) / (s.runtime_secs as f64) * 100.0)
            .clamp(0.0, 100.0)
    } else {
        100.0
    }
}

/// Ignores ultra-brief accidental clicks (< 10s watched) on long videos while still recording
/// short songs/interludes/clips (>= 3s watched and >= 50% of runtime completed).
fn should_record_to_history(s: &TrackedLiveSession) -> bool {
    if s.active_watch_secs >= 10 {
        return true;
    }
    if s.runtime_secs > 0 && s.active_watch_secs >= 3 && compute_completion_pct(s) >= 50.0 {
        return true;
    }
    false
}

fn build_playback_record(s: &TrackedLiveSession) -> NewPlaybackSession {
    let pct = compute_completion_pct(s);
    let completed = pct >= 85.0;
    let source = if is_plex_product(&s.server_kind) {
        "live_plex".to_string()
    } else if s.server_kind.to_ascii_lowercase().contains("ferrofin") {
        "live_ferrofin".to_string()
    } else {
        "live_jellyfin".to_string()
    };

    NewPlaybackSession {
        fingerprint: s.fingerprint.clone(),
        server_id: s.server_id.clone(),
        user_id: s.user_id.clone(),
        username: s.username.clone(),
        item_id: s.item_id.clone(),
        library_id: s.library_id.clone(),
        media_type: s.media_type,
        item_name: s.item_name.clone(),
        series_name: s.series_name.clone(),
        season_name: s.season_name.clone(),
        season_number: s.season_number,
        episode_number: s.episode_number,
        started_at: s.started_at,
        ended_at: s.last_seen_at.max(s.started_at),
        duration_secs: s.active_watch_secs.max(1),
        paused_secs: s.paused_secs.max(0),
        runtime_secs: (s.runtime_secs > 0).then_some(s.runtime_secs),
        percent_complete: pct,
        completed,
        play_method: s.play_method,
        client_name: s.client_name.clone(),
        device_name: s.device_name.clone(),
        platform: None,
        ip_address: s.ip_address.clone(),
        video_codec: s.video_codec.clone(),
        audio_codec: s.audio_codec.clone(),
        target_video_codec: s.target_video_codec.clone(),
        target_audio_codec: s.target_audio_codec.clone(),
        resolution: Some(s.resolution.clone()),
        container: s.container.clone(),
        bitrate_kbps: s.bitrate_kbps,
        source,
        is_demo: false,
    }
}

// ============================================================================
// Schema-Tolerant JSON Helpers for Jellyfin (`PascalCase`) & Ferrofin (`camelCase`)
// ============================================================================

fn extract_json_array<'a>(val: &'a Value, wrapper_keys: &[&str]) -> Option<&'a [Value]> {
    if let Some(arr) = val.as_array() {
        return Some(arr.as_slice());
    }
    if let Some(obj) = val.as_object() {
        for k in wrapper_keys {
            if let Some(arr) = obj.get(*k).and_then(Value::as_array) {
                return Some(arr.as_slice());
            }
        }
    }
    None
}

fn val_str(val: &Value, keys: &[&str]) -> Option<String> {
    let obj = val.as_object()?;
    for k in keys {
        if let Some(v) = obj.get(*k) {
            match v {
                Value::String(s) => return Some(s.clone()),
                Value::Number(n) => return Some(n.to_string()),
                _ => {}
            }
        }
    }
    None
}

fn val_i64(val: &Value, keys: &[&str]) -> Option<i64> {
    let obj = val.as_object()?;
    for k in keys {
        if let Some(v) = obj.get(*k) {
            match v {
                Value::Number(n) => {
                    if let Some(i) = n.as_i64() {
                        return Some(i);
                    }
                    if let Some(u) = n.as_u64() {
                        return i64::try_from(u).ok();
                    }
                    if let Some(f) = n.as_f64() {
                        return Some(f.round() as i64);
                    }
                }
                Value::String(s) => {
                    let trimmed = s.trim();
                    if let Ok(i) = trimmed.parse::<i64>() {
                        return Some(i);
                    }
                    if let Ok(f) = trimmed.parse::<f64>() {
                        return Some(f.round() as i64);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn val_i32(val: &Value, keys: &[&str]) -> Option<i32> {
    val_i64(val, keys).and_then(|v| i32::try_from(v).ok())
}

fn val_f64(val: &Value, keys: &[&str]) -> Option<f64> {
    let obj = val.as_object()?;
    for k in keys {
        if let Some(v) = obj.get(*k) {
            match v {
                Value::Number(n) => {
                    if let Some(f) = n.as_f64() {
                        return Some(f);
                    }
                }
                Value::String(s) => {
                    if let Ok(f) = s.trim().parse::<f64>() {
                        return Some(f);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn val_bool(val: &Value, keys: &[&str]) -> Option<bool> {
    let obj = val.as_object()?;
    for k in keys {
        if let Some(v) = obj.get(*k) {
            match v {
                Value::Bool(b) => return Some(*b),
                Value::Number(n) => return Some(n.as_i64().unwrap_or(0) != 0),
                Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => return Some(true),
                    "false" | "0" | "no" => return Some(false),
                    _ => {}
                },
                _ => {}
            }
        }
    }
    None
}

fn item_genres(item: &Value) -> Option<String> {
    [
        "Genres",
        "genres",
        "GenreItems",
        "genreItems",
        "Genre",
        "genre",
    ]
    .iter()
    .find_map(|key| item.get(*key).and_then(crate::preferences::tags))
}

/// Jellyfin and Ferrofin accept a message for any session and drop it silently when the player
/// cannot receive it, so the session itself is the only evidence of delivery.
fn message_delivery(session: &Value) -> MessageDelivery {
    let connected = val_bool(session, &["SupportsRemoteControl", "supportsRemoteControl"]);
    let commands = session
        .get("SupportedCommands")
        .or_else(|| session.get("supportedCommands"))
        .or_else(|| session.pointer("/Capabilities/SupportedCommands"))
        .and_then(Value::as_array);
    let declared = commands.map(|list| list.iter().any(|c| c.as_str() == Some("DisplayMessage")));
    match (declared, connected) {
        (Some(false), _) => MessageDelivery::Unsupported,
        (_, Some(false)) => MessageDelivery::NotConnected,
        // Older servers may omit these fields. Trust the accepted request then.
        _ => MessageDelivery::Sent,
    }
}

fn parse_playing_session_dto(entry: &Value) -> Option<ParsedSessionDto> {
    let item_val = entry
        .get("NowPlayingItem")
        .or_else(|| entry.get("nowPlayingItem"))
        .or_else(|| entry.get("now_playing_item"))?;
    if !item_val.is_object() {
        return None;
    }

    let sess_id =
        val_str(entry, &["Id", "id", "SessionId", "sessionId"]).filter(|s| !s.trim().is_empty())?;
    let item_id =
        val_str(item_val, &["Id", "id", "ItemId", "itemId"]).filter(|s| !s.trim().is_empty())?;

    let play_state = entry
        .get("PlayState")
        .or_else(|| entry.get("playState"))
        .or_else(|| entry.get("play_state"));

    let position_ticks = play_state
        .and_then(|ps| val_i64(ps, &["PositionTicks", "positionTicks", "position_ticks"]))
        .or_else(|| val_i64(entry, &["PositionTicks", "positionTicks"]));
    let is_paused = play_state
        .and_then(|ps| val_bool(ps, &["IsPaused", "isPaused", "is_paused"]))
        .or_else(|| val_bool(entry, &["IsPaused", "isPaused"]))
        .unwrap_or(false);
    let play_method = play_state
        .and_then(|ps| val_str(ps, &["PlayMethod", "playMethod", "play_method"]))
        .or_else(|| val_str(entry, &["PlayMethod", "playMethod"]));

    let mut media_streams = Vec::new();
    if let Some(ms_arr) = item_val
        .get("MediaStreams")
        .or_else(|| item_val.get("mediaStreams"))
        .or_else(|| entry.get("NowPlayingMediaStreams"))
        .and_then(Value::as_array)
    {
        for ms in ms_arr {
            media_streams.push(ParsedMediaStreamDto {
                stream_type: val_str(ms, &["Type", "type"]),
                codec: val_str(ms, &["Codec", "codec"]),
                width: val_i64(ms, &["Width", "width"]),
                height: val_i64(ms, &["Height", "height"]),
                video_range: val_str(ms, &["VideoRange", "videoRange"]),
                video_range_type: val_str(ms, &["VideoRangeType", "videoRangeType"]),
                bit_rate: val_i64(ms, &["BitRate", "bitRate", "Bitrate", "bitrate"]),
            });
        }
    }

    let transcode = entry
        .get("TranscodingInfo")
        .or_else(|| entry.get("transcodingInfo"))
        .or_else(|| entry.get("transcoding_info"))
        .filter(|v| v.is_object())
        .map(|tc| ParsedTranscodeDto {
            audio_codec: val_str(tc, &["AudioCodec", "audioCodec"]),
            video_codec: val_str(tc, &["VideoCodec", "videoCodec"]),
            bitrate: val_i64(tc, &["Bitrate", "bitrate", "BitRate", "bitRate"]),
            framerate: val_f64(
                tc,
                &["Framerate", "framerate", "TranscodeSpeed", "transcodeSpeed"],
            ),
            is_video_direct: val_bool(tc, &["IsVideoDirect", "isVideoDirect"]),
            is_audio_direct: val_bool(tc, &["IsAudioDirect", "isAudioDirect"]),
        });

    let item = ParsedNowPlayingDto {
        genres: item_genres(item_val),
        id: item_id,
        parent_id: val_str(
            item_val,
            &["LibraryId", "libraryId", "ParentId", "parentId"],
        ),
        name: val_str(item_val, &["Name", "name", "Title", "title"]),
        item_type: val_str(item_val, &["Type", "type", "MediaType", "mediaType"]),
        series_name: val_str(item_val, &["SeriesName", "seriesName"]),
        season_name: val_str(item_val, &["SeasonName", "seasonName"]),
        parent_index_number: val_i32(
            item_val,
            &[
                "ParentIndexNumber",
                "parentIndexNumber",
                "SeasonNumber",
                "seasonNumber",
            ],
        ),
        index_number: val_i32(
            item_val,
            &[
                "IndexNumber",
                "indexNumber",
                "EpisodeNumber",
                "episodeNumber",
            ],
        ),
        production_year: val_i32(item_val, &["ProductionYear", "productionYear"]),
        run_time_ticks: val_i64(item_val, &["RunTimeTicks", "runTimeTicks", "RuntimeTicks"]),
        container: val_str(item_val, &["Container", "container"]),
        bitrate: val_i64(item_val, &["Bitrate", "bitrate", "BitRate", "bitRate"]),
        width: val_i64(item_val, &["Width", "width"]),
        height: val_i64(item_val, &["Height", "height"]),
        media_streams,
    };

    Some(ParsedSessionDto {
        id: sess_id,
        user_id: val_str(entry, &["UserId", "userId", "user_id"]),
        user_name: val_str(entry, &["UserName", "userName", "Username", "username"]),
        client: val_str(entry, &["Client", "client", "ApplicationName"]),
        device_name: val_str(entry, &["DeviceName", "deviceName", "device_name"]),
        remote_end_point: val_str(
            entry,
            &[
                "RemoteEndPoint",
                "remoteEndPoint",
                "RemoteEndpoint",
                "remoteEndpoint",
                "IpAddress",
                "ipAddress",
            ],
        ),
        position_ticks,
        is_paused,
        play_method,
        bitrate_kbps: None,
        item,
        transcode,
        messages_unsupported: message_delivery(entry) == MessageDelivery::Unsupported,
    })
}

fn to_active_stream_view(s: &TrackedLiveSession) -> ActiveStream {
    let episode_label = match (s.season_number, s.episode_number) {
        (Some(sn), Some(en)) => Some(format!("S{sn:02}E{en:02}")),
        _ => s.season_name.clone(),
    };
    let v_src = s.video_codec.as_deref().unwrap_or("Direct").to_uppercase();
    let video_pipeline = if s.play_method == PlayMethod::Transcode
        && let Some(ref tv) = s.target_video_codec
    {
        format!("{v_src} → {}", tv.to_uppercase())
    } else {
        format!("{v_src} (Direct)")
    };

    let a_src = s.audio_codec.as_deref().unwrap_or("Audio").to_uppercase();
    let audio_pipeline = if s.play_method == PlayMethod::Transcode
        && let Some(ref ta) = s.target_audio_codec
    {
        format!("{a_src} → {}", ta.to_uppercase())
    } else {
        format!("{a_src} (Direct)")
    };

    let bitrate_mbps = s.bitrate_kbps.unwrap_or(8_000) as f64 / 1000.0;

    ActiveStream {
        session_key: s.session_key.clone(),
        jellyfin_session_id: s.jellyfin_session_id.clone(),
        server_id: s.server_id.clone(),
        server_kind: s.server_kind.clone(),
        user_id: s.user_id.clone(),
        username: s.username.clone(),
        item_id: s.item_id.clone(),
        item_name: s.item_name.clone(),
        series_name: s.series_name.clone(),
        episode_label,
        media_type: s.media_type,
        play_method: s.play_method,
        is_paused: s.is_paused,
        position_secs: s.position_secs,
        runtime_secs: s.runtime_secs,
        active_watch_secs: s.active_watch_secs,
        paused_secs: s.paused_secs,
        client_name: s.client_name.clone(),
        device_name: s.device_name.clone(),
        ip_address: s.ip_address.clone(),
        video_pipeline,
        audio_pipeline,
        resolution: s.resolution.clone(),
        bitrate_mbps: (bitrate_mbps * 10.0).round() / 10.0,
        transcode_speed: s.transcode_speed,
        started_at: s.started_at,
        messages_unsupported: s.messages_unsupported,
    }
}

fn extract_media_stream_specs(
    streams: &[ParsedMediaStreamDto],
    fallback_w: Option<i64>,
    fallback_h: Option<i64>,
) -> (Option<String>, Option<String>, String, Option<i64>) {
    let mut v_codec = None;
    let mut a_codec = None;
    let mut w = fallback_w;
    let mut h = fallback_h;
    let mut hdr = false;
    let mut br = None;

    for ms in streams {
        let st = ms.stream_type.as_deref().unwrap_or("");
        if st.eq_ignore_ascii_case("Video") && v_codec.is_none() {
            v_codec = ms.codec.clone();
            w = ms.width.or(w);
            h = ms.height.or(h);
            br = ms.bit_rate.or(br);
            for vr in [&ms.video_range, &ms.video_range_type]
                .into_iter()
                .flatten()
            {
                let clean = vr.trim();
                if !clean.is_empty()
                    && !clean.eq_ignore_ascii_case("SDR")
                    && !clean.eq_ignore_ascii_case("Unknown")
                    && clean != "0"
                {
                    hdr = true;
                }
            }
        } else if st.eq_ignore_ascii_case("Audio") && a_codec.is_none() {
            a_codec = ms.codec.clone();
            if br.is_none() {
                br = ms.bit_rate;
            }
        }
    }

    let res = classify_resolution(w, h, hdr);
    (v_codec, a_codec, res, br)
}

pub fn classify_resolution(width: Option<i64>, height: Option<i64>, hdr: bool) -> String {
    let w = width.unwrap_or(0);
    let h = height.unwrap_or(0);
    let base = if w >= 3600 || h >= 2000 {
        "4K"
    } else if w >= 2400 || h >= 1350 {
        "1440p"
    } else if w >= 1800 || h >= 1000 {
        "1080p"
    } else if w >= 1200 || h >= 680 {
        "720p"
    } else if w > 0 || h > 0 {
        "SD"
    } else {
        "1080p"
    };
    if hdr && base == "4K" {
        "4K HDR".to_string()
    } else {
        base.to_string()
    }
}

pub fn normalize_uuid_str(raw: &str) -> String {
    let trimmed = raw.trim();
    // Strip hyphens for consistent Jellyfin/Jellystat ID comparison when 32/36 hex chars
    let hex_only: String = trimmed.chars().filter(|c| *c != '-').collect();
    if hex_only.len() == 32 && hex_only.chars().all(|c| c.is_ascii_hexdigit()) {
        hex_only.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}
