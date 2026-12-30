use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, TimeZone, Utc};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::db::{Database, parse_dt_opt};
use crate::models::{
    ImportReport, LibraryRecord, MediaItemRecord, MediaType, NewPlaybackSession, PlayMethod,
    TrackedUser,
};
use crate::sync::{classify_resolution, normalize_uuid_str};

mod plex_history;

/// Largest upload or extracted archive entry. Plex library databases often exceed 512 MiB.
pub const MAX_IMPORT_BYTES: usize = 1024 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub override_server_id: Option<String>,
    pub auto_match_users: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            override_server_id: None,
            auto_match_users: true,
        }
    }
}

#[derive(Default)]
struct StagedIngest {
    detected_format: String,
    users: HashMap<String, TrackedUser>,
    libraries: HashMap<String, LibraryRecord>,
    items: HashMap<String, MediaItemRecord>,
    sessions: Vec<NewPlaybackSession>,
    warnings: Vec<String>,
}

/// Universal importer entry point from raw bytes (web multipart upload or file read).
/// Automatically detects:
/// - `.zip` archives wrapping any supported backup (e.g. `tautulli.backup-*.sched.db.zip`, zipped `.json`/`.sql`/`.bac`)
/// - Tautulli SQLite database (`tautulli.db` from Plex)
/// - Plex library database (`com.plexapp.plugins.library.db`), rebuilding plays from watch history
/// - Jellystat v2 SQLite backup (`.bac` / `.sqlite` / `.db`)
/// - Jellystat v1 monolithic JSON backup (`.json`)
/// - Jellystat streaming JSONL backup (`.jsonl` / `.ndjson`)
/// - Jellystat PostgreSQL `pg_dump` (`.sql`)
/// - Tautulli JSON export (`get_history` API response or JSON array)
/// - Tautulli CSV history export (`.csv`)
/// - Jellyfin Playback Reporting TSV/CSV export (`.tsv` / `.csv`)
pub fn import_bytes(
    db: &Database,
    filename: &str,
    bytes: &[u8],
    options: &ImportOptions,
) -> Result<ImportReport> {
    let started = Instant::now();
    if bytes.is_empty() {
        bail!("Uploaded file '{}' is empty", filename);
    }

    // Automatically extract `.zip` archives (magic bytes `PK\x03\x04` or `.zip` extension)
    if (bytes.len() >= 4 && &bytes[..4] == b"PK\x03\x04")
        || filename.to_ascii_lowercase().ends_with(".zip")
    {
        let (inner_name, inner_bytes) = extract_supported_from_zip(filename, bytes)?;
        let mut report = import_bytes(db, &inner_name, &inner_bytes, options)?;
        report.filename = format!("{filename} → {inner_name}");
        report.detected_format = format!("{} (extracted from ZIP)", report.detected_format);
        report.duration_ms = started.elapsed().as_millis();
        return Ok(report);
    }

    let mut staged = if bytes.len() >= 16 && &bytes[..15] == b"SQLite format 3" {
        let mut tmp = tempfile::Builder::new()
            .prefix("octistat_import_")
            .suffix(".sqlite")
            .tempfile()
            .context("Failed to stage temporary SQLite file for import")?;
        std::io::Write::write_all(&mut tmp, bytes)?;
        parse_sqlite_backup(tmp.path(), db, options)?
    } else {
        let text = String::from_utf8_lossy(bytes);
        parse_text_backup(filename, &text, options)?
    };

    // Ensure every session user has a corresponding TrackedUser record so User Identity Matching can display & link them
    for s in &staged.sessions {
        staged.users.entry(s.user_id.clone()).or_insert_with(|| {
            let origin = if s.source.starts_with("tautulli") {
                "tautulli_plex"
            } else {
                "jellystat"
            };
            TrackedUser {
                user_id: s.user_id.clone(),
                server_id: s.server_id.clone(),
                username: s.username.clone(),
                friendly_name: None,
                email: None,
                origin: origin.to_string(),
                is_current_server_user: false,
                is_admin: false,
                is_active: true,
                merged_into: None,
                created_at: s.started_at,
                last_seen_at: Some(s.ended_at),
                is_demo: false,
            }
        });
    }

    let shortened = staged
        .sessions
        .iter_mut()
        .filter_map(|s| s.limit_overlong().then_some(()))
        .count();
    if shortened > 0 {
        staged.warnings.push(format!(
            "Shortened {shortened} sessions that ran more than an hour past their title's length. The original recorder likely never closed them."
        ));
    }

    let users_vec: Vec<TrackedUser> = staged.users.into_values().collect();
    let libs_vec: Vec<LibraryRecord> = staged.libraries.into_values().collect();
    let items_vec: Vec<MediaItemRecord> = staged.items.into_values().collect();

    let (sessions_imported, sessions_skipped_duplicate) =
        db.batch_ingest(&users_vec, &libs_vec, &items_vec, &staged.sessions)?;

    let users_auto_matched = if options.auto_match_users {
        db.auto_match_imported_users()
            .map(|(matched, _)| matched)
            .unwrap_or(0)
    } else {
        0
    };

    let mut report = ImportReport {
        id: 0,
        filename: filename.to_string(),
        detected_format: staged.detected_format,
        users_imported: users_vec.len(),
        users_auto_matched,
        libraries_imported: libs_vec.len(),
        items_imported: items_vec.len(),
        sessions_imported,
        sessions_skipped_duplicate,
        warnings: staged.warnings,
        imported_at: Utc::now(),
        duration_ms: started.elapsed().as_millis(),
    };

    db.record_import_job(&mut report)?;
    Ok(report)
}

pub fn import_file(db: &Database, path: &Path, options: &ImportOptions) -> Result<ImportReport> {
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("backup");
    let bytes =
        std::fs::read(path).with_context(|| format!("Failed to read import file {:?}", path))?;
    import_bytes(db, filename, &bytes, options)
}

/// Extracts the best supported backup file from a `.zip` archive (e.g. `tautulli.backup-*.sched.db.zip`).
/// Includes a safety cap (`MAX_IMPORT_BYTES`) against zip bombs.
fn extract_supported_from_zip(archive_name: &str, bytes: &[u8]) -> Result<(String, Vec<u8>)> {
    use std::io::Read;

    const MAX_EXTRACTED_BYTES: u64 = MAX_IMPORT_BYTES as u64;
    const SUPPORTED_EXTS: &[&str] = &[
        ".db", ".sqlite", ".sqlite3", ".bac", ".json", ".jsonl", ".ndjson", ".sql", ".csv", ".tsv",
    ];

    let cursor = std::io::Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .with_context(|| format!("Failed to open ZIP archive '{archive_name}'"))?;

    let mut chosen: Option<(usize, String, u64)> = None;
    let mut skipped_ini = false;

    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .with_context(|| format!("Failed reading entry #{i} in '{archive_name}'"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".ini") {
            skipped_ini = true;
            continue;
        }
        if SUPPORTED_EXTS.iter().any(|ext| lower.ends_with(ext)) {
            let size = entry.size();
            // Prefer the largest supported file (or SQLite db over text if tied)
            let is_better = match &chosen {
                None => true,
                Some((_, _, best_size)) => size > *best_size,
            };
            if is_better {
                chosen = Some((i, name, size));
            }
        }
    }

    let Some((idx, entry_name, declared_size)) = chosen else {
        if skipped_ini {
            bail!(
                "ZIP archive '{archive_name}' only contains a Tautulli config (.ini) file — upload a `tautulli.backup-*.sched.db.zip` database backup instead."
            );
        }
        bail!(
            "No supported backup file (.db, .sqlite, .bac, .json, .jsonl, .sql, .csv, .tsv) found inside '{archive_name}'"
        );
    };

    if declared_size > MAX_EXTRACTED_BYTES {
        bail!("Entry '{entry_name}' inside '{archive_name}' exceeds the 1 GiB extraction limit");
    }

    let mut entry = archive.by_index(idx)?;
    let mut out = Vec::new();
    let mut limited = entry.by_ref().take(MAX_EXTRACTED_BYTES + 1);
    limited.read_to_end(&mut out)?;
    if out.len() as u64 > MAX_EXTRACTED_BYTES {
        bail!("Entry '{entry_name}' inside '{archive_name}' exceeds the 1 GiB extraction limit");
    }

    let base_name = Path::new(&entry_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&entry_name)
        .to_string();

    Ok((base_name, out))
}

// ============================================================================
// SQLite Importers: Tautulli (`tautulli.db`) & Jellystat v2 (`.bac`)
// ============================================================================

fn parse_sqlite_backup(
    path: &Path,
    db: &Database,
    options: &ImportOptions,
) -> Result<StagedIngest> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .context("Failed to open SQLite backup file")?;

    let mut tables = Vec::<String>::new();
    {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .context("Not a valid SQLite database")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for r in rows {
            tables.push(r?);
        }
    }

    let has_table_ci = |target: &str| tables.iter().any(|t| t.eq_ignore_ascii_case(target));

    if has_table_ci("session_history") {
        parse_tautulli_sqlite(&conn, &tables, options)
    } else if plex_history::is_plex_library(&tables) {
        plex_history::parse(&conn, db, options)
    } else {
        parse_jellystat_sqlite(&conn, &tables, options)
    }
}

fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let mut cols = Vec::new();
    let mut stmt = conn.prepare(&format!(
        "PRAGMA table_info(\"{}\")",
        table.replace('"', "")
    ))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for r in rows {
        cols.push(r?);
    }
    Ok(cols)
}

fn sqlite_table_to_json_rows(conn: &Connection, table: &str) -> Result<Vec<Map<String, Value>>> {
    let cols = table_columns(conn, table)?;
    if cols.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!("SELECT * FROM \"{}\"", table.replace('"', ""));
    let mut stmt = conn.prepare(&sql)?;
    let col_count = cols.len();

    let rows = stmt.query_map([], |row| {
        let mut obj = Map::with_capacity(col_count);
        for (i, col_name) in cols.iter().enumerate() {
            let val_ref = row.get_ref(i)?;
            let jv = match val_ref {
                rusqlite::types::ValueRef::Null => Value::Null,
                rusqlite::types::ValueRef::Integer(n) => Value::Number(n.into()),
                rusqlite::types::ValueRef::Real(f) => serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
                rusqlite::types::ValueRef::Text(bytes) => {
                    Value::String(String::from_utf8_lossy(bytes).into_owned())
                }
                rusqlite::types::ValueRef::Blob(_) => Value::Null,
            };
            obj.insert(col_name.clone(), jv);
        }
        Ok(obj)
    })?;

    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn parse_tautulli_sqlite(
    conn: &Connection,
    tables: &[String],
    options: &ImportOptions,
) -> Result<StagedIngest> {
    let mut staged = StagedIngest {
        detected_format: "Tautulli SQLite Database (Plex)".to_string(),
        ..Default::default()
    };

    let server_id = options
        .override_server_id
        .clone()
        .unwrap_or_else(|| "plex_tautulli".to_string());

    let find_table = |name: &str| -> Option<&str> {
        tables
            .iter()
            .find(|t| t.eq_ignore_ascii_case(name))
            .map(String::as_str)
    };

    // 1. Parse Tautulli `users`
    if let Some(u_tbl) = find_table("users") {
        for row in sqlite_table_to_json_rows(conn, u_tbl)? {
            let raw_id = get_str(&row, &["user_id", "id"]).unwrap_or_default();
            let uname = get_str(&row, &["username", "friendly_name"]).unwrap_or_default();
            if raw_id.is_empty() && uname.is_empty() {
                continue;
            }
            if uname.eq_ignore_ascii_case("Local") && raw_id == "0" {
                // Keep only if sessions reference it, skip noisy placeholder otherwise
                continue;
            }
            let uid = format!(
                "tautulli:{}",
                if raw_id.is_empty() {
                    uname.to_ascii_lowercase()
                } else {
                    raw_id
                }
            );
            let friendly =
                get_str(&row, &["friendly_name"]).filter(|f| !f.is_empty() && f != &uname);
            let email = get_str(&row, &["email"]).filter(|e| !e.is_empty());
            let is_admin = get_bool(&row, &["is_admin"]).unwrap_or(false);

            staged.users.insert(
                uid.clone(),
                TrackedUser {
                    user_id: uid,
                    server_id: server_id.clone(),
                    username: if uname.is_empty() {
                        friendly.clone().unwrap_or_else(|| "Plex User".to_string())
                    } else {
                        uname
                    },
                    friendly_name: friendly,
                    email,
                    origin: "tautulli_plex".to_string(),
                    is_current_server_user: false,
                    is_admin,
                    is_active: true,
                    merged_into: None,
                    created_at: Utc::now(),
                    last_seen_at: None,
                    is_demo: false,
                },
            );
        }
    }

    // 2. Parse Tautulli `library_sections`
    if let Some(l_tbl) = find_table("library_sections") {
        for row in sqlite_table_to_json_rows(conn, l_tbl)? {
            let sec_id = get_str(&row, &["section_id", "id"]).unwrap_or_default();
            let name = get_str(&row, &["section_name", "name"]).unwrap_or_default();
            if sec_id.is_empty() || name.is_empty() {
                continue;
            }
            let sec_type = get_str(&row, &["section_type"]).unwrap_or_else(|| "mixed".to_string());
            let count = get_i64(&row, &["count"]).unwrap_or(0);
            let lib_id = format!("tautulli-lib:{sec_id}");
            staged.libraries.insert(
                lib_id.clone(),
                LibraryRecord {
                    library_id: lib_id,
                    server_id: server_id.clone(),
                    name,
                    collection_type: match sec_type.as_str() {
                        "movie" => "movies".to_string(),
                        "show" => "tvshows".to_string(),
                        "artist" => "music".to_string(),
                        other => other.to_string(),
                    },
                    item_count: count,
                    total_runtime_secs: 0,
                    total_size_bytes: 0,
                    is_demo: false,
                },
            );
        }
    }

    // 3. Load metadata & media_info keyed by `id`
    let mut meta_by_id: HashMap<i64, Map<String, Value>> = HashMap::new();
    if let Some(m_tbl) = find_table("session_history_metadata") {
        for row in sqlite_table_to_json_rows(conn, m_tbl)? {
            if let Some(id) = get_i64(&row, &["id"]) {
                meta_by_id.insert(id, row);
            }
        }
    }

    let mut info_by_id: HashMap<i64, Map<String, Value>> = HashMap::new();
    if let Some(i_tbl) = find_table("session_history_media_info") {
        for row in sqlite_table_to_json_rows(conn, i_tbl)? {
            if let Some(id) = get_i64(&row, &["id"]) {
                info_by_id.insert(id, row);
            }
        }
    }

    // 4. Parse `session_history` and merge with metadata + media_info
    let sh_tbl = find_table("session_history").expect("session_history checked");
    for mut sh in sqlite_table_to_json_rows(conn, sh_tbl)? {
        if let Some(id) = get_i64(&sh, &["id"]) {
            if let Some(meta) = meta_by_id.get(&id) {
                for (k, v) in meta {
                    sh.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            if let Some(mi) = info_by_id.get(&id) {
                for (k, v) in mi {
                    sh.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        if let Some(sess) = normalize_tautulli_row(
            &sh,
            &staged.users,
            &server_id,
            "tautulli_db",
            &mut staged.items,
        ) {
            staged.sessions.push(sess);
        }
    }

    Ok(staged)
}

fn parse_jellystat_sqlite(
    conn: &Connection,
    tables: &[String],
    options: &ImportOptions,
) -> Result<StagedIngest> {
    let mut staged = StagedIngest {
        detected_format: "Jellystat SQLite Backup (.bac)".to_string(),
        ..Default::default()
    };

    for tbl in tables {
        let lower = tbl.to_ascii_lowercase();
        if lower.contains("user") && !lower.contains("activity") && !lower.contains("usage") {
            let rows = sqlite_table_to_json_rows(conn, tbl)?;
            ingest_jellystat_users(&rows, options, &mut staged);
        } else if lower == "jf_libraries" || lower == "libraries" {
            let rows = sqlite_table_to_json_rows(conn, tbl)?;
            ingest_jellystat_libraries(&rows, options, &mut staged);
        } else if lower == "jf_library_items"
            || lower == "library_items"
            || lower == "libraryitems"
            || lower == "jf_library_episodes"
            || lower == "libraryepisodes"
        {
            let rows = sqlite_table_to_json_rows(conn, tbl)?;
            ingest_jellystat_items(&rows, options, &mut staged);
        }
    }

    let mut found_activity_table = false;
    for tbl in tables {
        let lower = tbl.to_ascii_lowercase();
        if lower.contains("playback_activity")
            || lower == "playbackactivity"
            || lower == "activity"
            || lower.contains("playback_reporting")
            || lower == "playbackreporting"
        {
            found_activity_table = true;
            let rows = sqlite_table_to_json_rows(conn, tbl)?;
            ingest_jellystat_activities(&rows, "jellystat_bac", options, &mut staged);
        }
    }

    if !found_activity_table {
        bail!(
            "Unrecognized SQLite schema (found tables: {}). Expected Jellystat (.bac), Tautulli (tautulli.db) or Plex library (com.plexapp.plugins.library.db) tables.",
            tables.join(", ")
        );
    }

    Ok(staged)
}

// ============================================================================
// Text Importers: JSON, JSONL, Tautulli CSV, Playback Reporting TSV/CSV
// ============================================================================

fn parse_text_backup(filename: &str, text: &str, options: &ImportOptions) -> Result<StagedIngest> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        bail!("Backup file contains no data");
    }

    // 1. Try parsing as complete JSON document (Object or Array)
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        return parse_json_value(val, options);
    }

    // 2. Check for JSONL / NDJSON (each line is a JSON object)
    let first_line = trimmed.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    if first_line.trim_start().starts_with('{') {
        return parse_jsonl(trimmed, options);
    }

    // 2.5 Check for PostgreSQL `pg_dump` (.sql) backup from Jellystat v1 Postgres container!
    if trimmed.contains("COPY public.jf_")
        || trimmed.contains("COPY jf_")
        || (filename.to_ascii_lowercase().ends_with(".sql")
            && trimmed.contains("jf_playback_activity"))
    {
        return parse_postgres_pgdump(trimmed, options);
    }

    // 3. Otherwise parse as CSV or TSV (Tautulli CSV export or Jellyfin Playback Reporting TSV/CSV)
    parse_delimited_text(filename, trimmed, options)
}

fn parse_json_value(val: Value, options: &ImportOptions) -> Result<StagedIngest> {
    match val {
        Value::Object(root) => {
            // Check for Tautulli API response: {"response": {"data": {"data": [...]}}}
            if let Some(tautulli_rows) = root
                .get("response")
                .and_then(|r| r.get("data"))
                .and_then(|d| d.get("data").or(Some(d)))
                .and_then(Value::as_array)
            {
                return parse_tautulli_json_array(tautulli_rows, options);
            }
            if let Some(tautulli_rows) = root.get("tautulli_history").and_then(Value::as_array) {
                return parse_tautulli_json_array(tautulli_rows, options);
            }

            // Jellystat monolithic JSON object: {"jf_users": [...], "jf_libraries": [...], "jf_playback_activity": [...]}
            // (Also handle nested `{"data": {"jf_users": ...}}` or `{"tables": {...}}`)
            let tables_obj = if let Some(inner) = root.get("tables").and_then(Value::as_object) {
                inner
            } else if root.get("data").and_then(Value::as_object).is_some()
                && !root
                    .keys()
                    .any(|k| k.to_ascii_lowercase().starts_with("jf_"))
            {
                root.get("data").and_then(Value::as_object).unwrap()
            } else {
                &root
            };

            let mut staged = StagedIngest {
                detected_format: "Jellystat JSON Backup".to_string(),
                ..Default::default()
            };

            // Pass 1a: users, libraries, and top-level library items (movies/series)
            for (k, v) in tables_obj {
                let lower = k.to_ascii_lowercase();
                let Some(arr) = v.as_array() else { continue };
                let maps = value_slice_to_maps(arr);
                if lower == "jf_users" || lower == "users" {
                    ingest_jellystat_users(&maps, options, &mut staged);
                } else if lower == "jf_libraries" || lower == "libraries" {
                    ingest_jellystat_libraries(&maps, options, &mut staged);
                } else if lower == "jf_library_items" || lower == "library_items" {
                    ingest_jellystat_items(&maps, options, &mut staged);
                }
            }
            // Pass 1b: episodes (can now resolve SeriesId -> parent library_id from Pass 1a!)
            for (k, v) in tables_obj {
                let lower = k.to_ascii_lowercase();
                if (lower == "jf_library_episodes" || lower == "library_episodes")
                    && let Some(arr) = v.as_array()
                {
                    let maps = value_slice_to_maps(arr);
                    ingest_jellystat_items(&maps, options, &mut staged);
                }
            }

            // Pass 2: playback activity tables
            let mut matched_any = !staged.users.is_empty() || !staged.libraries.is_empty();
            for (k, v) in tables_obj {
                let lower = k.to_ascii_lowercase();
                let Some(arr) = v.as_array() else { continue };
                if lower.contains("playback_activity")
                    || lower.contains("playback_reporting")
                    || lower == "activity"
                    || lower == "sessions"
                    || lower == "history"
                {
                    matched_any = true;
                    let maps = value_slice_to_maps(arr);
                    if looks_like_tautulli_maps(&maps) {
                        staged.detected_format = "Tautulli JSON Export".to_string();
                        let srv = options
                            .override_server_id
                            .clone()
                            .unwrap_or_else(|| "plex_tautulli".to_string());
                        for m in &maps {
                            if let Some(s) = normalize_tautulli_row(
                                m,
                                &staged.users,
                                &srv,
                                "tautulli_json",
                                &mut staged.items,
                            ) {
                                staged.sessions.push(s);
                            }
                        }
                    } else {
                        ingest_jellystat_activities(&maps, "jellystat_json", options, &mut staged);
                    }
                }
            }

            if !matched_any {
                bail!("Unrecognized JSON object structure: expected Jellystat or Tautulli keys");
            }
            Ok(staged)
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return Ok(StagedIngest {
                    detected_format: "Empty JSON Backup".to_string(),
                    ..Default::default()
                });
            }

            // Check if array of Jellystat table wrappers: `[{"jf_users": [...]}, {"jf_playback_activity": [...]}]`
            // or `[{"tableName": "jf_users", "data": [...]}]`
            if let Some(first_obj) = arr[0].as_object()
                && (first_obj.contains_key("tableName")
                    || first_obj.contains_key("table")
                    || first_obj
                        .keys()
                        .any(|k| k.to_ascii_lowercase().starts_with("jf_")))
            {
                let mut combined = Map::new();
                for entry in &arr {
                    if let Some(obj) = entry.as_object() {
                        if let (Some(tname), Some(rows)) = (
                            obj.get("tableName")
                                .or_else(|| obj.get("table"))
                                .and_then(Value::as_str),
                            obj.get("data").or_else(|| obj.get("rows")),
                        ) {
                            combined.insert(tname.to_string(), rows.clone());
                        } else {
                            for (k, v) in obj {
                                combined.insert(k.clone(), v.clone());
                            }
                        }
                    }
                }
                return parse_json_value(Value::Object(combined), options);
            }

            let maps = value_slice_to_maps(&arr);
            if looks_like_tautulli_maps(&maps) {
                parse_tautulli_json_array(&arr, options)
            } else {
                let mut staged = StagedIngest {
                    detected_format: "Jellystat JSON Activity Array".to_string(),
                    ..Default::default()
                };
                ingest_jellystat_activities(&maps, "jellystat_json", options, &mut staged);
                Ok(staged)
            }
        }
        _ => bail!("Invalid JSON root type: expected object or array"),
    }
}

fn parse_tautulli_json_array(arr: &[Value], options: &ImportOptions) -> Result<StagedIngest> {
    let mut staged = StagedIngest {
        detected_format: "Tautulli JSON History Export (Plex)".to_string(),
        ..Default::default()
    };
    let server_id = options
        .override_server_id
        .clone()
        .unwrap_or_else(|| "plex_tautulli".to_string());
    let maps = value_slice_to_maps(arr);
    for m in &maps {
        if let Some(s) = normalize_tautulli_row(
            m,
            &staged.users,
            &server_id,
            "tautulli_json",
            &mut staged.items,
        ) {
            staged.sessions.push(s);
        }
    }
    Ok(staged)
}

fn parse_jsonl(text: &str, options: &ImportOptions) -> Result<StagedIngest> {
    let mut staged = StagedIngest {
        detected_format: "Jellystat Streaming JSONL Backup".to_string(),
        ..Default::default()
    };
    let mut user_rows = Vec::new();
    let mut lib_rows = Vec::new();
    let mut item_rows = Vec::new();
    let mut activity_rows = Vec::new();

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let val: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                if staged.warnings.len() < 10 {
                    staged.warnings.push(format!(
                        "Skipped malformed JSONL line {}: {e}",
                        line_idx + 1
                    ));
                }
                continue;
            }
        };
        let Some(obj) = val.as_object() else { continue };

        // Wrapped line format: `{"table": "jf_playback_activity", "data": {...}}` or `{"table": ..., "rows": [...]}`
        if let Some(tbl) = obj
            .get("table")
            .or_else(|| obj.get("tableName"))
            .or_else(|| obj.get("type"))
            .and_then(Value::as_str)
        {
            let lower = tbl.to_ascii_lowercase();
            let payload = obj
                .get("data")
                .or_else(|| obj.get("row"))
                .or_else(|| obj.get("rows"))
                .or_else(|| obj.get("record"));
            let push_into = |target: &mut Vec<Map<String, Value>>, p: Option<&Value>| {
                if let Some(Value::Object(m)) = p {
                    target.push(m.clone());
                } else if let Some(Value::Array(a)) = p {
                    for item in a {
                        if let Some(m) = item.as_object() {
                            target.push(m.clone());
                        }
                    }
                }
            };
            if lower.contains("user") && !lower.contains("activity") {
                push_into(&mut user_rows, payload);
            } else if lower.contains("librar")
                && !lower.contains("item")
                && !lower.contains("episode")
                && !lower.contains("season")
            {
                push_into(&mut lib_rows, payload);
            } else if lower.contains("library_item") || lower.contains("library_episode") {
                push_into(&mut item_rows, payload);
            } else if lower.contains("playback") || lower.contains("activity") {
                push_into(&mut activity_rows, payload);
            }
        } else if obj
            .keys()
            .any(|k| k.to_ascii_lowercase().starts_with("jf_"))
        {
            // Single-line table chunk `{"jf_users": [...]}`
            for (k, v) in obj {
                let lower = k.to_ascii_lowercase();
                if let Some(arr) = v.as_array() {
                    let maps = value_slice_to_maps(arr);
                    if lower == "jf_users" {
                        user_rows.extend(maps);
                    } else if lower == "jf_libraries" {
                        lib_rows.extend(maps);
                    } else if lower == "jf_library_items" || lower == "jf_library_episodes" {
                        item_rows.extend(maps);
                    } else if lower.contains("playback") {
                        activity_rows.extend(maps);
                    }
                }
            }
        } else {
            activity_rows.push(obj.clone());
        }
    }

    ingest_jellystat_users(&user_rows, options, &mut staged);
    ingest_jellystat_libraries(&lib_rows, options, &mut staged);
    ingest_jellystat_items(&item_rows, options, &mut staged);

    if looks_like_tautulli_maps(&activity_rows) {
        staged.detected_format = "Tautulli JSONL Export (Plex)".to_string();
        let srv = options
            .override_server_id
            .clone()
            .unwrap_or_else(|| "plex_tautulli".to_string());
        for m in &activity_rows {
            if let Some(s) =
                normalize_tautulli_row(m, &staged.users, &srv, "tautulli_json", &mut staged.items)
            {
                staged.sessions.push(s);
            }
        }
    } else {
        ingest_jellystat_activities(&activity_rows, "jellystat_jsonl", options, &mut staged);
    }

    Ok(staged)
}

fn parse_delimited_text(
    filename: &str,
    text: &str,
    options: &ImportOptions,
) -> Result<StagedIngest> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let Some(first_line) = lines.next() else {
        bail!("CSV/TSV file has no rows");
    };

    let tab_count = first_line.matches('\t').count();
    let comma_count = first_line.matches(',').count();
    let delim = if tab_count >= 4 && (tab_count > comma_count || filename.ends_with(".tsv")) {
        '\t'
    } else {
        ','
    };

    let first_fields = split_delimited_line(first_line, delim);
    let lower_first: Vec<String> = first_fields
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();

    // Check if headerless Jellyfin Playback Reporting TSV:
    // Col 0 is timestamp `2024-...`, Col 1 is UserId, Col 2 is ItemId, Col 3 is ItemType, Col 4 is ItemName, Col 5 is PlaybackMethod, Col 6 is ClientName, Col 7 is DeviceName, Col 8 is PlayDuration
    if parse_dt_opt(first_fields.first().map(String::as_str).unwrap_or("")).is_some()
        && first_fields.len() >= 9
    {
        let mut staged = StagedIngest {
            detected_format: "Jellyfin Playback Reporting TSV".to_string(),
            ..Default::default()
        };
        let srv = options
            .override_server_id
            .clone()
            .unwrap_or_else(|| "jellyfin_imported".to_string());

        for raw in std::iter::once(first_line).chain(lines) {
            let cols = split_delimited_line(raw, delim);
            if cols.len() < 9 {
                continue;
            }
            let Some(ended_at) = parse_dt_opt(&cols[0]) else {
                continue;
            };
            let uid = normalize_uuid_str(&cols[1]);
            let item_id = normalize_uuid_str(&cols[2]);
            let media_type = MediaType::from_loose(&cols[3]);
            let raw_title = cols[4].trim().to_string();
            let (series_name, item_name) = split_series_title(&raw_title, media_type);
            let play_method = PlayMethod::from_loose(&cols[5]);
            let client_name = non_empty(&cols[6], "Jellyfin Client");
            let device_name = non_empty(&cols[7], "Device");
            let duration_secs = cols[8].trim().parse::<f64>().unwrap_or(0.0).round() as i64;
            let paused_secs = cols
                .get(9)
                .and_then(|s| s.trim().parse::<f64>().ok())
                .unwrap_or(0.0)
                .round() as i64;
            if duration_secs <= 0 {
                continue;
            }
            let started_at = ended_at - Duration::seconds(duration_secs + paused_secs);
            let fingerprint = compute_fingerprint(
                "pr_tsv",
                &srv,
                &uid,
                &item_id,
                started_at.timestamp(),
                duration_secs,
            );
            staged.sessions.push(NewPlaybackSession {
                fingerprint,
                server_id: srv.clone(),
                user_id: uid.clone(),
                username: format!("User {}", &uid[..uid.len().min(8)]),
                item_id,
                library_id: None,
                media_type,
                item_name,
                series_name,
                season_name: None,
                season_number: None,
                episode_number: None,
                started_at,
                ended_at,
                duration_secs,
                paused_secs,
                runtime_secs: None,
                percent_complete: 100.0,
                completed: true,
                play_method,
                client_name,
                device_name,
                platform: None,
                ip_address: None,
                video_codec: None,
                audio_codec: None,
                target_video_codec: None,
                target_audio_codec: None,
                resolution: None,
                container: None,
                bitrate_kbps: None,
                source: "playback_reporting".to_string(),
                is_demo: false,
            });
        }
        return Ok(staged);
    }

    // Headered CSV / TSV: map each row into a JSON Map and dispatch to Tautulli or Jellystat normalizer
    let headers: Vec<String> = first_fields
        .into_iter()
        .map(|h| h.trim().to_string())
        .collect();
    let mut maps = Vec::new();
    for raw in lines {
        let vals = split_delimited_line(raw, delim);
        if vals.is_empty() {
            continue;
        }
        let mut obj = Map::with_capacity(headers.len());
        for (idx, h) in headers.iter().enumerate() {
            if let Some(v) = vals.get(idx) {
                obj.insert(h.clone(), Value::String(v.trim().to_string()));
            }
        }
        maps.push(obj);
    }

    let is_tautulli_csv = lower_first.iter().any(|h| {
        matches!(
            h.as_str(),
            "transcode_decision"
                | "paused_counter"
                | "grandparent_title"
                | "rating_key"
                | "friendly_name"
                | "player"
        )
    });

    if is_tautulli_csv || looks_like_tautulli_maps(&maps) {
        let mut staged = StagedIngest {
            detected_format: "Tautulli CSV History Export (Plex)".to_string(),
            ..Default::default()
        };
        let srv = options
            .override_server_id
            .clone()
            .unwrap_or_else(|| "plex_tautulli".to_string());
        for m in &maps {
            if let Some(s) =
                normalize_tautulli_row(m, &staged.users, &srv, "tautulli_csv", &mut staged.items)
            {
                staged.sessions.push(s);
            }
        }
        Ok(staged)
    } else {
        let mut staged = StagedIngest {
            detected_format: "Jellystat / Playback Reporting CSV".to_string(),
            ..Default::default()
        };
        ingest_jellystat_activities(&maps, "jellystat_json", options, &mut staged);
        Ok(staged)
    }
}

// ============================================================================
// Normalizers for Jellystat & Tautulli (Plex) Rows
// ============================================================================

fn ingest_jellystat_users(
    rows: &[Map<String, Value>],
    options: &ImportOptions,
    staged: &mut StagedIngest,
) {
    for row in rows {
        let Some(raw_id) = get_str(row, &["Id", "id", "UserId", "user_id", "JellyfinId"]) else {
            continue;
        };
        // Note: In Jellystat v1 `jf_users`, `"Id"` is the Jellyfin User UUID; in v2 `"user_id"` may be the UUID while `"id"` is integer PK.
        let jf_uid = get_str(row, &["user_id", "UserId", "JellyfinId"])
            .filter(|s| s.len() >= 16)
            .unwrap_or(raw_id);
        let uid = normalize_uuid_str(&jf_uid);
        let uname = get_str(row, &["Name", "name", "UserName", "username"])
            .unwrap_or_else(|| format!("User {}", &uid[..uid.len().min(8)]));
        let srv = options
            .override_server_id
            .clone()
            .or_else(|| get_str(row, &["ServerId", "server_id"]))
            .unwrap_or_else(|| "jellystat_imported".to_string());
        let is_admin = get_bool(row, &["IsAdministrator", "is_admin", "IsAdmin"]).unwrap_or(false);
        let is_active = !get_bool(row, &["IsDisabled", "is_disabled"]).unwrap_or(false);
        let last_seen = get_str(
            row,
            &[
                "LastActivityDate",
                "last_activity_date",
                "LastSeen",
                "date_created",
            ],
        )
        .and_then(|s| parse_dt_opt(&s));
        let created_at = get_str(row, &["DateCreated", "date_created", "CreatedAt"])
            .and_then(|s| parse_dt_opt(&s))
            .unwrap_or_else(Utc::now);

        staged.users.insert(
            uid.clone(),
            TrackedUser {
                user_id: uid,
                server_id: srv,
                username: uname,
                friendly_name: None,
                email: None,
                origin: "jellystat".to_string(),
                is_current_server_user: false,
                is_admin,
                is_active,
                merged_into: None,
                created_at,
                last_seen_at: last_seen,
                is_demo: false,
            },
        );
    }
}

fn ingest_jellystat_libraries(
    rows: &[Map<String, Value>],
    options: &ImportOptions,
    staged: &mut StagedIngest,
) {
    for row in rows {
        let Some(raw_id) = get_str(row, &["Id", "id", "LibraryId", "library_id", "JellyfinId"])
        else {
            continue;
        };
        let lib_id = normalize_uuid_str(&raw_id);
        let Some(name) = get_str(row, &["Name", "name"]) else {
            continue;
        };
        let srv = options
            .override_server_id
            .clone()
            .or_else(|| get_str(row, &["ServerId", "server_id"]))
            .unwrap_or_else(|| "jellystat_imported".to_string());
        let collection_type = get_str(row, &["CollectionType", "collection_type", "Type", "type"])
            .unwrap_or_else(|| "mixed".to_string());
        let item_count = get_i64(row, &["total_items", "TotalItems", "item_count"]).unwrap_or(0);
        let total_runtime_secs =
            get_i64(row, &["total_play_time", "TotalPlayTime", "runtime_secs"]).unwrap_or(0);

        staged.libraries.insert(
            lib_id.clone(),
            LibraryRecord {
                library_id: lib_id,
                server_id: srv,
                name,
                collection_type,
                item_count,
                total_runtime_secs,
                total_size_bytes: 0,
                is_demo: false,
            },
        );
    }
}

fn ingest_jellystat_items(
    rows: &[Map<String, Value>],
    options: &ImportOptions,
    staged: &mut StagedIngest,
) {
    for row in rows {
        // Prefer EpisodeId when present (in Jellystat's jf_library_episodes, EpisodeId is the foreign key used by jf_playback_activity)
        let Some(raw_id) = get_str(
            row,
            &["EpisodeId", "episode_id", "Id", "id", "ItemId", "item_id"],
        ) else {
            continue;
        };
        let item_id = normalize_uuid_str(&raw_id);
        let Some(title) = get_str(row, &["Name", "name", "EpisodeName", "Title", "title"]) else {
            continue;
        };
        let srv = options
            .override_server_id
            .clone()
            .or_else(|| get_str(row, &["ServerId", "server_id"]))
            .unwrap_or_else(|| "jellystat_imported".to_string());
        let parent_genres = get_str(row, &["SeriesId", "series_id"])
            .and_then(|id| staged.items.get(&normalize_uuid_str(&id)))
            .and_then(|item| item.genres.clone());
        let series_id_lookup = get_str(row, &["SeriesId", "series_id"])
            .map(|s| normalize_uuid_str(&s))
            .and_then(|sid| staged.items.get(&sid))
            .and_then(|parent_series| parent_series.library_id.clone());
        let library_id = get_str(row, &["ParentId", "parent_id", "LibraryId", "library_id"])
            .map(|s| normalize_uuid_str(&s))
            .or(series_id_lookup);
        let media_type = get_str(row, &["Type", "type", "MediaType", "media_type"])
            .map(|s| MediaType::from_loose(&s))
            .unwrap_or_else(|| {
                if row.contains_key("EpisodeId") || row.contains_key("SeriesName") {
                    MediaType::Episode
                } else {
                    MediaType::Movie
                }
            });
        let series_name = get_str(row, &["SeriesName", "series_name"]);
        let season_name = get_str(row, &["SeasonName", "season_name"]);
        let season_number =
            get_i64(row, &["ParentIndexNumber", "SeasonNumber", "season_number"]).map(|n| n as i32);
        let episode_number =
            get_i64(row, &["IndexNumber", "EpisodeNumber", "episode_number"]).map(|n| n as i32);
        let production_year =
            get_i64(row, &["ProductionYear", "production_year", "Year"]).map(|n| n as i32);
        let runtime_secs = get_i64(row, &["RunTimeTicks", "runtime_ticks"])
            .map(|t| if t > 10_000_000 { t / 10_000_000 } else { t })
            .or_else(|| get_i64(row, &["runtime_secs", "Duration"]));

        let w = get_i64(row, &["Width", "width"]);
        let h = get_i64(row, &["Height", "height"]);
        let resolution = (w.is_some() || h.is_some()).then(|| classify_resolution(w, h, false));

        staged.items.insert(
            item_id.clone(),
            MediaItemRecord {
                item_id,
                server_id: srv,
                library_id,
                title,
                media_type,
                series_name,
                season_name,
                season_number,
                episode_number,
                production_year,
                runtime_secs,
                container: get_str(row, &["Container", "container"]),
                video_codec: None,
                audio_codec: None,
                resolution,
                bitrate_kbps: None,
                genres: genres(row).or(parent_genres),
                is_demo: false,
            },
        );
    }
}

fn genres(row: &Map<String, Value>) -> Option<String> {
    ["genres", "genre", "GenreItems", "categories", "category"]
        .iter()
        .find_map(|key| get_val_ci(row, &[*key]).and_then(crate::preferences::tags))
}

fn ingest_jellystat_activities(
    rows: &[Map<String, Value>],
    source_tag: &str,
    options: &ImportOptions,
    staged: &mut StagedIngest,
) {
    for row in rows {
        let duration_secs = get_f64(
            row,
            &[
                "PlaybackDuration",
                "playback_duration",
                "row_played_duration",
                "PlayDuration",
                "play_duration",
                "playDuration",
                "Duration",
                "duration",
            ],
        )
        .unwrap_or(0.0)
        .round() as i64;

        if duration_secs <= 0 {
            continue;
        }

        let ts_raw = get_str(
            row,
            &[
                "ActivityDateInserted",
                "activity_date_inserted",
                "date_created",
                "DateCreated",
                "Timestamp",
                "timestamp",
                "StartedAt",
                "started_at",
            ],
        );
        let Some(anchor_dt) = ts_raw.as_deref().and_then(parse_dt_opt) else {
            if staged.warnings.len() < 10 {
                staged.warnings.push(
                    "Skipped Jellystat activity row with missing or unparseable timestamp"
                        .to_string(),
                );
            }
            continue;
        };

        let paused_secs = get_f64(row, &["PausedDuration", "paused_duration", "PauseDuration"])
            .unwrap_or(0.0)
            .round() as i64;

        // In Jellystat, ActivityDateInserted is recorded at session end/insert; compute started_at = ended_at - duration
        let ended_at = anchor_dt;
        let started_at = ended_at - Duration::seconds(duration_secs.max(1) + paused_secs.max(0));

        let raw_uid = get_str(row, &["UserId", "user_id", "userId"])
            .unwrap_or_else(|| "unknown_user".to_string());
        let uid = normalize_uuid_str(&raw_uid);

        let username = get_str(
            row,
            &["UserName", "user_name", "username", "userName", "Name"],
        )
        .filter(|s| !s.is_empty())
        .or_else(|| staged.users.get(&uid).map(|u| u.username.clone()))
        .unwrap_or_else(|| format!("User {}", &uid[..uid.len().min(8)]));

        let srv = options
            .override_server_id
            .clone()
            .or_else(|| get_str(row, &["ServerId", "server_id", "serverId"]))
            .unwrap_or_else(|| "jellystat_imported".to_string());

        let raw_item_id = get_str(
            row,
            &[
                "EpisodeId",
                "episode_id",
                "NowPlayingItemId",
                "now_playing_item_id",
                "item_id",
                "ItemId",
                "itemId",
            ],
        )
        .unwrap_or_else(|| "unknown_item".to_string());
        let item_id = normalize_uuid_str(&raw_item_id);

        let linked_item = staged.items.get(&item_id).or_else(|| {
            get_str(row, &["NowPlayingItemId", "item_id"])
                .map(|s| normalize_uuid_str(&s))
                .and_then(|k| staged.items.get(&k))
        });

        let mut series_name = get_str(row, &["SeriesName", "series_name", "seriesName"])
            .filter(|s| !s.is_empty())
            .or_else(|| linked_item.and_then(|i| i.series_name.clone()));

        let season_name = get_str(row, &["SeasonName", "season_name", "seasonName"])
            .or_else(|| linked_item.and_then(|i| i.season_name.clone()));

        let mut item_name = get_str(
            row,
            &[
                "episode_title",
                "EpisodeName",
                "NowPlayingItemName",
                "now_playing_item_name",
                "item_name",
                "ItemName",
                "itemName",
            ],
        )
        .or_else(|| linked_item.map(|i| i.title.clone()))
        .unwrap_or_else(|| "Untitled Media".to_string());

        let media_type = get_str(
            row,
            &[
                "item_type",
                "ItemType",
                "MediaType",
                "media_type",
                "playback_type",
            ],
        )
        .map(|s| MediaType::from_loose(&s))
        .or_else(|| linked_item.map(|i| i.media_type))
        .unwrap_or_else(|| {
            if series_name.is_some()
                || row
                    .get("EpisodeId")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            {
                MediaType::Episode
            } else {
                MediaType::Movie
            }
        });

        if series_name.is_none() && media_type == MediaType::Episode {
            let (inferred_series, clean_ep) = split_series_title(&item_name, media_type);
            if inferred_series.is_some() {
                series_name = inferred_series;
                item_name = clean_ep;
            }
        }

        let season_number = get_i64(row, &["ParentIndexNumber", "SeasonNumber", "season_number"])
            .map(|n| n as i32)
            .or_else(|| linked_item.and_then(|i| i.season_number));
        let episode_number = get_i64(row, &["IndexNumber", "EpisodeNumber", "episode_number"])
            .map(|n| n as i32)
            .or_else(|| linked_item.and_then(|i| i.episode_number));

        let play_method = get_str(
            row,
            &["PlayMethod", "play_method", "playMethod", "PlaybackMethod"],
        )
        .map(|s| PlayMethod::from_loose(&s))
        .unwrap_or(PlayMethod::DirectPlay);

        let client_name = get_str(row, &["Client", "client", "ClientName", "client_name"])
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Jellyfin Client".to_string());
        let device_name = get_str(row, &["DeviceName", "device_name", "deviceName", "Device"])
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Device".to_string());
        let ip_address = get_str(
            row,
            &[
                "RemoteEndPoint",
                "remote_end_point",
                "ip",
                "IpAddress",
                "ip_address",
            ],
        );

        // Extract nested MediaStreams / TranscodingInfo / PlayState if present in Jellystat v1 JSONB columns!
        let (ms_vcodec, ms_acodec, ms_res, ms_bitrate) = extract_jellystat_nested_streams(row);
        let (tc_vcodec, tc_acodec, tc_bitrate) = extract_jellystat_transcode_info(row);
        let runtime_secs = extract_jellystat_runtime_secs(row)
            .or_else(|| linked_item.and_then(|i| i.runtime_secs));

        let percent_complete = if let Some(rt) = runtime_secs
            && rt > 0
        {
            ((duration_secs as f64 / rt as f64) * 100.0).clamp(1.0, 100.0)
        } else if get_bool(row, &["played_to_completion", "PlayedToCompletion"]).unwrap_or(false) {
            100.0
        } else {
            90.0
        };
        let completed = get_bool(row, &["played_to_completion", "PlayedToCompletion"])
            .unwrap_or(percent_complete >= 85.0);

        let ext_id = get_str(row, &["Id", "id"]);
        let fingerprint = if let Some(eid) = ext_id {
            compute_fingerprint(
                "jellystat_id",
                &srv,
                &uid,
                &format!("{eid}:{item_id}"),
                started_at.timestamp(),
                duration_secs,
            )
        } else {
            compute_fingerprint(
                "jellystat",
                &srv,
                &uid,
                &item_id,
                started_at.timestamp(),
                duration_secs,
            )
        };

        let activity_genres = genres(row).or_else(|| linked_item.and_then(|i| i.genres.clone()));
        staged.sessions.push(NewPlaybackSession {
            fingerprint,
            server_id: srv,
            user_id: uid,
            username,
            item_id,
            library_id: linked_item.and_then(|i| i.library_id.clone()),
            media_type,
            item_name,
            series_name,
            season_name,
            season_number,
            episode_number,
            started_at,
            ended_at,
            duration_secs,
            paused_secs,
            runtime_secs,
            percent_complete,
            completed,
            play_method,
            client_name,
            device_name,
            platform: None,
            ip_address,
            video_codec: ms_vcodec.or_else(|| linked_item.and_then(|i| i.video_codec.clone())),
            audio_codec: ms_acodec.or_else(|| linked_item.and_then(|i| i.audio_codec.clone())),
            target_video_codec: tc_vcodec,
            target_audio_codec: tc_acodec,
            resolution: ms_res.or_else(|| linked_item.and_then(|i| i.resolution.clone())),
            container: get_str(
                row,
                &[
                    "OriginalContainer",
                    "original_container",
                    "Container",
                    "container",
                ],
            )
            .or_else(|| linked_item.and_then(|i| i.container.clone())),
            bitrate_kbps: tc_bitrate.or(ms_bitrate),
            source: source_tag.to_string(),
            is_demo: false,
        });
        if let Some(tags) = activity_genres
            && let Some(session) = staged.sessions.last()
            && session.item_id != "unknown_item"
        {
            let item = staged
                .items
                .entry(session.item_id.clone())
                .or_insert_with(|| MediaItemRecord::from_session(session));
            item.genres = Some(tags);
        }
    }
}

fn normalize_tautulli_row(
    row: &Map<String, Value>,
    known_users: &HashMap<String, TrackedUser>,
    server_id: &str,
    source_tag: &str,
    items: &mut HashMap<String, MediaItemRecord>,
) -> Option<NewPlaybackSession> {
    let started_dt = get_str(row, &["started", "date"])
        .and_then(|s| parse_dt_opt(&s))
        .or_else(|| {
            get_i64(row, &["started", "date"]).and_then(|ep| Utc.timestamp_opt(ep, 0).single())
        })?;

    let stopped_dt = get_str(row, &["stopped"])
        .and_then(|s| parse_dt_opt(&s))
        .or_else(|| {
            get_i64(row, &["stopped"])
                .filter(|ep| *ep > 0)
                .and_then(|ep| Utc.timestamp_opt(ep, 0).single())
        });

    let paused_secs = get_i64(row, &["paused_counter", "paused_duration"])
        .unwrap_or(0)
        .max(0);

    // Note: in Tautulli API JSON `play_duration` or `duration` can be watch seconds, while in `session_history_metadata` `duration` is media runtime in milliseconds!
    let explicit_play_secs = get_i64(row, &["play_duration"]);
    let raw_meta_duration = get_i64(row, &["duration"]);

    let (ended_at, duration_secs, runtime_secs) = if let Some(stop) = stopped_dt
        && stop > started_dt
    {
        let wall_secs = (stop - started_dt).num_seconds();
        let active_secs = explicit_play_secs.unwrap_or_else(|| (wall_secs - paused_secs).max(1));
        let rt_secs = raw_meta_duration.map(|d| {
            // Plex metadata duration is in milliseconds (e.g. 2_700_000 for 45m), unless small
            if d > 100_000 { d / 1000 } else { d }
        });
        (stop, active_secs, rt_secs)
    } else {
        let dur = explicit_play_secs
            .or_else(|| raw_meta_duration.map(|d| if d > 100_000 { d / 1000 } else { d }))
            .unwrap_or(0);
        if dur <= 0 {
            return None;
        }
        (started_dt + Duration::seconds(dur + paused_secs), dur, None)
    };

    if duration_secs <= 0 {
        return None;
    }

    let raw_uid = get_str(row, &["user_id"]).unwrap_or_default();
    let raw_user_handle = get_str(row, &["user", "username"]).unwrap_or_default();
    let friendly = get_str(row, &["friendly_name"]).unwrap_or_default();

    let uid = if !raw_uid.is_empty() {
        format!("tautulli:{raw_uid}")
    } else if !raw_user_handle.is_empty() {
        format!("tautulli:{}", raw_user_handle.to_ascii_lowercase())
    } else if !friendly.is_empty() {
        format!("tautulli:{}", friendly.to_ascii_lowercase())
    } else {
        "tautulli:unknown".to_string()
    };

    let username = known_users
        .get(&uid)
        .map(|u| u.display_name().to_string())
        .or_else(|| (!friendly.is_empty()).then_some(friendly))
        .or_else(|| (!raw_user_handle.is_empty()).then_some(raw_user_handle))
        .unwrap_or_else(|| "Plex User".to_string());

    let media_type = get_str(row, &["media_type"])
        .map(|s| MediaType::from_loose(&s))
        .unwrap_or(MediaType::Movie);

    let grandparent = get_str(row, &["grandparent_title"]).filter(|s| !s.is_empty());
    let parent = get_str(row, &["parent_title"]).filter(|s| !s.is_empty());
    let raw_title = get_str(row, &["title", "full_title"])
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Untitled Plex Media".to_string());

    let (series_name, item_name) = if media_type == MediaType::Episode {
        if grandparent.is_some() {
            (grandparent, raw_title)
        } else {
            split_series_title(&raw_title, media_type)
        }
    } else if media_type == MediaType::Audio {
        (grandparent, raw_title)
    } else {
        (None, raw_title)
    };

    let season_number = get_i64(row, &["parent_media_index"]).map(|n| n as i32);
    let episode_number = get_i64(row, &["media_index"]).map(|n| n as i32);
    let rating_key = get_str(row, &["rating_key"])
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            format!(
                "{}:{}",
                series_name.as_deref().unwrap_or(""),
                item_name.to_ascii_lowercase()
            )
        });
    let item_id = format!("plex:{rating_key}");
    let library_id = get_str(row, &["section_id"])
        .filter(|s| !s.is_empty())
        .map(|s| format!("tautulli-lib:{s}"));

    let play_method = get_str(row, &["transcode_decision", "video_decision"])
        .map(|s| PlayMethod::from_loose(&s))
        .unwrap_or(PlayMethod::DirectPlay);

    let platform = get_str(row, &["platform"]).filter(|s| !s.is_empty());
    let product = get_str(row, &["product"]).filter(|s| !s.is_empty());
    let player = get_str(row, &["player"]).filter(|s| !s.is_empty());

    let client_name = product
        .or_else(|| platform.clone())
        .unwrap_or_else(|| "Plex Client".to_string());
    let device_name = player
        .or_else(|| platform.clone())
        .unwrap_or_else(|| "Plex Player".to_string());

    let video_codec = get_str(row, &["video_codec"]).filter(|s| !s.is_empty());
    let audio_codec = get_str(row, &["audio_codec"]).filter(|s| !s.is_empty());
    let target_video_codec = get_str(row, &["transcode_video_codec"]).filter(|s| !s.is_empty());
    let target_audio_codec = get_str(row, &["transcode_audio_codec"]).filter(|s| !s.is_empty());
    let container = get_str(row, &["container", "transcode_container"]).filter(|s| !s.is_empty());
    let bitrate_kbps = get_i64(row, &["bitrate", "transcode_width"])
        .and_then(|_| get_i64(row, &["bitrate"]).filter(|b| *b > 0));

    let resolution = normalize_tautulli_resolution(row);

    let percent_complete = if let Some(pct) = get_f64(row, &["percent_complete"]) {
        pct.clamp(0.0, 100.0)
    } else if let (Some(vo_ms), Some(rt_s)) = (get_i64(row, &["view_offset"]), runtime_secs)
        && rt_s > 0
        && vo_ms > 0
    {
        (((vo_ms as f64 / 1000.0) / rt_s as f64) * 100.0).clamp(1.0, 100.0)
    } else if let Some(rt_s) = runtime_secs
        && rt_s > 0
    {
        ((duration_secs as f64 / rt_s as f64) * 100.0).clamp(1.0, 100.0)
    } else {
        95.0
    };
    let watched_status = get_f64(row, &["watched_status"]).unwrap_or(0.0);
    let completed = watched_status >= 0.85 || percent_complete >= 85.0;

    items
        .entry(item_id.clone())
        .and_modify(|item| {
            if item.genres.is_none() {
                item.genres = genres(row);
            }
        })
        .or_insert_with(|| MediaItemRecord {
            item_id: item_id.clone(),
            server_id: server_id.to_string(),
            library_id: library_id.clone(),
            title: item_name.clone(),
            media_type,
            series_name: series_name.clone(),
            season_name: parent.clone(),
            season_number,
            episode_number,
            production_year: get_i64(row, &["year"]).map(|y| y as i32),
            runtime_secs,
            container: container.clone(),
            video_codec: video_codec.clone(),
            audio_codec: audio_codec.clone(),
            resolution: resolution.clone(),
            bitrate_kbps,
            genres: genres(row),
            is_demo: false,
        });

    let row_pk = get_str(row, &["id", "row_id"]);
    let fp_item = if let Some(pk) = row_pk {
        format!("{pk}:{item_id}")
    } else {
        item_id.clone()
    };
    let fingerprint = compute_fingerprint(
        "tautulli",
        server_id,
        &uid,
        &fp_item,
        started_dt.timestamp(),
        duration_secs,
    );

    Some(NewPlaybackSession {
        fingerprint,
        server_id: server_id.to_string(),
        user_id: uid,
        username,
        item_id,
        library_id,
        media_type,
        item_name,
        series_name,
        season_name: parent,
        season_number,
        episode_number,
        started_at: started_dt,
        ended_at,
        duration_secs,
        paused_secs,
        runtime_secs,
        percent_complete,
        completed,
        play_method,
        client_name,
        device_name,
        platform,
        ip_address: get_str(row, &["ip_address"]).filter(|s| !s.is_empty()),
        video_codec,
        audio_codec,
        target_video_codec,
        target_audio_codec,
        resolution,
        container,
        bitrate_kbps,
        source: source_tag.to_string(),
        is_demo: false,
    })
}

// ============================================================================
// Helpers
// ============================================================================

fn normalize_tautulli_resolution(row: &Map<String, Value>) -> Option<String> {
    let dynamic_range = get_str(row, &["video_dynamic_range"]).unwrap_or_default();
    let is_hdr = dynamic_range.to_ascii_uppercase().contains("HDR")
        || dynamic_range.to_ascii_uppercase().contains("DOVI")
        || dynamic_range.to_ascii_uppercase().contains("DOLBY");

    if let Some(vr) = get_str(row, &["video_full_resolution", "video_resolution"])
        && !vr.is_empty()
    {
        let low = vr.to_ascii_lowercase();
        if low.contains("4k") || low.contains("2160") {
            return Some(if is_hdr { "4K HDR" } else { "4K" }.to_string());
        } else if low.contains("1440") {
            return Some("1440p".to_string());
        } else if low.contains("1080") {
            return Some("1080p".to_string());
        } else if low.contains("720") {
            return Some("720p".to_string());
        } else if low.contains("sd") || low.contains("480") || low.contains("576") {
            return Some("SD".to_string());
        }
    }
    let w = get_i64(row, &["width"]);
    let h = get_i64(row, &["height"]);
    if w.is_some() || h.is_some() {
        return Some(classify_resolution(w, h, is_hdr));
    }
    None
}

fn extract_jellystat_nested_streams(
    row: &Map<String, Value>,
) -> (Option<String>, Option<String>, Option<String>, Option<i64>) {
    let raw_ms = row.get("MediaStreams").or_else(|| row.get("media_streams"));
    let parsed: Option<Vec<Value>> = match raw_ms {
        Some(Value::Array(a)) => Some(a.clone()),
        Some(Value::String(s)) if s.trim_start().starts_with('[') => serde_json::from_str(s).ok(),
        _ => None,
    };

    let Some(streams) = parsed else {
        return (
            get_str(row, &["VideoCodec", "video_codec"]),
            get_str(row, &["AudioCodec", "audio_codec"]),
            get_str(row, &["Resolution", "resolution"]),
            get_i64(row, &["Bitrate", "bitrate"]),
        );
    };

    let mut vc = None;
    let mut ac = None;
    let mut w = None;
    let mut h = None;
    let mut hdr = false;
    let mut br = None;

    for item in streams {
        let Some(m) = item.as_object() else { continue };
        let stype = get_str(m, &["Type", "type"]).unwrap_or_default();
        if stype.eq_ignore_ascii_case("Video") && vc.is_none() {
            vc = get_str(m, &["Codec", "codec"]);
            w = get_i64(m, &["Width", "width"]);
            h = get_i64(m, &["Height", "height"]);
            br = get_i64(m, &["BitRate", "bit_rate", "Bitrate"])
                .map(|b| if b > 100_000 { b / 1000 } else { b });
            if let Some(vr) = get_str(m, &["VideoRange", "video_range"])
                && !vr.eq_ignore_ascii_case("SDR")
                && !vr.is_empty()
            {
                hdr = true;
            }
        } else if stype.eq_ignore_ascii_case("Audio") && ac.is_none() {
            ac = get_str(m, &["Codec", "codec"]);
        }
    }

    let res = (w.is_some() || h.is_some()).then(|| classify_resolution(w, h, hdr));
    (vc, ac, res, br)
}

fn extract_jellystat_transcode_info(
    row: &Map<String, Value>,
) -> (Option<String>, Option<String>, Option<i64>) {
    let raw_tc = row
        .get("TranscodingInfo")
        .or_else(|| row.get("transcoding_info"));
    let parsed: Option<Map<String, Value>> = match raw_tc {
        Some(Value::Object(m)) => Some(m.clone()),
        Some(Value::String(s)) if s.trim_start().starts_with('{') => serde_json::from_str(s).ok(),
        _ => None,
    };
    let Some(m) = parsed else {
        return (None, None, None);
    };
    let vc = get_str(&m, &["VideoCodec", "video_codec"]);
    let ac = get_str(&m, &["AudioCodec", "audio_codec"]);
    let br = get_i64(&m, &["Bitrate", "bitrate"]).map(|b| if b > 100_000 { b / 1000 } else { b });
    (vc, ac, br)
}

fn extract_jellystat_runtime_secs(row: &Map<String, Value>) -> Option<i64> {
    if let Some(ticks) = get_i64(row, &["RunTimeTicks", "runtime_ticks"])
        && ticks > 0
    {
        return Some(if ticks > 10_000_000 {
            ticks / 10_000_000
        } else {
            ticks
        });
    }
    get_i64(row, &["RuntimeSecs", "runtime_secs"])
}

fn looks_like_tautulli_maps(maps: &[Map<String, Value>]) -> bool {
    maps.iter().take(5).any(|m| {
        m.contains_key("transcode_decision")
            || m.contains_key("paused_counter")
            || m.contains_key("grandparent_title")
            || m.contains_key("rating_key")
    })
}

fn value_slice_to_maps(arr: &[Value]) -> Vec<Map<String, Value>> {
    arr.iter().filter_map(|v| v.as_object().cloned()).collect()
}

fn split_series_title(raw: &str, media_type: MediaType) -> (Option<String>, String) {
    if media_type == MediaType::Episode
        && let Some((left, right)) = raw.split_once(" - ")
    {
        return (Some(left.trim().to_string()), right.trim().to_string());
    }
    (None, raw.to_string())
}

fn split_delimited_line(line: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '"' {
            if in_quotes && chars.peek() == Some(&'"') {
                cur.push('"');
                chars.next();
            } else {
                in_quotes = !in_quotes;
            }
        } else if c == delim && !in_quotes {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

fn non_empty(s: &str, fallback: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        fallback.to_string()
    } else {
        t.to_string()
    }
}

fn compute_fingerprint(
    prefix: &str,
    server_id: &str,
    user_id: &str,
    item_id: &str,
    started_epoch: i64,
    duration_secs: i64,
) -> String {
    let mut hasher = Sha256::new();
    // Bucket start timestamp to 5-second granularity for deterministic dedup across re-exports
    let bucket = started_epoch / 5;
    hasher.update(format!(
        "{prefix}:{server_id}:{user_id}:{item_id}:{bucket}:{duration_secs}"
    ));
    format!("{prefix}:{}", hex::encode(&hasher.finalize()[..16]))
}

fn get_val_ci<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for k in keys {
        if let Some(v) = map.get(*k)
            && !v.is_null()
        {
            return Some(v);
        }
    }
    for k in keys {
        if let Some((_, v)) = map.iter().find(|(mk, _)| mk.eq_ignore_ascii_case(k))
            && !v.is_null()
        {
            return Some(v);
        }
    }
    None
}

fn get_str(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    let v = get_val_ci(map, keys)?;
    match v {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty() && !t.eq_ignore_ascii_case("null")).then(|| t.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn get_i64(map: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    let v = get_val_ci(map, keys)?;
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.round() as i64)),
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| s.trim().parse::<f64>().ok().map(|f| f.round() as i64)),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

fn get_f64(map: &Map<String, Value>, keys: &[&str]) -> Option<f64> {
    let v = get_val_ci(map, keys)?;
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn get_bool(map: &Map<String, Value>, keys: &[&str]) -> Option<bool> {
    let v = get_val_ci(map, keys)?;
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_i64().map(|i| i != 0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "t" => Some(true),
            "false" | "0" | "no" | "f" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Parses PostgreSQL `pg_dump` `.sql` backups of Jellystat (`COPY public.jf_* (...) FROM stdin; ... \.`)
fn parse_postgres_pgdump(text: &str, options: &ImportOptions) -> Result<StagedIngest> {
    let mut staged = StagedIngest {
        detected_format: "Jellystat PostgreSQL Dump (.sql)".to_string(),
        ..Default::default()
    };

    let mut user_rows = Vec::new();
    let mut lib_rows = Vec::new();
    let mut item_rows = Vec::new();
    let mut activity_rows = Vec::new();

    let mut current_table: Option<String> = None;
    let mut current_cols: Vec<String> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(ref tbl) = current_table {
            if line == "\\." {
                current_table = None;
                current_cols.clear();
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            let mut obj = Map::with_capacity(current_cols.len());
            for (i, col) in current_cols.iter().enumerate() {
                let Some(&raw_val) = fields.get(i) else {
                    continue;
                };
                if raw_val == "\\N" {
                    obj.insert(col.clone(), Value::Null);
                } else {
                    let unescaped = unescape_pg_copy_field(raw_val);
                    let t = unescaped.trim();
                    if ((t.starts_with('{') && t.ends_with('}'))
                        || (t.starts_with('[') && t.ends_with(']')))
                        && let Ok(jv) = serde_json::from_str::<Value>(t)
                    {
                        obj.insert(col.clone(), jv);
                    } else {
                        obj.insert(col.clone(), Value::String(unescaped));
                    }
                }
            }
            let low = tbl.as_str();
            if low == "jf_users" {
                user_rows.push(obj);
            } else if low == "jf_libraries" {
                lib_rows.push(obj);
            } else if low == "jf_library_items" || low == "jf_library_episodes" {
                item_rows.push(obj);
            } else if low == "jf_playback_activity" || low == "jf_playback_reporting_plugin_data" {
                activity_rows.push(obj);
            }
        } else {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("COPY ")
                && rest.ends_with("FROM stdin;")
                && let Some((tbl_part, after_paren)) = rest.split_once('(')
                && let Some((cols_part, _)) = after_paren.rsplit_once(')')
            {
                let tbl_clean = tbl_part
                    .trim()
                    .trim_start_matches("public.")
                    .trim_matches('"')
                    .to_ascii_lowercase();
                current_cols = cols_part
                    .split(',')
                    .map(|c| c.trim().trim_matches('"').to_string())
                    .collect();
                current_table = Some(tbl_clean);
            }
        }
    }

    ingest_jellystat_users(&user_rows, options, &mut staged);
    ingest_jellystat_libraries(&lib_rows, options, &mut staged);
    ingest_jellystat_items(&item_rows, options, &mut staged);
    ingest_jellystat_activities(&activity_rows, "jellystat_pgdump", options, &mut staged);

    if staged.users.is_empty() && staged.libraries.is_empty() && staged.sessions.is_empty() {
        bail!("No Jellystat tables or rows found in PostgreSQL .sql dump");
    }
    Ok(staged)
}

fn unescape_pg_copy_field(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[allow(dead_code)]
fn _keep_dt(_: DateTime<Utc>) {}
