//! Rebuilds plays from Plex's own library database (`com.plexapp.plugins.library.db`).
//!
//! Plex records when each title was finished, plus daily watch-time totals per account. It does
//! not record when a play started, so starts are estimated: each play gets its title's length, and
//! a day's plays are scaled down together when they exceed the time Plex counted for that day.
//! Only long stretches without recorded sessions are filled, so real history always wins.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::Result;
use chrono::{TimeZone, Utc};
use rusqlite::Connection;
use sha2::{Digest, Sha256};

use super::{ImportOptions, StagedIngest, compute_fingerprint, table_columns};
use crate::db::Database;
use crate::models::{MediaItemRecord, MediaType, NewPlaybackSession, PlayMethod, TrackedUser};

pub(super) const SOURCE: &str = "plex_history";
/// Shown as the client so rebuilt plays can be found by searching History for "estimated".
const CLIENT: &str = "Plex watch history (estimated)";
/// A stretch this long without recorded sessions counts as missing history.
const MIN_GAP_SECS: i64 = 30 * 86_400;
/// Three or more titles finished within a minute of each other were marked as watched, not played.
const BULK_WINDOW_SECS: i64 = 60;
const BULK_COUNT: usize = 3;
const REPEAT_SECS: i64 = 1_800;
const MIN_PLAY_SECS: f64 = 60.0;
const DEFAULT_EPISODE_SECS: f64 = 1_500.0;
const DEFAULT_MOVIE_SECS: f64 = 6_300.0;
/// Daily totals start at the server's local midnight; 25 hours covers daylight-saving changes.
const MAX_DAY_SECS: i64 = 25 * 3_600;
const MOVIE: i64 = 1;

struct View {
    id: i64,
    account: i64,
    guid: String,
    kind: i64,
    show: String,
    season: Option<i32>,
    episode: Option<i32>,
    title: String,
    at: i64,
    device: i64,
}

/// (account, metadata type, day start) -> (seconds watched, plays)
type DayTotals = HashMap<(i64, i64, i64), (f64, usize)>;

#[derive(Default)]
struct Dropped {
    bulk: usize,
    repeats: usize,
    unsupported: usize,
}

struct Play {
    view: usize,
    start: f64,
}

struct Recorded {
    start: i64,
    end: i64,
    title: String,
}

#[derive(Default)]
struct Known {
    /// Sessions from real recorders, per original account.
    sessions: HashMap<String, Vec<Recorded>>,
    /// End times of plays rebuilt by an earlier import, per original account.
    rebuilt: HashMap<String, BTreeSet<i64>>,
    /// Tautulli account id -> (username, is_admin)
    users: HashMap<String, (String, bool)>,
    items: HashMap<String, MediaItemRecord>,
    show_secs: HashMap<String, f64>,
    movie_secs: HashMap<String, f64>,
}

pub(super) fn parse(
    conn: &Connection,
    db: &Database,
    options: &ImportOptions,
) -> Result<StagedIngest> {
    let server_id = options
        .override_server_id
        .clone()
        .unwrap_or_else(|| "plex_tautulli".to_string());
    let mut staged = StagedIngest {
        detected_format: "Plex Library Database (estimated plays)".to_string(),
        ..Default::default()
    };

    let views = read_views(conn)?;
    let totals = read_day_totals(conn)?;
    let known = read_known(db)?;
    let accounts: HashMap<i64, String> = read_pairs(conn, "SELECT id, name FROM accounts")?
        .into_iter()
        .collect();
    let devices: HashMap<i64, (String, Option<String>)> = {
        let mut stmt = conn.prepare("SELECT id, name, platform FROM devices")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                (
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(2)?.filter(|p| !p.is_empty()),
                ),
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    // Plex rating key, length in seconds, and library section by GUID.
    let mut catalog: HashMap<String, (i64, Option<f64>, Option<i64>)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT guid, id, duration, library_section_id FROM metadata_items
             WHERE metadata_type IN (1, 4) AND guid IS NOT NULL ORDER BY id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let secs = r
                .get::<_, Option<i64>>(2)?
                .filter(|ms| *ms > 0)
                .map(|ms| ms as f64 / 1_000.0);
            let entry = (r.get(1)?, secs, r.get(3)?);
            catalog
                .entry(r.get(0)?)
                .and_modify(|old| {
                    if old.1.is_none() && secs.is_some() {
                        *old = entry;
                    }
                })
                .or_insert(entry);
        }
    }

    // Titles deleted from Plex have no length, so fall back to other episodes of the same show.
    let mut show_lengths: HashMap<&str, Vec<f64>> = HashMap::new();
    for v in views.iter().filter(|v| v.kind != MOVIE) {
        if let Some(secs) = catalog.get(&v.guid).and_then(|c| c.1) {
            show_lengths.entry(&v.show).or_default().push(secs);
        }
    }
    let show_lengths: HashMap<&str, f64> = show_lengths
        .into_iter()
        .map(|(show, secs)| (show, median(secs)))
        .collect();

    let item_ids: Vec<String> = views
        .iter()
        .map(|v| item_id(v, catalog.get(&v.guid).map(|c| c.0), &known.items))
        .collect();
    // (seconds, whether the length is known rather than a generic default)
    let lengths: Vec<(f64, bool)> = views
        .iter()
        .zip(&item_ids)
        .map(|(v, item)| {
            let stored = known
                .items
                .get(item)
                .and_then(|i| i.runtime_secs)
                .filter(|secs| *secs >= 60)
                .map(|secs| secs as f64);
            let exact = stored.or_else(|| catalog.get(&v.guid).and_then(|c| c.1));
            let related = || {
                if v.kind == MOVIE {
                    known.movie_secs.get(&v.title).copied()
                } else {
                    known
                        .show_secs
                        .get(&v.show)
                        .or_else(|| show_lengths.get(v.show.as_str()))
                        .copied()
                }
            };
            match exact.or_else(related) {
                Some(secs) => (secs, true),
                None if v.kind == MOVIE => (DEFAULT_MOVIE_SECS, false),
                None => (DEFAULT_EPISODE_SECS, false),
            }
        })
        .collect();

    let seconds: Vec<f64> = lengths.iter().map(|l| l.0).collect();
    let (plays, dropped) = rebuild_plays(&views, &seconds, &totals);

    let owner = owner_id(&accounts, &known.users);
    let mut span: HashMap<i64, (i64, i64)> = HashMap::new();
    for v in &views {
        let s = span.entry(v.account).or_insert((v.at, v.at));
        s.0 = s.0.min(v.at);
        s.1 = s.1.max(v.at);
    }

    let (mut already_rebuilt, mut covered) = (0usize, 0usize);
    let empty = Vec::new();
    for play in plays {
        let v = &views[play.view];
        let uid = if v.account == 1 {
            owner.clone()
        } else {
            format!("tautulli:{}", v.account)
        };
        if known
            .rebuilt
            .get(&uid)
            .is_some_and(|ends| ends.range(v.at - 2..=v.at + 2).next().is_some())
        {
            already_rebuilt += 1;
            continue;
        }
        let recorded = known.sessions.get(&uid).unwrap_or(&empty);
        let Some(earliest) = missing_since(recorded, v, span[&v.account]) else {
            covered += 1;
            continue;
        };
        let start = (play.start.round() as i64).max(earliest);
        let duration = v.at - start;
        if (duration as f64) < MIN_PLAY_SECS {
            continue;
        }

        let username = known
            .users
            .get(&uid)
            .map(|u| u.0.clone())
            .or_else(|| accounts.get(&v.account).cloned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("Plex user {}", v.account));
        let (started_at, ended_at) = (
            Utc.timestamp_opt(start, 0).single(),
            Utc.timestamp_opt(v.at, 0).single(),
        );
        let (Some(started_at), Some(ended_at)) = (started_at, ended_at) else {
            continue;
        };
        staged
            .users
            .entry(uid.clone())
            .and_modify(|u| u.last_seen_at = u.last_seen_at.max(Some(ended_at)))
            .or_insert_with(|| TrackedUser {
                user_id: uid.clone(),
                server_id: server_id.clone(),
                username: username.clone(),
                friendly_name: None,
                email: None,
                origin: "tautulli_plex".to_string(),
                is_current_server_user: false,
                is_admin: false,
                is_active: true,
                merged_into: None,
                created_at: started_at,
                last_seen_at: Some(ended_at),
                is_demo: false,
            });

        let item = &item_ids[play.view];
        let (length, length_known) = lengths[play.view];
        let runtime_secs = length_known.then_some(length.round() as i64);
        let is_movie = v.kind == MOVIE;
        let stored = known.items.get(item);
        let media_type = if is_movie {
            MediaType::Movie
        } else {
            MediaType::Episode
        };
        let series_name = (!is_movie && !v.show.is_empty()).then(|| v.show.clone());
        let season_name = v
            .season
            .filter(|n| !is_movie && *n > 0)
            .map(|n| format!("Season {n}"));
        let (device_name, platform) = devices.get(&v.device).cloned().unwrap_or_default();
        let session = NewPlaybackSession {
            fingerprint: compute_fingerprint(
                SOURCE,
                &server_id,
                &uid,
                &format!("view-{}", v.id),
                v.at,
                0,
            ),
            server_id: server_id.clone(),
            user_id: uid,
            username,
            item_id: item.clone(),
            library_id: stored.and_then(|i| i.library_id.clone()).or_else(|| {
                catalog
                    .get(&v.guid)
                    .and_then(|c| c.2)
                    .map(|section| format!("tautulli-lib:{section}"))
            }),
            media_type,
            item_name: stored.map_or_else(|| v.title.clone(), |i| i.title.clone()),
            series_name,
            season_name: stored.and_then(|i| i.season_name.clone()).or(season_name),
            season_number: v.season.filter(|_| !is_movie),
            episode_number: v.episode.filter(|_| !is_movie),
            started_at,
            ended_at,
            duration_secs: duration,
            paused_secs: 0,
            runtime_secs,
            percent_complete: 100.0,
            completed: true,
            play_method: PlayMethod::DirectPlay,
            client_name: CLIENT.to_string(),
            device_name: if device_name.is_empty() {
                "Plex Player".to_string()
            } else {
                device_name
            },
            platform,
            ip_address: None,
            video_codec: None,
            audio_codec: None,
            target_video_codec: None,
            target_audio_codec: None,
            resolution: None,
            container: None,
            bitrate_kbps: None,
            source: SOURCE.to_string(),
            is_demo: false,
        };
        // Titles Octistat already knows keep their stored details.
        if stored.is_none() {
            staged
                .items
                .entry(item.clone())
                .or_insert_with(|| MediaItemRecord::from_session(&session));
        }
        staged.sessions.push(session);
    }

    staged.warnings.push(
        "Plex does not store start times or play methods. Start times are estimated from title lengths and Plex's daily watch totals, and every play is listed as Direct Play."
            .to_string(),
    );
    for (count, reason) in [
        (
            covered,
            "fall in periods that already have recorded sessions",
        ),
        (
            already_rebuilt,
            "were already added by an earlier Plex history import",
        ),
        (dropped.bulk, "look like titles marked as watched in bulk"),
        (dropped.repeats, "repeat the same title within 30 minutes"),
        (
            dropped.unsupported,
            "have no matching watch time in Plex's daily totals",
        ),
    ] {
        if count > 0 {
            staged.warnings.push(format!(
                "Skipped {count} Plex history entries that {reason}."
            ));
        }
    }
    Ok(staged)
}

fn read_views(conn: &Connection) -> Result<Vec<View>> {
    let device = if table_columns(conn, "metadata_item_views")?
        .iter()
        .any(|c| c == "device_id")
    {
        "device_id"
    } else {
        "NULL"
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT id, account_id, guid, metadata_type, grandparent_title, parent_index, \"index\",
                title, {}, {device}
         FROM metadata_item_views WHERE metadata_type IN (1, 4)",
        epoch_sql("viewed_at")
    ))?;
    let number = |n: Option<i64>| n.filter(|n| *n >= 0).and_then(|n| i32::try_from(n).ok());
    let rows = stmt.query_map([], |r| {
        Ok(View {
            id: r.get(0)?,
            account: r.get::<_, Option<i64>>(1)?.unwrap_or_default(),
            guid: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            kind: r.get(3)?,
            show: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            season: number(r.get(5)?),
            episode: number(r.get(6)?),
            title: r
                .get::<_, Option<String>>(7)?
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "Untitled Plex Media".to_string()),
            at: r.get::<_, Option<i64>>(8)?.unwrap_or_default(),
            device: r.get::<_, Option<i64>>(9)?.unwrap_or_default(),
        })
    })?;
    let mut views = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    // Plex launched in 2008; earlier dates come from clients with a broken clock.
    views.retain(|v| v.account > 0 && v.at > 1_199_145_600);
    views.sort_by_key(|v| (v.account, v.at, v.id));
    Ok(views)
}

fn read_day_totals(conn: &Connection) -> Result<DayTotals> {
    let mut stmt = conn.prepare(&format!(
        "SELECT account_id, metadata_type, {}, SUM(duration), SUM(count)
         FROM statistics_media WHERE timespan = 3 AND metadata_type IN (1, 4)
         GROUP BY 1, 2, 3",
        epoch_sql("at")
    ))?;
    let mut rows = stmt.query([])?;
    let mut totals = DayTotals::new();
    while let Some(r) = rows.next()? {
        if let (Some(account), Some(day)) =
            (r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(2)?)
        {
            totals.insert(
                (account, r.get(1)?, day),
                (
                    r.get::<_, Option<i64>>(3)?.unwrap_or_default().max(0) as f64,
                    r.get::<_, Option<i64>>(4)?.unwrap_or_default().max(0) as usize,
                ),
            );
        }
    }
    Ok(totals)
}

/// Older Plex versions store dates as text, newer ones as Unix seconds.
fn epoch_sql(column: &str) -> String {
    format!(
        "CASE typeof({column}) WHEN 'text' THEN CAST(strftime('%s', {column}) AS INTEGER) ELSE {column} END"
    )
}

fn read_pairs(conn: &Connection, sql: &str) -> Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get::<_, Option<String>>(1)?.unwrap_or_default(),
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn read_known(db: &Database) -> Result<Known> {
    db.with_conn(|conn| {
        let mut known = Known::default();
        let mut shows: HashMap<String, Vec<f64>> = HashMap::new();
        let mut movies: HashMap<String, Vec<f64>> = HashMap::new();
        let mut stmt = conn.prepare(
            "SELECT raw_user_id, started_epoch, ended_epoch, item_name, series_name,
                    runtime_secs, client_name
             FROM playback_sessions WHERE is_demo = 0 ORDER BY started_epoch",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let (user, start, end): (String, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
            if r.get::<_, String>(6)? == CLIENT {
                known.rebuilt.entry(user).or_default().insert(end);
                continue;
            }
            let title: String = r.get(3)?;
            if let Some(secs) = r
                .get::<_, Option<i64>>(5)?
                .filter(|s| (120..=20_000).contains(s))
            {
                match r.get::<_, Option<String>>(4)? {
                    Some(show) => shows.entry(show).or_default().push(secs as f64),
                    None => movies.entry(title.clone()).or_default().push(secs as f64),
                }
            }
            if user.starts_with("tautulli:") {
                known
                    .sessions
                    .entry(user)
                    .or_default()
                    .push(Recorded { start, end, title });
            }
        }
        known.show_secs = shows.into_iter().map(|(k, v)| (k, median(v))).collect();
        known.movie_secs = movies.into_iter().map(|(k, v)| (k, median(v))).collect();

        let mut stmt = conn.prepare(
            "SELECT user_id, username, is_admin FROM users WHERE user_id LIKE 'tautulli:%'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get(0)?, (r.get(1)?, r.get::<_, i64>(2)? != 0)))
        })?;
        known.users = rows.collect::<rusqlite::Result<_>>()?;

        let mut stmt = conn.prepare(
            "SELECT item_id, server_id, library_id, title, media_type, series_name, season_name,
                    season_number, episode_number, runtime_secs
             FROM media_items WHERE item_id LIKE 'plex:%'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(MediaItemRecord {
                item_id: r.get(0)?,
                server_id: r.get(1)?,
                library_id: r.get(2)?,
                title: r.get(3)?,
                media_type: MediaType::from_loose(&r.get::<_, String>(4)?),
                series_name: r.get(5)?,
                season_name: r.get(6)?,
                season_number: r.get(7)?,
                episode_number: r.get(8)?,
                production_year: None,
                runtime_secs: r.get(9)?,
                container: None,
                video_codec: None,
                audio_codec: None,
                resolution: None,
                bitrate_kbps: None,
                genres: None,
                is_demo: false,
            })
        })?;
        for item in rows {
            let item = item?;
            known.items.insert(item.item_id.clone(), item);
        }
        Ok(known)
    })
}

/// Plex numbers the server owner 1 locally, while Tautulli uses the plex.tv account id.
fn owner_id(accounts: &HashMap<i64, String>, users: &HashMap<String, (String, bool)>) -> String {
    let only = |mut ids: Vec<&String>| (ids.len() == 1).then(|| ids.remove(0).clone());
    let name = accounts.get(&1).map(String::as_str).unwrap_or_default();
    only(
        users
            .iter()
            .filter(|(_, u)| !name.is_empty() && u.0.eq_ignore_ascii_case(name))
            .map(|(id, _)| id)
            .collect(),
    )
    .or_else(|| {
        only(
            users
                .iter()
                .filter(|(_, u)| u.1)
                .map(|(id, _)| id)
                .collect(),
        )
    })
    .unwrap_or_else(|| "tautulli:1".to_string())
}

/// Reuses Plex's rating key, which Tautulli sessions share, unless that key now names another title.
fn item_id(v: &View, rating_key: Option<i64>, items: &HashMap<String, MediaItemRecord>) -> String {
    if let Some(key) = rating_key {
        let id = format!("plex:{key}");
        let same = items.get(&id).is_none_or(|i| {
            if v.kind == MOVIE {
                i.series_name.is_none()
            } else {
                i.series_name.as_deref() == Some(v.show.as_str()) && i.episode_number == v.episode
            }
        });
        if same {
            return id;
        }
    }
    let name = format!(
        "{}|{}|{:?}|{:?}|{}",
        v.guid, v.show, v.season, v.episode, v.title
    );
    format!(
        "plex:hist-{}",
        &hex::encode(Sha256::digest(name.as_bytes()))[..16]
    )
}

/// Returns the earliest allowed start when this view falls in a long stretch without sessions.
fn missing_since(recorded: &[Recorded], v: &View, (first, last): (i64, i64)) -> Option<i64> {
    let next = recorded.partition_point(|s| s.start <= v.at);
    let previous_end = recorded[..next].iter().map(|s| s.end).max();
    let next_start = recorded.get(next).map(|s| s.start);
    let gap = match (previous_end, next_start) {
        (None, None) => i64::MAX,
        (Some(end), Some(start)) => start - end,
        (Some(end), None) => last - end,
        (None, Some(start)) => start - first,
    };
    // The same play can be finished shortly before or after the recorder's own timestamps.
    let already_recorded = recorded
        .iter()
        .any(|s| s.title == v.title && s.start - 600 <= v.at && v.at <= s.end + 3_600);
    (gap >= MIN_GAP_SECS && !already_recorded).then_some(previous_end.unwrap_or(0))
}

/// Fits finished titles to Plex's daily totals. `views` must be sorted by account, then time.
fn rebuild_plays(views: &[View], lengths: &[f64], totals: &DayTotals) -> (Vec<Play>, Dropped) {
    let mut dropped = Dropped::default();
    let days: BTreeSet<i64> = totals.keys().map(|k| k.2).collect();
    let day_of = |t: i64| {
        days.range(..=t)
            .next_back()
            .copied()
            .filter(|d| t - d < MAX_DAY_SECS)
    };
    let day_before = |day: i64| {
        days.range(..day)
            .next_back()
            .copied()
            .filter(|d| day - d <= MAX_DAY_SECS)
    };

    let mut groups: HashMap<(i64, i64, i64), Vec<usize>> = HashMap::new();
    let mut last_seen: HashMap<(i64, &str), i64> = HashMap::new();
    for (i, v) in views.iter().enumerate() {
        let near = |w: &&View| w.account == v.account && (w.at - v.at).abs() <= BULK_WINDOW_SECS;
        let together = 1
            + views[..i].iter().rev().take_while(near).count()
            + views[i + 1..].iter().take_while(near).count();
        if together >= BULK_COUNT {
            dropped.bulk += 1;
            continue;
        }
        if last_seen
            .get(&(v.account, v.guid.as_str()))
            .is_some_and(|t| v.at - t < REPEAT_SECS)
        {
            dropped.repeats += 1;
            continue;
        }
        last_seen.insert((v.account, &v.guid), v.at);
        match day_of(v.at) {
            Some(day) => groups.entry((v.account, v.kind, day)).or_default().push(i),
            None => dropped.unsupported += 1,
        }
    }

    let mut left: HashMap<(i64, i64, i64), f64> =
        totals.iter().map(|(k, (secs, _))| (*k, *secs)).collect();
    let mut order: Vec<_> = groups.into_iter().collect();
    order.sort_by_key(|((account, kind, day), _)| (*account, *day, *kind));
    let mut fitted: Vec<(usize, f64)> = Vec::new();
    for ((account, kind, day), mut group) in order {
        let today = (account, kind, day);
        // A play that crossed midnight may be counted toward the previous day.
        let crossed = group
            .iter()
            .any(|&i| (views[i].at as f64 - lengths[i]) < day as f64);
        let before = day_before(day)
            .filter(|_| crossed)
            .map(|d| (account, kind, d));
        let secs = left.get(&today).copied().unwrap_or(0.0);
        let secs_before = before.and_then(|k| left.get(&k).copied()).unwrap_or(0.0);
        if secs + secs_before <= 0.0 {
            dropped.unsupported += group.len();
            continue;
        }
        let count = |k| totals.get(&k).map_or(0, |t| t.1);
        let most = (count(today) + before.filter(|_| secs_before > 0.0).map_or(0, count)).max(1);
        if group.len() > most {
            // More finished titles than plays: drop the most tightly packed, likely manual marks.
            let spacing = |i: usize| {
                group
                    .iter()
                    .filter(|&&j| j != i)
                    .map(|&j| (views[i].at - views[j].at).abs())
                    .min()
                    .unwrap_or(i64::MAX)
            };
            let mut ranked: Vec<(i64, usize)> = group.iter().map(|&i| (spacing(i), i)).collect();
            ranked.sort_by_key(|&(space, i)| (std::cmp::Reverse(space), i));
            dropped.unsupported += group.len() - most;
            group = ranked.into_iter().take(most).map(|(_, i)| i).collect();
        }
        let wanted: f64 = group.iter().map(|&i| lengths[i]).sum();
        let scale = ((secs + secs_before) / wanted).min(1.0);
        let used = wanted * scale;
        left.insert(today, (secs - used).max(0.0));
        if let Some(k) = before.filter(|_| used > secs) {
            left.insert(k, (secs_before - (used - secs)).max(0.0));
        }
        fitted.extend(group.into_iter().map(|i| (i, lengths[i] * scale)));
    }

    // Views are sorted by account and time, so index order is playback order.
    fitted.sort_by_key(|(i, _)| *i);
    let mut plays: Vec<Play> = Vec::new();
    for (i, secs) in fitted {
        let end = views[i].at as f64;
        let previous_end = plays
            .last()
            .filter(|p| views[p.view].account == views[i].account)
            .map_or(f64::MIN, |p| views[p.view].at as f64);
        let start = (end - secs).max(previous_end);
        if end - start < MIN_PLAY_SECS {
            dropped.unsupported += 1;
            continue;
        }
        plays.push(Play { view: i, start });
    }
    (plays, dropped)
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    }
}

/// True for Plex's library database, which has both the history and the daily totals.
pub(super) fn is_plex_library(tables: &[String]) -> bool {
    let names: HashSet<&str> = tables.iter().map(String::as_str).collect();
    ["metadata_item_views", "statistics_media", "metadata_items"]
        .iter()
        .all(|t| names.contains(t))
}
