use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerKind {
    Jellyfin,
    Ferrofin,
    Plex,
    Auto,
}

pub fn is_plex_product(product: &str) -> bool {
    product.to_ascii_lowercase().contains("plex")
}

impl ServerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Jellyfin => "jellyfin",
            Self::Ferrofin => "ferrofin",
            Self::Plex => "plex",
            Self::Auto => "auto",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ferrofin" => Self::Ferrofin,
            "jellyfin" => Self::Jellyfin,
            "plex" => Self::Plex,
            _ => Self::Auto,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Jellyfin => "Jellyfin",
            Self::Ferrofin => "Ferrofin",
            Self::Plex => "Plex",
            Self::Auto => "Auto-Detect",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaServer {
    pub id: String,
    pub name: String,
    pub url: String,
    pub api_key: String,
    pub kind: ServerKind,
    pub detected_product: Option<String>,
    pub detected_version: Option<String>,
    pub poll_interval_secs: i64,
    pub enabled: bool,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_error_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub consecutive_failures: i64,
}

impl MediaServer {
    pub const DEFAULT_POLL_SECS: i64 = 5;

    pub fn new(name: String, url: &str, api_key: String, kind: ServerKind) -> Self {
        Self {
            id: format!("srv_{}", uuid::Uuid::new_v4().simple()),
            name,
            url: Self::normalized_url(url),
            api_key,
            kind,
            detected_product: None,
            detected_version: None,
            poll_interval_secs: Self::DEFAULT_POLL_SECS,
            enabled: true,
            last_sync_at: None,
            last_error: None,
            last_error_at: None,
            consecutive_failures: 0,
        }
    }

    /// Plex accounts live on plex.tv, so these servers cannot verify a username and password.
    pub fn is_plex(&self) -> bool {
        match self.kind {
            ServerKind::Plex => true,
            ServerKind::Auto => self
                .detected_product
                .as_deref()
                .is_some_and(is_plex_product),
            _ => false,
        }
    }

    pub fn normalized_url(raw: &str) -> String {
        // Canonicalize host casing and default ports, preserving case-sensitive base paths.
        let raw = raw.trim();
        // People also paste what their browser shows. Requests add their own paths to the base
        // address, and a token in it would end up in error messages.
        let parsed = reqwest::Url::parse(raw).map(|mut url| {
            let from_plex = url
                .query_pairs()
                .any(|(key, _)| key.eq_ignore_ascii_case("x-plex-token"));
            url.set_query(None);
            url.set_fragment(None);
            if from_plex {
                url.set_path("");
            }
            let path = url
                .path()
                .trim_end_matches("index.html")
                .trim_end_matches('/');
            if let Some(base) = path.strip_suffix("/web").map(str::to_owned) {
                url.set_path(&base);
            }
            url
        });
        parsed
            .as_ref()
            .map_or(raw, |u| u.as_str())
            .trim_end_matches('/')
            .to_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaType {
    Movie,
    Episode,
    Audio,
    LiveTv,
    Other,
}

impl MediaType {
    pub fn from_loose(s: &str) -> Self {
        let lower = s.trim().to_ascii_lowercase();
        match lower.as_str() {
            "movie" | "movies" | "film" | "musicvideo" | "video" => Self::Movie,
            "episode" | "episodes" | "series" | "tvshow" | "tvshows" | "show" | "shows" => {
                Self::Episode
            }
            "audio" | "music" | "track" | "tracks" | "song" | "artist" | "album" | "audiobook"
            | "book" => Self::Audio,
            "livetv" | "tvchannel" | "channel" | "live" => Self::LiveTv,
            _ => Self::Other,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Movie => "Movie",
            Self::Episode => "Episode",
            Self::Audio => "Audio",
            Self::LiveTv => "LiveTv",
            Self::Other => "Other",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Movie => "Movies",
            Self::Episode => "TV Episodes",
            Self::Audio => "Music / Audio",
            Self::LiveTv => "Live TV",
            Self::Other => "Other",
        }
    }

    pub fn color(&self) -> &'static str {
        match self {
            Self::Movie => "#86a6df",
            Self::Episode => "#74d6bd",
            Self::Audio => "#e6bf83",
            Self::LiveTv => "#c3b4d6", // Amber
            Self::Other => "#94a3b8",  // Slate
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlayMethod {
    DirectPlay,
    DirectStream,
    Transcode,
}

impl PlayMethod {
    pub fn from_loose(s: &str) -> Self {
        let lower = s.trim().to_ascii_lowercase();
        if lower.contains("transcod") {
            Self::Transcode
        } else if lower.contains("directstream")
            || lower.contains("direct stream")
            || lower == "copy"
            || lower.contains("remux")
        {
            Self::DirectStream
        } else {
            Self::DirectPlay
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DirectPlay => "DirectPlay",
            Self::DirectStream => "DirectStream",
            Self::Transcode => "Transcode",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::DirectPlay => "Direct Play",
            Self::DirectStream => "Direct Stream",
            Self::Transcode => "Transcode",
        }
    }

    pub fn color(&self) -> &'static str {
        match self {
            Self::DirectPlay => "#74d6bd",
            Self::DirectStream => "#e6bf83",
            Self::Transcode => "#fc9999",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackedUser {
    pub user_id: String,
    pub server_id: String,
    pub username: String,
    pub friendly_name: Option<String>,
    pub email: Option<String>,
    pub origin: String, // "jellyfin", "ferrofin", "plex", "jellystat", "tautulli_plex", "local", "demo"
    pub is_current_server_user: bool,
    pub is_admin: bool,
    pub is_active: bool,
    pub merged_into: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub is_demo: bool,
}

impl TrackedUser {
    pub fn display_name(&self) -> &str {
        if let Some(ref f) = self.friendly_name
            && !f.trim().is_empty()
        {
            return f.as_str();
        }
        &self.username
    }

    pub fn origin_badge(&self) -> &'static str {
        match self.origin.as_str() {
            "ferrofin" => "Ferrofin",
            "jellyfin" => "Jellyfin",
            "jellystat" => "Jellystat",
            "plex" => "Plex",
            "tautulli_plex" | "tautulli" => "Tautulli / Plex",
            "demo" => "Demo",
            _ => "Local",
        }
    }
}

/// A person and the media server accounts they can sign in with.
#[derive(Debug, Clone)]
pub struct Person {
    pub user_id: String,
    pub name: String,
    pub accounts: Vec<SignInAccount>,
    /// Combined profiles that only hold history, such as Tautulli imports.
    pub imported_accounts: usize,
}

impl Person {
    /// The person's account, if it is their only one and could join somebody else.
    pub fn only_account(&self) -> Option<&SignInAccount> {
        match self.accounts.as_slice() {
            [account] if account.user_id == self.user_id => Some(account),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SignInAccount {
    pub user_id: String,
    pub username: String,
    pub is_plex: bool,
    pub is_admin: bool,
    pub sign_in_allowed: bool,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub server_name: Option<String>,
    pub plays: i64,
}

impl SignInAccount {
    pub fn service(&self) -> &'static str {
        if self.is_plex { "Plex" } else { "Jellyfin" }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserIdentityLink {
    pub source_user_id: String,
    pub source_username: String,
    pub source_origin: String,
    pub target_user_id: String,
    pub target_username: String,
    /// The account this one was linked to directly. Differs from the target when that account is itself linked.
    pub parent_user_id: String,
    pub matched_by: String, // "manual", "auto_username"
    pub linked_sessions: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserMatchSuggestion {
    pub source_user: TrackedUser,
    pub source_session_count: i64,
    pub source_watch_secs: i64,
    pub suggested_target_id: Option<String>,
    pub suggested_target_name: Option<String>,
    pub match_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchbayNode {
    pub user_id: String,
    pub display_name: String,
    pub raw_username: String,
    pub origin_badge: String,
    pub is_current_server_user: bool,
    pub raw_session_count: i64,
    pub raw_watch_secs: i64,
    pub unified_session_count: i64,
    pub unified_watch_secs: i64,
    pub merged_into: Option<String>,
    pub suggested_target_id: Option<String>,
    pub suggestion_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchbayColumn {
    pub column_id: String,
    pub title: String,
    pub subtitle: String,
    pub badge_style: String, // "amber", "violet", "cyan", "slate"
    pub is_target_column: bool,
    pub nodes: Vec<PatchbayNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityPatchbayData {
    pub columns: Vec<PatchbayColumn>,
    pub active_links: Vec<UserIdentityLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchLinkPair {
    pub source_user_id: String,
    pub target_user_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatchIdentityChanges {
    #[serde(default)]
    pub links: Vec<BatchLinkPair>,
    #[serde(default)]
    pub unlinks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryRecord {
    pub library_id: String,
    pub server_id: String,
    pub name: String,
    pub collection_type: String,
    pub item_count: i64,
    pub total_runtime_secs: i64,
    pub total_size_bytes: i64,
    pub is_demo: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItemRecord {
    pub item_id: String,
    pub server_id: String,
    pub library_id: Option<String>,
    pub title: String,
    pub media_type: MediaType,
    pub series_name: Option<String>,
    pub season_name: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub production_year: Option<i32>,
    pub runtime_secs: Option<i64>,
    pub container: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub resolution: Option<String>,
    pub bitrate_kbps: Option<i64>,
    pub genres: Option<String>,
    pub is_demo: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybackSession {
    pub id: i64,
    pub fingerprint: String,
    pub server_id: String,
    pub user_id: String,
    pub username: String,
    pub raw_user_id: String,
    pub raw_username: String,
    pub item_id: String,
    pub library_id: Option<String>,
    pub media_type: MediaType,
    pub item_name: String,
    pub series_name: Option<String>,
    pub season_name: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub duration_secs: i64,
    pub paused_secs: i64,
    pub runtime_secs: Option<i64>,
    pub percent_complete: f64,
    pub completed: bool,
    pub play_method: PlayMethod,
    pub client_name: String,
    pub device_name: String,
    pub platform: Option<String>,
    pub ip_address: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub target_video_codec: Option<String>,
    pub target_audio_codec: Option<String>,
    pub resolution: Option<String>,
    pub container: Option<String>,
    pub bitrate_kbps: Option<i64>,
    pub source: String, // "live_jellyfin", "live_ferrofin", "live_plex", "jellystat_json", "jellystat_jsonl", "jellystat_bac", "tautulli_db", "tautulli_csv", "tautulli_json", "playback_reporting", "demo"
    pub is_demo: bool,
}

impl PlaybackSession {
    /// Plays rebuilt from watch history or activity logs carry this marker in their client name.
    /// The real client and play method are unknown.
    pub fn is_estimated(&self) -> bool {
        self.client_name.ends_with("(estimated)")
    }

    pub fn source_badge(&self) -> &'static str {
        match self.source.as_str() {
            "live_ferrofin" => "Ferrofin",
            "live_plex" => "Plex",
            "live_jellyfin" | "live" => "Jellyfin",
            s if s.starts_with("jellystat") => "Jellystat",
            s if s.starts_with("tautulli") => "Plex / Tautulli",
            "plex_history" => "Plex history (estimated)",
            "playback_reporting" => "Playback Reporting",
            "demo" => "Demo",
            _ => "Imported",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewPlaybackSession {
    pub fingerprint: String,
    pub server_id: String,
    pub user_id: String,
    pub username: String,
    pub item_id: String,
    pub library_id: Option<String>,
    pub media_type: MediaType,
    pub item_name: String,
    pub series_name: Option<String>,
    pub season_name: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub duration_secs: i64,
    pub paused_secs: i64,
    pub runtime_secs: Option<i64>,
    pub percent_complete: f64,
    pub completed: bool,
    pub play_method: PlayMethod,
    pub client_name: String,
    pub device_name: String,
    pub platform: Option<String>,
    pub ip_address: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub target_video_codec: Option<String>,
    pub target_audio_codec: Option<String>,
    pub resolution: Option<String>,
    pub container: Option<String>,
    pub bitrate_kbps: Option<i64>,
    pub source: String,
    pub is_demo: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveStream {
    pub session_key: String,
    pub jellyfin_session_id: String,
    pub server_id: String,
    pub server_kind: String,
    pub user_id: String,
    pub username: String,
    pub item_id: String,
    pub item_name: String,
    pub series_name: Option<String>,
    pub episode_label: Option<String>,
    pub media_type: MediaType,
    pub play_method: PlayMethod,
    pub is_paused: bool,
    pub position_secs: i64,
    pub runtime_secs: i64,
    pub active_watch_secs: i64,
    pub paused_secs: i64,
    pub client_name: String,
    pub device_name: String,
    pub ip_address: Option<String>,
    pub video_pipeline: String,
    pub audio_pipeline: String,
    pub resolution: String,
    pub bitrate_mbps: f64,
    pub transcode_speed: Option<f64>,
    pub started_at: DateTime<Utc>,
    /// The player told its server that it cannot show on-screen messages.
    #[serde(default)]
    pub messages_unsupported: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeRange {
    Days7,
    Days30,
    Days90,
    Days365,
    All,
}

impl TimeRange {
    pub fn from_param(s: Option<&str>) -> Self {
        match s.unwrap_or("30d").trim().to_ascii_lowercase().as_str() {
            "7d" | "7" => Self::Days7,
            "30d" | "30" => Self::Days30,
            "90d" | "90" => Self::Days90,
            "365d" | "1y" | "365" => Self::Days365,
            "all" | "max" => Self::All,
            _ => Self::Days30,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Days7 => "7d",
            Self::Days30 => "30d",
            Self::Days90 => "90d",
            Self::Days365 => "365d",
            Self::All => "all",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Days7 => "Last 7 Days",
            Self::Days30 => "Last 30 Days",
            Self::Days90 => "Last 90 Days",
            Self::Days365 => "Last 12 Months",
            Self::All => "All Time",
        }
    }

    pub fn days(&self) -> Option<i64> {
        match self {
            Self::Days7 => Some(7),
            Self::Days30 => Some(30),
            Self::Days90 => Some(90),
            Self::Days365 => Some(365),
            Self::All => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyMediaStack {
    pub date: NaiveDate,
    pub movie_secs: i64,
    pub episode_secs: i64,
    pub audio_secs: i64,
    pub other_secs: i64,
    pub play_count: i64,
}

impl DailyMediaStack {
    pub fn total_secs(&self) -> i64 {
        self.movie_secs + self.episode_secs + self.audio_secs + self.other_secs
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConcurrencyPoint {
    pub label: String,
    pub timestamp: DateTime<Utc>,
    /// The day it falls on in the chosen time zone.
    pub date: NaiveDate,
    pub total_streams: i64,
    pub transcode_streams: i64,
    pub total_mbps: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakdownBucket {
    pub label: String,
    pub count: i64,
    pub duration_secs: i64,
    pub color: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopTitleStat {
    pub item_key: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub media_type: MediaType,
    pub play_count: i64,
    pub unique_users: i64,
    pub total_duration_secs: i64,
    pub avg_completion: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserDirectoryRow {
    pub user_id: String,
    pub username: String,
    pub origin: String,
    pub is_current_server_user: bool,
    pub linked_aliases: Vec<String>,
    pub is_admin: bool,
    pub play_count: i64,
    pub total_watch_secs: i64,
    pub avg_session_secs: i64,
    pub avg_completion_pct: f64,
    /// `None` when every play is estimated, because play methods are then unknown.
    pub transcode_pct: Option<f64>,
    pub movie_secs: i64,
    pub episode_secs: i64,
    pub audio_secs: i64,
    pub top_client: String,
    pub top_device: String,
    /// Hour of day in the server's local time zone (`TZ`).
    pub peak_hour: usize,
    pub last_seen: Option<DateTime<Utc>>,
    pub last_watched_title: Option<String>,
    pub sparkline_14d: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineSegment {
    pub session_id: i64,
    pub start_minute_of_day: f64, // 0.0 .. 1440.0
    pub end_minute_of_day: f64,   // 0.0 .. 1440.0
    pub title: String,
    pub subtitle: Option<String>,
    pub media_title: String,
    pub media_type: MediaType,
    pub play_method: PlayMethod,
    pub duration_secs: i64,
    pub percent_complete: f64,
    pub client_name: String,
    pub device_name: String,
    pub codec_summary: String,
    pub bitrate_kbps: Option<i64>,
    pub source_badge: String,
    pub started_label: String,
    pub ended_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSwimlaneDay {
    pub date: NaiveDate,
    pub total_watch_secs: i64,
    pub session_count: i64,
    pub segments: Vec<TimelineSegment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BingeChain {
    pub series_name: String,
    pub date: NaiveDate,
    pub episode_count: usize,
    pub total_duration_secs: i64,
    pub first_episode: String,
    pub last_episode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverviewAnalytics {
    #[serde(default)]
    pub preferences: crate::preferences::Preferences,
    pub range: TimeRange,
    pub total_plays: i64,
    pub plays_delta_pct: Option<f64>,
    pub total_watch_secs: i64,
    pub watch_delta_pct: Option<f64>,
    pub active_users: i64,
    pub users_delta_pct: Option<f64>,
    pub direct_play_pct: f64,
    pub transcode_count: i64,
    pub avg_completion_pct: f64,
    pub peak_concurrent_streams: i64,
    pub peak_bandwidth_mbps: f64,
    pub est_total_data_gb: f64,
    pub daily_stacks: Vec<DailyMediaStack>,
    pub plays_sparkline: Vec<f64>,
    pub watch_sparkline: Vec<f64>,
    pub users_sparkline: Vec<f64>,
    pub direct_sparkline: Vec<f64>,
    pub weekday_hour_matrix: [[i64; 24]; 7],
    pub hourly_clock_secs: [i64; 24],
    pub calendar_days: Vec<(NaiveDate, i64)>,
    pub concurrency_series: Vec<ConcurrencyPoint>,
    pub play_methods: Vec<BreakdownBucket>,
    pub media_types: Vec<BreakdownBucket>,
    pub clients: Vec<BreakdownBucket>,
    pub video_codecs: Vec<BreakdownBucket>,
    pub resolutions: Vec<BreakdownBucket>,
    pub sources_breakdown: Vec<BreakdownBucket>,
    pub top_movies: Vec<TopTitleStat>,
    pub top_series: Vec<TopTitleStat>,
    pub top_users: Vec<UserDirectoryRow>,
    pub recent_sessions: Vec<PlaybackSession>,
    #[serde(default)]
    pub activity_by_month: bool,
    #[serde(default)]
    pub user_genres: Vec<UserGenreMix>,
    /// Ranked by viewers, unlike `top_movies` and `top_series`, which rank by watch time.
    #[serde(default)]
    pub popular_movies: Vec<TopTitleStat>,
    #[serde(default)]
    pub popular_series: Vec<TopTitleStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserGenreMix {
    pub user_id: String,
    pub username: String,
    #[serde(default)]
    pub play_count: i64,
    pub preferences: crate::preferences::Preferences,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpHistoryRow {
    /// `None` groups plays recorded without an address.
    pub ip_address: Option<String>,
    pub is_lan: bool,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    pub play_count: i64,
    pub total_watch_secs: i64,
    pub devices: Vec<String>,
    pub concurrent_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConcurrentStreams {
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub peak: i64,
    pub distinct_ips: i64,
    pub streams: Vec<PlaybackSession>,
}

/// Arrangement of the user page, shared by every user and everyone who signs in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPageLayout {
    pub order: Vec<String>,
    pub sections: Vec<String>,
    pub pairs: Vec<String>,
}

impl UserPageLayout {
    /// The page itself checks section names, so only the shape matters here.
    pub fn is_valid(&self) -> bool {
        !self.sections.is_empty()
            && [&self.order, &self.sections, &self.pairs]
                .iter()
                .all(|ids| {
                    ids.len() <= 50
                        && ids.iter().all(|id| {
                            (1..=40).contains(&id.len())
                                && id.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                        })
                })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserDetailAnalytics {
    #[serde(default)]
    pub preferences: crate::preferences::Preferences,
    pub user: TrackedUser,
    pub linked_identities: Vec<UserIdentityLink>,
    pub summary: UserDirectoryRow,
    pub range: TimeRange,
    pub current_streak_days: i64,
    pub longest_streak_days: i64,
    pub total_data_gb: f64,
    pub total_paused_secs: i64,
    pub unique_titles_watched: i64,
    pub daily_stacks: Vec<DailyMediaStack>,
    #[serde(default)]
    pub activity_by_month: bool,
    pub swimlane_days: Vec<UserSwimlaneDay>,
    pub weekday_hour_matrix: [[i64; 24]; 7],
    pub hourly_clock_secs: [i64; 24],
    pub calendar_days: Vec<(NaiveDate, i64)>,
    pub play_methods: Vec<BreakdownBucket>,
    pub media_types: Vec<BreakdownBucket>,
    pub clients: Vec<BreakdownBucket>,
    pub devices: Vec<BreakdownBucket>,
    pub codecs: Vec<BreakdownBucket>,
    pub sources: Vec<BreakdownBucket>,
    pub completion_funnel: Vec<BreakdownBucket>,
    pub network_split: Vec<BreakdownBucket>,
    pub endpoints: Vec<EndpointAuditRow>,
    pub top_series: Vec<TopTitleStat>,
    pub top_movies: Vec<TopTitleStat>,
    pub binge_chains: Vec<BingeChain>,
    pub recent_sessions: Vec<PlaybackSession>,
    #[serde(default)]
    pub ip_history: Vec<IpHistoryRow>,
    /// The newest times several streams ran at once. `concurrent_total` counts all of them.
    #[serde(default)]
    pub concurrent_streams: Vec<ConcurrentStreams>,
    #[serde(default)]
    pub concurrent_total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeRetentionRow {
    pub season_number: i32,
    pub episode_number: i32,
    pub episode_code: String,
    pub title: String,
    pub play_count: i64,
    pub unique_users: i64,
    pub total_watch_secs: i64,
    pub avg_completion_pct: f64,
    pub transcode_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaTitleDossier {
    pub title: String,
    pub media_type: MediaType,
    pub range: TimeRange,
    pub total_plays: i64,
    pub total_watch_secs: i64,
    pub unique_viewers: i64,
    pub avg_completion_pct: f64,
    pub direct_play_pct: f64,
    pub est_data_gb: f64,
    pub daily_stacks: Vec<DailyMediaStack>,
    #[serde(default)]
    pub activity_by_month: bool,
    pub play_methods: Vec<BreakdownBucket>,
    pub resolutions: Vec<BreakdownBucket>,
    pub codecs: Vec<BreakdownBucket>,
    pub clients: Vec<BreakdownBucket>,
    pub viewers: Vec<BreakdownBucket>,
    pub episodes: Vec<EpisodeRetentionRow>,
    pub recent_sessions: Vec<PlaybackSession>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscodeCulpritRow {
    pub label: String,
    pub total_plays: i64,
    pub transcode_plays: i64,
    pub direct_stream_plays: i64,
    pub direct_play_plays: i64,
    pub transcode_pct: f64,
    pub total_watch_secs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointAuditRow {
    pub ip_address: String,
    pub is_lan: bool,
    pub play_count: i64,
    pub total_watch_secs: i64,
    pub est_data_gb: f64,
    pub transcode_pct: f64,
    pub users: Vec<String>,
    pub primary_device: String,
    pub last_seen: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkAndTranscodeAnalytics {
    pub range: TimeRange,
    pub total_plays: i64,
    pub lan_plays: i64,
    pub wan_plays: i64,
    pub lan_watch_secs: i64,
    pub wan_watch_secs: i64,
    pub lan_data_gb: f64,
    pub wan_data_gb: f64,
    pub lan_transcode_pct: f64,
    pub wan_transcode_pct: f64,
    pub network_split: Vec<BreakdownBucket>,
    pub bitrate_tiers: Vec<BreakdownBucket>,
    pub completion_funnel: Vec<BreakdownBucket>,
    pub container_mix: Vec<BreakdownBucket>,
    pub audio_codecs: Vec<BreakdownBucket>,
    pub client_transcode_matrix: Vec<TranscodeCulpritRow>,
    pub codec_transcode_matrix: Vec<TranscodeCulpritRow>,
    pub user_transcode_matrix: Vec<TranscodeCulpritRow>,
    pub endpoints: Vec<EndpointAuditRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookConfig {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub kind: String, // "discord", "slack", "json"
    pub on_play_start: bool,
    pub on_play_stop: bool,
    pub on_transcode: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryAnalyticsRow {
    pub library: LibraryRecord,
    pub total_plays: i64,
    pub total_watch_secs: i64,
    pub unique_viewers: i64,
    pub tracked_items: i64,
    pub direct_play_pct: f64,
    pub last_played_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportReport {
    pub id: i64,
    pub filename: String,
    pub detected_format: String,
    pub users_imported: usize,
    pub users_auto_matched: usize,
    pub libraries_imported: usize,
    pub items_imported: usize,
    pub sessions_imported: usize,
    pub sessions_skipped_duplicate: usize,
    pub warnings: Vec<String>,
    pub imported_at: DateTime<Utc>,
    pub duration_ms: u128,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseHealth {
    pub db_path: String,
    pub file_size_bytes: u64,
    pub wal_mode: String,
    pub total_sessions: i64,
    pub total_users: i64,
    pub active_canonical_users: i64,
    pub user_identity_links: i64,
    pub unmatched_imported_users: i64,
    pub total_libraries: i64,
    pub total_items: i64,
    pub total_imports: i64,
    pub demo_sessions: i64,
    pub earliest_session: Option<DateTime<Utc>>,
    pub latest_session: Option<DateTime<Utc>>,
}
/// Imported sessions this far past their title's length were left open by the recorder.
/// An hour leaves room for rewinding and rewatching.
pub(crate) const OVERLONG_MARGIN_SECS: i64 = 3_600;
/// Shorter lengths are more likely bad metadata than real titles.
pub(crate) const MIN_TRUSTED_RUNTIME_SECS: i64 = 60;

impl NewPlaybackSession {
    /// Cuts a session the recorder never closed down to its title's length. The fingerprint is
    /// left alone so importing the same file again still finds the duplicate.
    pub(crate) fn limit_overlong(&mut self) -> bool {
        let Some(runtime) = self.runtime_secs.filter(|r| *r >= MIN_TRUSTED_RUNTIME_SECS) else {
            return false;
        };
        if self.media_type == MediaType::LiveTv
            || self.duration_secs <= runtime + OVERLONG_MARGIN_SECS
        {
            return false;
        }
        self.duration_secs = runtime;
        self.ended_at = self
            .ended_at
            .min(self.started_at + chrono::Duration::seconds(runtime + self.paused_secs.max(0)));
        true
    }
}

impl MediaItemRecord {
    pub(crate) fn from_session(s: &NewPlaybackSession) -> Self {
        Self {
            item_id: s.item_id.clone(),
            server_id: s.server_id.clone(),
            library_id: s.library_id.clone(),
            media_type: s.media_type,
            series_name: s.series_name.clone(),
            season_name: s.season_name.clone(),
            season_number: s.season_number,
            episode_number: s.episode_number,
            runtime_secs: s.runtime_secs,
            container: s.container.clone(),
            video_codec: s.video_codec.clone(),
            audio_codec: s.audio_codec.clone(),
            resolution: s.resolution.clone(),
            bitrate_kbps: s.bitrate_kbps,
            is_demo: s.is_demo,
            title: s.item_name.clone(),
            production_year: None,
            genres: None,
        }
    }
}
