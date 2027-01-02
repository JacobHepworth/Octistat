pub mod identity;
mod ip_history;
mod people;
pub mod queries;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{Context, Result};
use chrono::{DateTime, TimeZone, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension, params};

use crate::models::{
    DatabaseHealth, ImportReport, LibraryRecord, MIN_TRUSTED_RUNTIME_SECS, MediaItemRecord,
    MediaServer, MediaType, NewPlaybackSession, OVERLONG_MARGIN_SECS, ServerKind, TrackedUser,
    UserPageLayout, WebhookConfig,
};

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
    db_path: PathBuf,
    /// Decides where days begin and how times are shown. Stored times are always UTC.
    time_zone: Arc<RwLock<Tz>>,
}

const SETTING_TIME_ZONE: &str = "time_zone";
const SETTING_USER_PAGE_LAYOUT: &str = "user_page_layout";

/// Finds a zone by its IANA name, such as `America/Denver`, in any case and with spaces allowed.
pub fn parse_time_zone(raw: &str) -> Option<Tz> {
    let name = raw.trim().trim_start_matches(':').replace(' ', "_");
    chrono_tz::TZ_VARIANTS
        .iter()
        .copied()
        .find(|zone| zone.name().eq_ignore_ascii_case(&name))
}

pub(crate) struct LiveCheckpoint<'a> {
    pub session_key: &'a str,
    pub fingerprint: &'a str,
    pub server_id: &'a str,
    pub jellyfin_session_id: &'a str,
    pub user_id: &'a str,
    pub item_id: &'a str,
    pub started_epoch: i64,
    pub last_seen_epoch: i64,
    pub state_json: &'a str,
}

/// Imported sessions far past their title's length. Octistat measures its own live recordings, so
/// those are left alone.
const OVERLONG_SQL: &str = "is_demo = 0 AND source NOT LIKE 'live%' AND runtime_secs >= ?1
    AND duration_secs > runtime_secs + ?2 AND media_type <> ?3";

impl Database {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let db_path = path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create parent directory for {:?}", db_path))?;
        }
        let conn = Connection::open(&db_path)
            .with_context(|| format!("Failed to open Octistat SQLite database at {:?}", db_path))?;
        Self::configure_and_migrate(conn, db_path)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()
            .context("Failed to open in-memory Octistat SQLite database")?;
        Self::configure_and_migrate(conn, PathBuf::from(":memory:"))
    }

    fn configure_and_migrate(conn: Connection, db_path: PathBuf) -> Result<Self> {
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA temp_store = MEMORY;
            PRAGMA cache_size = -64000;
            PRAGMA busy_timeout = 5000;
            ",
        )
        .context("Failed to configure SQLite pragmas")?;

        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
            db_path,
            time_zone: Arc::new(RwLock::new(Tz::UTC)),
        };
        db.run_migrations()?;
        if let Some(saved) = db.saved_time_zone()? {
            *db.time_zone.write().expect("time zone poisoned") = saved;
        }
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.db_path
    }

    pub fn with_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T>,
    {
        let mut guard = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Database mutex poisoned"))?;
        f(&mut guard)
    }

    fn run_migrations(&self) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS media_servers (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    url TEXT NOT NULL,
                    api_key TEXT NOT NULL,
                    kind TEXT NOT NULL DEFAULT 'auto',
                    detected_product TEXT,
                    detected_version TEXT,
                    poll_interval_secs INTEGER NOT NULL DEFAULT 5,
                    enabled INTEGER NOT NULL DEFAULT 0,
                    last_sync_at TEXT,
                    last_error TEXT
                );

                CREATE TABLE IF NOT EXISTS users (
                    user_id TEXT PRIMARY KEY,
                    server_id TEXT NOT NULL DEFAULT 'local',
                    username TEXT NOT NULL,
                    friendly_name TEXT,
                    email TEXT,
                    origin TEXT NOT NULL DEFAULT 'local',
                    is_current_server_user INTEGER NOT NULL DEFAULT 0,
                    is_admin INTEGER NOT NULL DEFAULT 0,
                    is_active INTEGER NOT NULL DEFAULT 1,
                    merged_into TEXT,
                    created_at TEXT NOT NULL,
                    last_seen_at TEXT,
                    is_demo INTEGER NOT NULL DEFAULT 0
                );

                CREATE TABLE IF NOT EXISTS user_identity_links (
                    source_user_id TEXT PRIMARY KEY,
                    source_username TEXT NOT NULL,
                    source_origin TEXT NOT NULL,
                    target_user_id TEXT NOT NULL,
                    matched_by TEXT NOT NULL DEFAULT 'manual',
                    created_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS libraries (
                    library_id TEXT PRIMARY KEY,
                    server_id TEXT NOT NULL DEFAULT 'local',
                    name TEXT NOT NULL,
                    collection_type TEXT NOT NULL DEFAULT 'mixed',
                    item_count INTEGER NOT NULL DEFAULT 0,
                    total_runtime_secs INTEGER NOT NULL DEFAULT 0,
                    total_size_bytes INTEGER NOT NULL DEFAULT 0,
                    is_demo INTEGER NOT NULL DEFAULT 0
                );

                CREATE TABLE IF NOT EXISTS item_genres (
                    server_id TEXT NOT NULL, item_id TEXT NOT NULL, genres TEXT NOT NULL,
                    is_demo INTEGER NOT NULL, checked_at INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY(server_id,item_id)
                );

                CREATE TABLE IF NOT EXISTS media_items (
                    item_id TEXT PRIMARY KEY,
                    server_id TEXT NOT NULL DEFAULT 'local',
                    library_id TEXT,
                    title TEXT NOT NULL,
                    media_type TEXT NOT NULL,
                    series_name TEXT,
                    season_name TEXT,
                    season_number INTEGER,
                    episode_number INTEGER,
                    production_year INTEGER,
                    runtime_secs INTEGER,
                    container TEXT,
                    video_codec TEXT,
                    audio_codec TEXT,
                    resolution TEXT,
                    bitrate_kbps INTEGER,
                    genres TEXT,
                    is_demo INTEGER NOT NULL DEFAULT 0
                );

                CREATE TABLE IF NOT EXISTS playback_sessions (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    fingerprint TEXT NOT NULL UNIQUE,
                    server_id TEXT NOT NULL,
                    user_id TEXT NOT NULL,
                    username TEXT NOT NULL,
                    raw_user_id TEXT NOT NULL,
                    raw_username TEXT NOT NULL,
                    item_id TEXT NOT NULL,
                    library_id TEXT,
                    media_type TEXT NOT NULL,
                    item_name TEXT NOT NULL,
                    series_name TEXT,
                    season_name TEXT,
                    season_number INTEGER,
                    episode_number INTEGER,
                    started_at TEXT NOT NULL,
                    ended_at TEXT NOT NULL,
                    started_epoch INTEGER NOT NULL,
                    ended_epoch INTEGER NOT NULL,
                    duration_secs INTEGER NOT NULL,
                    paused_secs INTEGER NOT NULL DEFAULT 0,
                    runtime_secs INTEGER,
                    percent_complete REAL NOT NULL DEFAULT 0.0,
                    completed INTEGER NOT NULL DEFAULT 0,
                    play_method TEXT NOT NULL,
                    client_name TEXT NOT NULL,
                    device_name TEXT NOT NULL,
                    platform TEXT,
                    ip_address TEXT,
                    video_codec TEXT,
                    audio_codec TEXT,
                    target_video_codec TEXT,
                    target_audio_codec TEXT,
                    resolution TEXT,
                    container TEXT,
                    bitrate_kbps INTEGER,
                    source TEXT NOT NULL,
                    is_demo INTEGER NOT NULL DEFAULT 0
                );

                CREATE INDEX IF NOT EXISTS idx_sessions_started_epoch
                    ON playback_sessions(started_epoch DESC);
                CREATE INDEX IF NOT EXISTS idx_sessions_user_epoch
                    ON playback_sessions(user_id, started_epoch DESC);
                CREATE INDEX IF NOT EXISTS idx_sessions_raw_user
                    ON playback_sessions(raw_user_id);
                CREATE INDEX IF NOT EXISTS idx_sessions_media_epoch
                    ON playback_sessions(media_type, started_epoch DESC);
                CREATE INDEX IF NOT EXISTS idx_sessions_library_epoch
                    ON playback_sessions(library_id, started_epoch DESC);
                CREATE INDEX IF NOT EXISTS idx_sessions_series
                    ON playback_sessions(series_name);
                CREATE INDEX IF NOT EXISTS idx_sessions_demo
                    ON playback_sessions(is_demo);

                CREATE TABLE IF NOT EXISTS concurrency_samples (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    sampled_at TEXT NOT NULL,
                    sampled_epoch INTEGER NOT NULL,
                    server_id TEXT NOT NULL,
                    total_streams INTEGER NOT NULL,
                    transcode_streams INTEGER NOT NULL,
                    direct_play_streams INTEGER NOT NULL,
                    total_mbps REAL NOT NULL,
                    is_demo INTEGER NOT NULL DEFAULT 0
                );

                CREATE INDEX IF NOT EXISTS idx_concurrency_epoch
                    ON concurrency_samples(sampled_epoch DESC);

                CREATE TABLE IF NOT EXISTS import_jobs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    filename TEXT NOT NULL,
                    detected_format TEXT NOT NULL,
                    users_imported INTEGER NOT NULL,
                    users_auto_matched INTEGER NOT NULL DEFAULT 0,
                    libraries_imported INTEGER NOT NULL,
                    items_imported INTEGER NOT NULL,
                    sessions_imported INTEGER NOT NULL,
                    sessions_skipped_duplicate INTEGER NOT NULL,
                    warnings_json TEXT NOT NULL,
                    imported_at TEXT NOT NULL,
                    duration_ms INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS admin_accounts (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    username TEXT NOT NULL UNIQUE,
                    password_hash TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    last_login_at TEXT
                );

                CREATE TABLE IF NOT EXISTS auth_sessions (
                    token_hash TEXT PRIMARY KEY,
                    admin_id INTEGER,
                    username TEXT NOT NULL DEFAULT 'admin',
                    role TEXT NOT NULL DEFAULT 'admin',
                    scoped_user_id TEXT,
                    auth_provider TEXT NOT NULL DEFAULT 'local',
                    created_at TEXT NOT NULL,
                    expires_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS app_settings (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS api_tokens (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    label TEXT NOT NULL,
                    token_prefix TEXT NOT NULL,
                    token_hash TEXT NOT NULL UNIQUE,
                    created_at TEXT NOT NULL,
                    last_used_at TEXT
                );

                CREATE TABLE IF NOT EXISTS webhooks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    url TEXT NOT NULL,
                    kind TEXT NOT NULL DEFAULT 'discord',
                    on_play_start INTEGER NOT NULL DEFAULT 1,
                    on_play_stop INTEGER NOT NULL DEFAULT 1,
                    on_transcode INTEGER NOT NULL DEFAULT 1,
                    enabled INTEGER NOT NULL DEFAULT 1
                );

                CREATE TABLE IF NOT EXISTS live_sessions (
                    session_key TEXT PRIMARY KEY,
                    fingerprint TEXT NOT NULL,
                    server_id TEXT NOT NULL,
                    jellyfin_session_id TEXT NOT NULL,
                    user_id TEXT NOT NULL,
                    item_id TEXT NOT NULL,
                    started_epoch INTEGER NOT NULL,
                    last_seen_epoch INTEGER NOT NULL,
                    state_json TEXT NOT NULL
                );

                CREATE INDEX IF NOT EXISTS idx_live_sessions_server
                    ON live_sessions(server_id);
                ",
            )?;

            conn.execute(
                "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (3, ?1)",
                params![Utc::now().to_rfc3339()],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (4, ?1)",
                params![Utc::now().to_rfc3339()],
            )?;
            // Upgrade columns idempotently if migrating from earlier schemas
            for alter in [
                "ALTER TABLE auth_sessions ADD COLUMN username TEXT NOT NULL DEFAULT 'admin'",
                "ALTER TABLE auth_sessions ADD COLUMN role TEXT NOT NULL DEFAULT 'admin'",
                "ALTER TABLE auth_sessions ADD COLUMN scoped_user_id TEXT",
                "ALTER TABLE auth_sessions ADD COLUMN auth_provider TEXT NOT NULL DEFAULT 'local'",
                "ALTER TABLE media_servers ADD COLUMN last_error_at TEXT",
                "ALTER TABLE user_identity_links ADD COLUMN via_user_id TEXT",
                "ALTER TABLE users ADD COLUMN sign_in_allowed INTEGER NOT NULL DEFAULT 1",
                "ALTER TABLE auth_sessions ADD COLUMN account_user_id TEXT",
                "ALTER TABLE media_servers ADD COLUMN consecutive_failures INTEGER NOT NULL DEFAULT 0",
            ] {
                let _ = conn.execute(alter, []);
            }

            // Rebuild `auth_sessions` if an older v2 schema had `admin_id INTEGER NOT NULL`
            let admin_id_notnull: bool = conn
                .prepare("PRAGMA table_info(auth_sessions)")?
                .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(3)?)))?
                .filter_map(std::result::Result::ok)
                .any(|(col_name, notnull)| col_name == "admin_id" && notnull != 0);

            if admin_id_notnull {
                conn.execute_batch(
                    "
                    BEGIN;
                    CREATE TABLE auth_sessions_v3 (
                        token_hash TEXT PRIMARY KEY,
                        admin_id INTEGER,
                        username TEXT NOT NULL DEFAULT 'admin',
                        role TEXT NOT NULL DEFAULT 'admin',
                        scoped_user_id TEXT,
                        auth_provider TEXT NOT NULL DEFAULT 'local',
                        created_at TEXT NOT NULL,
                        expires_at TEXT NOT NULL,
                        account_user_id TEXT
                    );
                    INSERT INTO auth_sessions_v3 (
                        token_hash, admin_id, username, role, scoped_user_id, auth_provider, created_at, expires_at, account_user_id
                    )
                    SELECT token_hash, admin_id, COALESCE(username, 'admin'), COALESCE(role, 'admin'),
                           scoped_user_id, COALESCE(auth_provider, 'local'), created_at, expires_at, account_user_id
                    FROM auth_sessions;
                    DROP TABLE auth_sessions;
                    ALTER TABLE auth_sessions_v3 RENAME TO auth_sessions;
                    COMMIT;
                    ",
                )?;
            }
            Ok(())
        })
    }

    pub fn upsert_server(&self, server: &MediaServer) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "
                INSERT INTO media_servers (
                    id, name, url, api_key, kind, detected_product, detected_version,
                    poll_interval_secs, enabled, last_sync_at, last_error, last_error_at, consecutive_failures
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    url = excluded.url,
                    api_key = CASE WHEN excluded.api_key = '' THEN media_servers.api_key ELSE excluded.api_key END,
                    kind = excluded.kind,
                    detected_product = COALESCE(excluded.detected_product, media_servers.detected_product),
                    detected_version = COALESCE(excluded.detected_version, media_servers.detected_version),
                    poll_interval_secs = excluded.poll_interval_secs,
                    enabled = excluded.enabled,
                    last_sync_at = COALESCE(excluded.last_sync_at, media_servers.last_sync_at),
                    last_error = excluded.last_error,
                    last_error_at = excluded.last_error_at,
                    consecutive_failures = excluded.consecutive_failures
                ",
                params![
                    server.id,
                    server.name,
                    server.url.trim_end_matches('/'),
                    server.api_key,
                    server.kind.as_str(),
                    server.detected_product,
                    server.detected_version,
                    server.poll_interval_secs.clamp(2, 120),
                    i32::from(server.enabled),
                    server.last_sync_at.map(|d| d.to_rfc3339()),
                    server.last_error,
                    server.last_error_at.map(|d| d.to_rfc3339()),
                    server.consecutive_failures.max(0),
                ],
            )?;
            Ok(())
        })
    }

    pub fn server_by_url(&self, url: &str) -> Result<Option<MediaServer>> {
        let url = MediaServer::normalized_url(url);
        Ok(self
            .list_servers()?
            .into_iter()
            .find(|s| MediaServer::normalized_url(&s.url) == url))
    }

    pub(crate) fn update_server_product(
        &self,
        server: &MediaServer,
        product: &str,
        version: &str,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE media_servers SET detected_product = ?1, detected_version = ?2
                 WHERE id = ?3 AND url = ?4",
                params![product, version, server.id, server.url],
            )?;
            Ok(())
        })
    }

    // A poll may still be in flight when an administrator pauses, deletes or edits a server.
    pub(crate) fn product_for_current_poll(&self, server: &MediaServer) -> Result<String> {
        self.with_conn(|conn| {
            conn.query_row(
                // An explicit Plex setting wins over a product detected before it was chosen.
                "SELECT CASE WHEN kind = 'plex' THEN 'Plex' ELSE COALESCE(detected_product, ?5) END
                 FROM media_servers
                 WHERE id = ?1 AND url = ?2 AND api_key = ?3 AND enabled = ?4",
                params![
                    server.id,
                    server.url,
                    server.api_key,
                    server.enabled,
                    server.kind.label()
                ],
                |r| r.get(0),
            )
            .optional()?
            .context("Server configuration changed during poll")
        })
    }

    pub(crate) fn refresh_server_key(&self, server: &MediaServer, key: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE media_servers SET api_key = ?1, last_error = NULL, last_error_at = NULL,
                     consecutive_failures = 0
                 WHERE id = ?2 AND url = ?3 AND api_key = ?4",
                params![key, server.id, server.url, server.api_key],
            )?;
            Ok(())
        })
    }

    pub fn update_server_sync_status(
        &self,
        server_id: &str,
        detected_product: Option<&str>,
        detected_version: Option<&str>,
        last_error: Option<&str>,
    ) -> Result<()> {
        if let Some(err) = last_error {
            let _ = self.record_server_poll_error(server_id, err)?;
            Ok(())
        } else {
            self.record_server_poll_success(server_id, detected_product, detected_version)
        }
    }

    /// Marks a poll or sync against `server_id` as successful, updating `last_sync_at`
    /// and clearing any previous error state. Returns the previous `consecutive_failures` count
    /// so callers can log when a previously failing server recovers.
    pub fn record_server_poll_success_with_prev_failures(
        &self,
        server_id: &str,
        detected_product: Option<&str>,
        detected_version: Option<&str>,
    ) -> Result<i64> {
        self.with_conn(|conn| {
            let prev: i64 = conn
                .query_row(
                    "SELECT COALESCE(consecutive_failures, 0) FROM media_servers WHERE id = ?1",
                    params![server_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            conn.execute(
                "
                UPDATE media_servers
                SET detected_product = COALESCE(?2, detected_product),
                    detected_version = COALESCE(?3, detected_version),
                    last_sync_at = ?4,
                    last_error = NULL,
                    last_error_at = NULL,
                    consecutive_failures = 0
                WHERE id = ?1
                ",
                params![
                    server_id,
                    detected_product,
                    detected_version,
                    Utc::now().to_rfc3339(),
                ],
            )?;
            Ok(prev)
        })
    }

    pub fn record_server_poll_success(
        &self,
        server_id: &str,
        detected_product: Option<&str>,
        detected_version: Option<&str>,
    ) -> Result<()> {
        let _ = self.record_server_poll_success_with_prev_failures(
            server_id,
            detected_product,
            detected_version,
        )?;
        Ok(())
    }

    /// Records a poll/sync failure WITHOUT advancing `last_sync_at`, and increments `consecutive_failures`.
    pub fn record_server_poll_error(&self, server_id: &str, err_msg: &str) -> Result<i64> {
        self.with_conn(|conn| {
            conn.execute(
                "
                UPDATE media_servers
                SET last_error = ?2,
                    last_error_at = ?3,
                    consecutive_failures = COALESCE(consecutive_failures, 0) + 1
                WHERE id = ?1
                ",
                params![server_id, err_msg, Utc::now().to_rfc3339()],
            )?;
            let count: i64 = conn
                .query_row(
                    "SELECT COALESCE(consecutive_failures, 1) FROM media_servers WHERE id = ?1",
                    params![server_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(1);
            Ok(count)
        })
    }

    pub fn delete_server(&self, server_id: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM live_sessions WHERE server_id = ?1",
                params![server_id],
            )?;
            conn.execute(
                "DELETE FROM media_servers WHERE id = ?1",
                params![server_id],
            )?;
            Ok(())
        })
    }

    pub fn list_servers(&self) -> Result<Vec<MediaServer>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "
                SELECT id, name, url, api_key, kind, detected_product, detected_version,
                       poll_interval_secs, enabled, last_sync_at, last_error,
                       last_error_at, COALESCE(consecutive_failures, 0)
                FROM media_servers
                ORDER BY name ASC
                ",
            )?;
            let rows = stmt.query_map([], |row| {
                let kind_str: String = row.get(4)?;
                let last_sync_str: Option<String> = row.get(9)?;
                let last_err_at_str: Option<String> = row.get(11)?;
                Ok(MediaServer {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    url: row.get(2)?,
                    api_key: row.get(3)?,
                    kind: ServerKind::from_db(&kind_str),
                    detected_product: row.get(5)?,
                    detected_version: row.get(6)?,
                    poll_interval_secs: row.get(7)?,
                    enabled: row.get::<_, i64>(8)? != 0,
                    last_sync_at: last_sync_str.as_deref().and_then(parse_dt_opt),
                    last_error: row.get(10)?,
                    last_error_at: last_err_at_str.as_deref().and_then(parse_dt_opt),
                    consecutive_failures: row.get(12)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn upsert_user(&self, user: &TrackedUser) -> Result<()> {
        self.with_conn(|conn| upsert_user_tx(conn, user))
    }

    pub fn upsert_library(&self, lib: &LibraryRecord) -> Result<()> {
        self.with_conn(|conn| upsert_library_tx(conn, lib))
    }

    pub fn upsert_media_item(&self, item: &MediaItemRecord) -> Result<()> {
        self.with_conn(|conn| upsert_media_item_tx(conn, item))
    }

    /// Inserts a playback session, automatically resolving any saved `user_identity_links`
    /// so `user_id` and `username` reflect the canonical matched user while preserving
    /// `raw_user_id` and `raw_username`. Returns `true` if inserted, `false` if duplicate fingerprint.
    pub fn insert_playback_session(&self, session: &NewPlaybackSession) -> Result<bool> {
        self.with_conn(|conn| insert_session_tx(conn, session))
    }

    /// Incrementally upserts a live-recorded playback session by `fingerprint` so watch progress
    /// is durably committed to SQLite on every poll tick (surviving hard crashes / power loss)
    /// and updated in-place until the stream concludes.
    pub fn upsert_live_playback_session(&self, session: &NewPlaybackSession) -> Result<()> {
        self.with_conn(|conn| upsert_live_session_record_tx(conn, session))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_live_session_checkpoint(
        &self,
        session_key: &str,
        fingerprint: &str,
        server_id: &str,
        jellyfin_session_id: &str,
        user_id: &str,
        item_id: &str,
        started_epoch: i64,
        last_seen_epoch: i64,
        state_json: &str,
    ) -> Result<()> {
        self.save_live_progress(
            LiveCheckpoint {
                session_key,
                fingerprint,
                server_id,
                jellyfin_session_id,
                user_id,
                item_id,
                started_epoch,
                last_seen_epoch,
                state_json,
            },
            None,
        )
    }

    pub(crate) fn save_live_progress(
        &self,
        checkpoint: LiveCheckpoint<'_>,
        history: Option<&NewPlaybackSession>,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            if let Some(record) = history {
                upsert_live_session_record_tx(&tx, record)?;
            }
            // A client ID rotation changes the checkpoint key. Replace the old key in
            // the same commit so a crash cannot restore both sessions or neither.
            tx.execute(
                "DELETE FROM live_sessions WHERE fingerprint = ?1 AND session_key <> ?2",
                params![checkpoint.fingerprint, checkpoint.session_key],
            )?;
            tx.execute(
                "
                INSERT INTO live_sessions (
                    session_key, fingerprint, server_id, jellyfin_session_id,
                    user_id, item_id, started_epoch, last_seen_epoch, state_json
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                ON CONFLICT(session_key) DO UPDATE SET
                    fingerprint = excluded.fingerprint,
                    jellyfin_session_id = excluded.jellyfin_session_id,
                    user_id = excluded.user_id,
                    started_epoch = excluded.started_epoch,
                    last_seen_epoch = excluded.last_seen_epoch,
                    state_json = excluded.state_json
                ",
                params![
                    checkpoint.session_key,
                    checkpoint.fingerprint,
                    checkpoint.server_id,
                    checkpoint.jellyfin_session_id,
                    checkpoint.user_id,
                    checkpoint.item_id,
                    checkpoint.started_epoch,
                    checkpoint.last_seen_epoch,
                    checkpoint.state_json,
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn delete_live_session_checkpoint(&self, session_key: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM live_sessions WHERE session_key = ?1",
                params![session_key],
            )?;
            Ok(())
        })
    }

    pub fn load_live_session_checkpoints(&self) -> Result<Vec<String>> {
        self.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT state_json FROM live_sessions ORDER BY started_epoch ASC")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn checkpoint_wal_passive(&self) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);")?;
            Ok(())
        })
    }

    /// Batch inserts users, libraries, items, and sessions inside a single atomic transaction.
    pub fn batch_ingest(
        &self,
        users: &[TrackedUser],
        libraries: &[LibraryRecord],
        items: &[MediaItemRecord],
        sessions: &[NewPlaybackSession],
    ) -> Result<(usize, usize)> {
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            for u in users {
                upsert_user_tx(&tx, u)?;
            }
            for l in libraries {
                upsert_library_tx(&tx, l)?;
            }
            for item in items {
                upsert_media_item_tx(&tx, item)?;
            }
            let mut inserted = 0usize;
            let mut skipped = 0usize;
            for s in sessions {
                if insert_session_tx(&tx, s)? {
                    inserted += 1;
                } else {
                    skipped += 1;
                }
            }
            tx.commit()?;
            Ok((inserted, skipped))
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_concurrency_sample(
        &self,
        server_id: &str,
        sampled_at: DateTime<Utc>,
        total_streams: i64,
        transcode_streams: i64,
        direct_play_streams: i64,
        total_mbps: f64,
        is_demo: bool,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "
                INSERT INTO concurrency_samples (
                    sampled_at, sampled_epoch, server_id, total_streams,
                    transcode_streams, direct_play_streams, total_mbps, is_demo
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                ",
                params![
                    sampled_at.to_rfc3339(),
                    sampled_at.timestamp(),
                    server_id,
                    total_streams,
                    transcode_streams,
                    direct_play_streams,
                    total_mbps,
                    i32::from(is_demo),
                ],
            )?;
            Ok(())
        })
    }

    pub fn record_import_job(&self, report: &mut ImportReport) -> Result<()> {
        self.with_conn(|conn| {
            let warnings_json = serde_json::to_string(&report.warnings)?;
            conn.execute(
                "
                INSERT INTO import_jobs (
                    filename, detected_format, users_imported, users_auto_matched,
                    libraries_imported, items_imported, sessions_imported,
                    sessions_skipped_duplicate, warnings_json, imported_at, duration_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                ",
                params![
                    report.filename,
                    report.detected_format,
                    report.users_imported as i64,
                    report.users_auto_matched as i64,
                    report.libraries_imported as i64,
                    report.items_imported as i64,
                    report.sessions_imported as i64,
                    report.sessions_skipped_duplicate as i64,
                    warnings_json,
                    report.imported_at.to_rfc3339(),
                    report.duration_ms as i64,
                ],
            )?;
            report.id = conn.last_insert_rowid();
            Ok(())
        })
    }

    pub fn list_import_jobs(&self) -> Result<Vec<ImportReport>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "
                SELECT id, filename, detected_format, users_imported, users_auto_matched,
                       libraries_imported, items_imported, sessions_imported,
                       sessions_skipped_duplicate, warnings_json, imported_at, duration_ms
                FROM import_jobs
                ORDER BY id DESC
                LIMIT 50
                ",
            )?;
            let rows = stmt.query_map([], |row| {
                let w_json: String = row.get(9)?;
                let imported_str: String = row.get(10)?;
                Ok(ImportReport {
                    id: row.get(0)?,
                    filename: row.get(1)?,
                    detected_format: row.get(2)?,
                    users_imported: row.get::<_, i64>(3)? as usize,
                    users_auto_matched: row.get::<_, i64>(4)? as usize,
                    libraries_imported: row.get::<_, i64>(5)? as usize,
                    items_imported: row.get::<_, i64>(6)? as usize,
                    sessions_imported: row.get::<_, i64>(7)? as usize,
                    sessions_skipped_duplicate: row.get::<_, i64>(8)? as usize,
                    warnings: serde_json::from_str(&w_json).unwrap_or_default(),
                    imported_at: parse_dt_opt(&imported_str).unwrap_or_else(Utc::now),
                    duration_ms: row.get::<_, i64>(11)?.max(0) as u128,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn purge_demo_data(&self) -> Result<usize> {
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            let deleted = tx.execute("DELETE FROM playback_sessions WHERE is_demo = 1", [])?;
            tx.execute("DELETE FROM concurrency_samples WHERE is_demo = 1", [])?;
            tx.execute("DELETE FROM item_genres WHERE is_demo = 1", [])?;
            tx.execute("DELETE FROM media_items WHERE is_demo = 1", [])?;
            tx.execute("DELETE FROM libraries WHERE is_demo = 1", [])?;
            tx.execute(
                "DELETE FROM user_identity_links WHERE source_user_id IN (SELECT user_id FROM users WHERE is_demo = 1) OR target_user_id IN (SELECT user_id FROM users WHERE is_demo = 1)",
                [],
            )?;
            // Real accounts combined into a demo account become independent again
            tx.execute(
                "UPDATE playback_sessions SET user_id = raw_user_id, username = raw_username WHERE user_id IN (SELECT user_id FROM users WHERE is_demo = 1)",
                [],
            )?;
            tx.execute(
                "UPDATE users SET merged_into = NULL WHERE merged_into IN (SELECT user_id FROM users WHERE is_demo = 1)",
                [],
            )?;
            tx.execute("DELETE FROM users WHERE is_demo = 1", [])?;
            tx.commit()?;
            Ok(deleted)
        })
    }

    /// Counts saved imports that `repair_overlong_sessions` would shorten.
    pub fn count_overlong_sessions(&self) -> Result<usize> {
        self.with_conn(|conn| {
            let count: i64 = conn.query_row(
                &format!("SELECT COUNT(*) FROM playback_sessions WHERE {OVERLONG_SQL}"),
                params![
                    MIN_TRUSTED_RUNTIME_SECS,
                    OVERLONG_MARGIN_SECS,
                    MediaType::LiveTv.as_str()
                ],
                |r| r.get(0),
            )?;
            Ok(count as usize)
        })
    }

    /// Applies the import limit (`NewPlaybackSession::limit_overlong`) to sessions saved earlier.
    /// Fingerprints stay the same, so importing the original file again adds nothing.
    pub fn repair_overlong_sessions(&self) -> Result<usize> {
        self.with_conn(|conn| {
            let end = "MIN(ended_epoch, started_epoch + runtime_secs + MAX(paused_secs, 0))";
            Ok(conn.execute(
                &format!(
                    "UPDATE playback_sessions SET
                         duration_secs = runtime_secs,
                         ended_epoch = {end},
                         ended_at = strftime('%Y-%m-%dT%H:%M:%S+00:00', {end}, 'unixepoch')
                     WHERE {OVERLONG_SQL}"
                ),
                params![
                    MIN_TRUSTED_RUNTIME_SECS,
                    OVERLONG_MARGIN_SECS,
                    MediaType::LiveTv.as_str()
                ],
            )?)
        })
    }

    pub fn optimize_database(&self) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA optimize; VACUUM;")?;
            Ok(())
        })
    }

    /// Creates a consistent, compacted binary SQLite `.db` backup snapshot using `VACUUM INTO`
    /// without blocking or corrupting live WAL transactions.
    pub fn create_sqlite_snapshot(&self) -> Result<Vec<u8>> {
        let tmp_dir = tempfile::tempdir().context("Failed to create temp dir for DB snapshot")?;
        let snap_path = tmp_dir.path().join("octistat_snapshot.db");
        let escaped = snap_path.to_string_lossy().replace('\'', "''");
        self.with_conn(|conn| {
            conn.execute_batch(&format!("VACUUM INTO '{escaped}';"))?;
            Ok(())
        })?;
        let bytes = std::fs::read(&snap_path).context("Failed reading SQLite snapshot bytes")?;
        Ok(bytes)
    }

    pub fn add_webhook(&self, wh: &WebhookConfig) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "
                INSERT INTO webhooks (name, url, kind, on_play_start, on_play_stop, on_transcode, enabled)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                ",
                params![
                    wh.name,
                    wh.url,
                    wh.kind,
                    i32::from(wh.on_play_start),
                    i32::from(wh.on_play_stop),
                    i32::from(wh.on_transcode),
                    i32::from(wh.enabled),
                ],
            )?;
            Ok(())
        })
    }

    pub fn list_webhooks(&self) -> Result<Vec<WebhookConfig>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, url, kind, on_play_start, on_play_stop, on_transcode, enabled FROM webhooks ORDER BY id DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(WebhookConfig {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    url: r.get(2)?,
                    kind: r.get(3)?,
                    on_play_start: r.get::<_, i64>(4)? != 0,
                    on_play_stop: r.get::<_, i64>(5)? != 0,
                    on_transcode: r.get::<_, i64>(6)? != 0,
                    enabled: r.get::<_, i64>(7)? != 0,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn delete_webhook(&self, id: i64) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM webhooks WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    pub fn get_setting_bool(&self, key: &str, default_val: bool) -> Result<bool> {
        self.with_conn(|conn| {
            let val: Option<String> = conn
                .query_row(
                    "SELECT value FROM app_settings WHERE key = ?1",
                    params![key],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(match val.as_deref() {
                Some("true" | "1" | "yes") => true,
                Some("false" | "0" | "no") => false,
                _ => default_val,
            })
        })
    }

    /// The saved user page layout, or `None` for the default.
    pub fn user_page_layout(&self) -> Result<Option<UserPageLayout>> {
        let saved: Option<String> = self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT value FROM app_settings WHERE key = ?1",
                    params![SETTING_USER_PAGE_LAYOUT],
                    |r| r.get(0),
                )
                .optional()?)
        })?;
        Ok(saved.and_then(|json| serde_json::from_str(&json).ok()))
    }

    pub fn set_user_page_layout(&self, layout: &UserPageLayout) -> Result<()> {
        let json = serde_json::to_string(layout)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![SETTING_USER_PAGE_LAYOUT, json],
            )?;
            Ok(())
        })
    }

    pub fn time_zone(&self) -> Tz {
        *self.time_zone.read().expect("time zone poisoned")
    }

    pub fn set_time_zone(&self, zone: Tz) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![SETTING_TIME_ZONE, zone.name()],
            )?;
            Ok(())
        })?;
        *self.time_zone.write().expect("time zone poisoned") = zone;
        Ok(())
    }

    /// Uses `zone` until an administrator chooses one in Settings.
    pub fn set_default_time_zone(&self, zone: Tz) -> Result<()> {
        if self.saved_time_zone()?.is_none() {
            *self.time_zone.write().expect("time zone poisoned") = zone;
        }
        Ok(())
    }

    fn saved_time_zone(&self) -> Result<Option<Tz>> {
        let name: Option<String> = self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT value FROM app_settings WHERE key = ?1",
                    params![SETTING_TIME_ZONE],
                    |r| r.get(0),
                )
                .optional()?)
        })?;
        Ok(name.as_deref().and_then(parse_time_zone))
    }

    /// Reads a setting, storing `initial` first if there is none yet.
    pub(crate) fn setting_or_insert(&self, key: &str, initial: &str) -> Result<String> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO app_settings (key, value) VALUES (?1, ?2)",
                params![key, initial],
            )?;
            Ok(conn.query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )?)
        })
    }

    pub fn set_setting_bool(&self, key: &str, val: bool) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, if val { "true" } else { "false" }],
            )?;
            Ok(())
        })
    }

    pub fn health(&self) -> Result<DatabaseHealth> {
        let file_size_bytes = if self.db_path == Path::new(":memory:") {
            0
        } else {
            std::fs::metadata(&self.db_path)
                .map(|m| m.len())
                .unwrap_or(0)
        };

        self.with_conn(|conn| {
            let wal_mode: String = conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap_or_else(|_| "unknown".to_string());
            let total_sessions: i64 =
                conn.query_row("SELECT COUNT(*) FROM playback_sessions", [], |r| r.get(0))?;
            let total_users: i64 =
                conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
            let active_canonical_users: i64 = conn.query_row(
                "SELECT COUNT(*) FROM users WHERE merged_into IS NULL",
                [],
                |r| r.get(0),
            )?;
            let user_identity_links: i64 =
                conn.query_row("SELECT COUNT(*) FROM user_identity_links", [], |r| r.get(0))?;
            let unmatched_imported_users: i64 = conn.query_row(
                "SELECT COUNT(*) FROM users WHERE merged_into IS NULL AND is_current_server_user = 0 AND origin IN ('tautulli_plex', 'jellystat')",
                [],
                |r| r.get(0),
            )?;
            let total_libraries: i64 =
                conn.query_row("SELECT COUNT(*) FROM libraries", [], |r| r.get(0))?;
            let total_items: i64 =
                conn.query_row("SELECT COUNT(*) FROM media_items", [], |r| r.get(0))?;
            let total_imports: i64 =
                conn.query_row("SELECT COUNT(*) FROM import_jobs", [], |r| r.get(0))?;
            let demo_sessions: i64 = conn.query_row(
                "SELECT COUNT(*) FROM playback_sessions WHERE is_demo = 1",
                [],
                |r| r.get(0),
            )?;
            let earliest_epoch: Option<i64> = conn
                .query_row("SELECT MIN(started_epoch) FROM playback_sessions", [], |r| {
                    r.get(0)
                })
                .optional()?
                .flatten();
            let latest_epoch: Option<i64> = conn
                .query_row("SELECT MAX(started_epoch) FROM playback_sessions", [], |r| {
                    r.get(0)
                })
                .optional()?
                .flatten();

            Ok(DatabaseHealth {
                db_path: self.db_path.display().to_string(),
                file_size_bytes,
                wal_mode,
                total_sessions,
                total_users,
                active_canonical_users,
                user_identity_links,
                unmatched_imported_users,
                total_libraries,
                total_items,
                total_imports,
                demo_sessions,
                earliest_session: earliest_epoch.and_then(|e| Utc.timestamp_opt(e, 0).single()),
                latest_session: latest_epoch.and_then(|e| Utc.timestamp_opt(e, 0).single()),
            })
        })
    }
}

pub(crate) fn upsert_user_tx(conn: &Connection, user: &TrackedUser) -> Result<()> {
    // Check if an existing link maps this user_id to a target canonical user
    let existing_link: Option<String> = conn
        .query_row(
            "SELECT target_user_id FROM user_identity_links WHERE source_user_id = ?1",
            params![user.user_id],
            |r| r.get(0),
        )
        .optional()?;
    let merged_into = user.merged_into.clone().or(existing_link);

    conn.execute(
        "
        INSERT INTO users (
            user_id, server_id, username, friendly_name, email, origin,
            is_current_server_user, is_admin, is_active, merged_into,
            created_at, last_seen_at, is_demo
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
        ON CONFLICT(user_id) DO UPDATE SET
            username = CASE WHEN excluded.username != '' AND excluded.username != 'Unknown' THEN excluded.username ELSE users.username END,
            friendly_name = COALESCE(excluded.friendly_name, users.friendly_name),
            email = COALESCE(excluded.email, users.email),
            origin = CASE WHEN users.is_current_server_user = 1 THEN users.origin ELSE excluded.origin END,
            is_current_server_user = MAX(users.is_current_server_user, excluded.is_current_server_user),
            is_admin = MAX(users.is_admin, excluded.is_admin),
            merged_into = COALESCE(users.merged_into, excluded.merged_into),
            last_seen_at = CASE
                WHEN users.last_seen_at IS NULL THEN excluded.last_seen_at
                WHEN excluded.last_seen_at IS NULL THEN users.last_seen_at
                WHEN excluded.last_seen_at > users.last_seen_at THEN excluded.last_seen_at
                ELSE users.last_seen_at
            END
        ",
        params![
            user.user_id,
            user.server_id,
            user.username,
            user.friendly_name,
            user.email,
            user.origin,
            i32::from(user.is_current_server_user),
            i32::from(user.is_admin),
            i32::from(user.is_active),
            merged_into,
            user.created_at.to_rfc3339(),
            user.last_seen_at.map(|d| d.to_rfc3339()),
            i32::from(user.is_demo),
        ],
    )?;
    Ok(())
}

pub(crate) fn upsert_library_tx(conn: &Connection, lib: &LibraryRecord) -> Result<()> {
    conn.execute(
        "
        INSERT INTO libraries (
            library_id, server_id, name, collection_type, item_count,
            total_runtime_secs, total_size_bytes, is_demo
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        ON CONFLICT(library_id) DO UPDATE SET
            name = excluded.name,
            collection_type = CASE WHEN excluded.collection_type != 'mixed' THEN excluded.collection_type ELSE libraries.collection_type END,
            item_count = CASE WHEN excluded.item_count > 0 THEN excluded.item_count ELSE libraries.item_count END,
            total_runtime_secs = CASE WHEN excluded.total_runtime_secs > 0 THEN excluded.total_runtime_secs ELSE libraries.total_runtime_secs END,
            total_size_bytes = CASE WHEN excluded.total_size_bytes > 0 THEN excluded.total_size_bytes ELSE libraries.total_size_bytes END
        ",
        params![
            lib.library_id,
            lib.server_id,
            lib.name,
            lib.collection_type,
            lib.item_count,
            lib.total_runtime_secs,
            lib.total_size_bytes,
            i32::from(lib.is_demo),
        ],
    )?;
    Ok(())
}

pub(crate) fn upsert_media_item_tx(conn: &Connection, item: &MediaItemRecord) -> Result<()> {
    // Catalog ids can repeat on different servers (especially Plex rating keys).
    if let Some(raw) = &item.genres
        && let Some(tags) = crate::preferences::tags(&serde_json::Value::String(raw.clone()))
    {
        conn.execute("INSERT OR REPLACE INTO item_genres (server_id,item_id,genres,is_demo) VALUES (?1,?2,?3,?4)",
            params![item.server_id,item.item_id,tags,item.is_demo])?;
    }
    conn.execute(
        "
        INSERT INTO media_items (
            item_id, server_id, library_id, title, media_type, series_name,
            season_name, season_number, episode_number, production_year,
            runtime_secs, container, video_codec, audio_codec, resolution,
            bitrate_kbps, genres, is_demo
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
        ON CONFLICT(item_id) DO UPDATE SET
            library_id = COALESCE(excluded.library_id, media_items.library_id),
            title = excluded.title,
            series_name = COALESCE(excluded.series_name, media_items.series_name),
            season_name = COALESCE(excluded.season_name, media_items.season_name),
            season_number = COALESCE(excluded.season_number, media_items.season_number),
            episode_number = COALESCE(excluded.episode_number, media_items.episode_number),
            production_year = COALESCE(excluded.production_year, media_items.production_year),
            runtime_secs = COALESCE(excluded.runtime_secs, media_items.runtime_secs),
            container = COALESCE(excluded.container, media_items.container),
            video_codec = COALESCE(excluded.video_codec, media_items.video_codec),
            audio_codec = COALESCE(excluded.audio_codec, media_items.audio_codec),
            resolution = COALESCE(excluded.resolution, media_items.resolution),
            bitrate_kbps = COALESCE(excluded.bitrate_kbps, media_items.bitrate_kbps),
            genres = COALESCE(excluded.genres, media_items.genres)
        ",
        params![
            item.item_id,
            item.server_id,
            item.library_id,
            item.title,
            item.media_type.as_str(),
            item.series_name,
            item.season_name,
            item.season_number,
            item.episode_number,
            item.production_year,
            item.runtime_secs,
            item.container,
            item.video_codec,
            item.audio_codec,
            item.resolution,
            item.bitrate_kbps,
            item.genres,
            i32::from(item.is_demo),
        ],
    )?;
    Ok(())
}

pub(crate) fn insert_session_tx(conn: &Connection, s: &NewPlaybackSession) -> Result<bool> {
    // Resolve canonical user if a user_identity_link exists for s.user_id
    let resolved: Option<(String, String)> = conn
        .query_row(
            "
            SELECT l.target_user_id, COALESCE(NULLIF(u.friendly_name, ''), u.username, ?2)
            FROM user_identity_links l
            LEFT JOIN users u ON u.user_id = l.target_user_id
            WHERE l.source_user_id = ?1
            ",
            params![s.user_id, s.username],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let (effective_user_id, effective_username) =
        resolved.unwrap_or_else(|| (s.user_id.clone(), s.username.clone()));

    let affected = conn.execute(
        "
        INSERT OR IGNORE INTO playback_sessions (
            fingerprint, server_id, user_id, username, raw_user_id, raw_username,
            item_id, library_id, media_type, item_name, series_name, season_name,
            season_number, episode_number, started_at, ended_at, started_epoch, ended_epoch,
            duration_secs, paused_secs, runtime_secs, percent_complete, completed,
            play_method, client_name, device_name, platform, ip_address,
            video_codec, audio_codec, target_video_codec, target_audio_codec,
            resolution, container, bitrate_kbps, source, is_demo
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16, ?17, ?18,
            ?19, ?20, ?21, ?22, ?23,
            ?24, ?25, ?26, ?27, ?28,
            ?29, ?30, ?31, ?32,
            ?33, ?34, ?35, ?36, ?37
        )
        ",
        params![
            s.fingerprint,
            s.server_id,
            effective_user_id,
            effective_username,
            s.user_id,
            s.username,
            s.item_id,
            s.library_id,
            s.media_type.as_str(),
            s.item_name,
            s.series_name,
            s.season_name,
            s.season_number,
            s.episode_number,
            s.started_at.to_rfc3339(),
            s.ended_at.to_rfc3339(),
            s.started_at.timestamp(),
            s.ended_at.timestamp(),
            s.duration_secs.max(0),
            s.paused_secs.max(0),
            s.runtime_secs,
            s.percent_complete.clamp(0.0, 100.0),
            i32::from(s.completed),
            s.play_method.as_str(),
            s.client_name,
            s.device_name,
            s.platform,
            s.ip_address,
            s.video_codec,
            s.audio_codec,
            s.target_video_codec,
            s.target_audio_codec,
            s.resolution,
            s.container,
            s.bitrate_kbps,
            s.source,
            i32::from(s.is_demo),
        ],
    )?;

    if affected > 0 {
        conn.execute(
            "
            UPDATE users
            SET last_seen_at = CASE
                WHEN last_seen_at IS NULL OR ?2 > last_seen_at THEN ?2
                ELSE last_seen_at
            END
            WHERE user_id = ?1
            ",
            params![effective_user_id, s.ended_at.to_rfc3339()],
        )?;
    }

    Ok(affected > 0)
}

pub(crate) fn upsert_live_session_record_tx(
    conn: &Connection,
    s: &NewPlaybackSession,
) -> Result<()> {
    let resolved: Option<(String, String)> = conn
        .query_row(
            "
            SELECT l.target_user_id, COALESCE(NULLIF(u.friendly_name, ''), u.username, ?2)
            FROM user_identity_links l
            LEFT JOIN users u ON u.user_id = l.target_user_id
            WHERE l.source_user_id = ?1
            ",
            params![s.user_id, s.username],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let (effective_user_id, effective_username) =
        resolved.unwrap_or_else(|| (s.user_id.clone(), s.username.clone()));

    conn.execute(
        "
        INSERT INTO playback_sessions (
            fingerprint, server_id, user_id, username, raw_user_id, raw_username,
            item_id, library_id, media_type, item_name, series_name, season_name,
            season_number, episode_number, started_at, ended_at, started_epoch, ended_epoch,
            duration_secs, paused_secs, runtime_secs, percent_complete, completed,
            play_method, client_name, device_name, platform, ip_address,
            video_codec, audio_codec, target_video_codec, target_audio_codec,
            resolution, container, bitrate_kbps, source, is_demo
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16, ?17, ?18,
            ?19, ?20, ?21, ?22, ?23,
            ?24, ?25, ?26, ?27, ?28,
            ?29, ?30, ?31, ?32,
            ?33, ?34, ?35, ?36, ?37
        )
        ON CONFLICT(fingerprint) DO UPDATE SET
            user_id = excluded.user_id,
            username = excluded.username,
            source = excluded.source,
            library_id = COALESCE(excluded.library_id, playback_sessions.library_id),
            ended_at = excluded.ended_at,
            ended_epoch = excluded.ended_epoch,
            duration_secs = MAX(playback_sessions.duration_secs, excluded.duration_secs),
            paused_secs = MAX(playback_sessions.paused_secs, excluded.paused_secs),
            runtime_secs = COALESCE(excluded.runtime_secs, playback_sessions.runtime_secs),
            percent_complete = MAX(playback_sessions.percent_complete, excluded.percent_complete),
            completed = MAX(playback_sessions.completed, excluded.completed),
            play_method = CASE
                WHEN excluded.play_method = 'Transcode' OR playback_sessions.play_method = 'Transcode' THEN 'Transcode'
                WHEN excluded.play_method = 'DirectStream' OR playback_sessions.play_method = 'DirectStream' THEN 'DirectStream'
                ELSE excluded.play_method
            END,
            ip_address = COALESCE(excluded.ip_address, playback_sessions.ip_address),
            video_codec = COALESCE(excluded.video_codec, playback_sessions.video_codec),
            audio_codec = COALESCE(excluded.audio_codec, playback_sessions.audio_codec),
            target_video_codec = COALESCE(excluded.target_video_codec, playback_sessions.target_video_codec),
            target_audio_codec = COALESCE(excluded.target_audio_codec, playback_sessions.target_audio_codec),
            resolution = COALESCE(excluded.resolution, playback_sessions.resolution),
            container = COALESCE(excluded.container, playback_sessions.container),
            bitrate_kbps = COALESCE(excluded.bitrate_kbps, playback_sessions.bitrate_kbps)
        ",
        params![
            s.fingerprint,
            s.server_id,
            effective_user_id,
            effective_username,
            s.user_id,
            s.username,
            s.item_id,
            s.library_id,
            s.media_type.as_str(),
            s.item_name,
            s.series_name,
            s.season_name,
            s.season_number,
            s.episode_number,
            s.started_at.to_rfc3339(),
            s.ended_at.to_rfc3339(),
            s.started_at.timestamp(),
            s.ended_at.timestamp(),
            s.duration_secs.max(0),
            s.paused_secs.max(0),
            s.runtime_secs,
            s.percent_complete.clamp(0.0, 100.0),
            i32::from(s.completed),
            s.play_method.as_str(),
            s.client_name,
            s.device_name,
            s.platform,
            s.ip_address,
            s.video_codec,
            s.audio_codec,
            s.target_video_codec,
            s.target_audio_codec,
            s.resolution,
            s.container,
            s.bitrate_kbps,
            s.source,
            i32::from(s.is_demo),
        ],
    )?;

    conn.execute(
        "
        UPDATE users
        SET last_seen_at = CASE
            WHEN last_seen_at IS NULL OR ?2 > last_seen_at THEN ?2
            ELSE last_seen_at
        END
        WHERE user_id = ?1
        ",
        params![effective_user_id, s.ended_at.to_rfc3339()],
    )?;

    Ok(())
}

pub fn parse_dt_opt(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    // Common SQLite / PostgreSQL / Jellystat timestamp variations
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f%#z",
        "%Y-%m-%d %H:%M:%S%#z",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(trimmed, fmt) {
            return Some(dt.with_timezone(&Utc));
        }
        if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(Utc.from_utc_datetime(&ndt));
        }
    }
    if let Ok(epoch) = trimmed.parse::<i64>() {
        // Distinguish seconds vs milliseconds
        if epoch > 10_000_000_000 {
            return Utc.timestamp_millis_opt(epoch).single();
        } else if epoch > 0 {
            return Utc.timestamp_opt(epoch, 0).single();
        }
    }
    None
}
