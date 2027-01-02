use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use rusqlite::{OptionalExtension, params};

use crate::db::identity::map_tracked_user;
use crate::db::ip_history::{concurrent_streams, ip_history};
use crate::db::{Database, parse_dt_opt};
use crate::models::{
    BingeChain, BreakdownBucket, ConcurrencyPoint, DailyMediaStack, EndpointAuditRow,
    EpisodeRetentionRow, LibraryAnalyticsRow, LibraryRecord, MediaTitleDossier, MediaType,
    NetworkAndTranscodeAnalytics, OverviewAnalytics, PlayMethod, PlaybackSession, TimeRange,
    TimelineSegment, TopTitleStat, TranscodeCulpritRow, UserDetailAnalytics, UserDirectoryRow,
    UserGenreMix, UserSwimlaneDay,
};

#[derive(Debug, Clone, Default)]
pub struct HistoryFilter {
    /// Access restriction for signed-in viewers. Unlike `user_id`, no value means "all users".
    pub only_user_id: Option<String>,
    pub user_id: Option<String>,
    pub media_type: Option<String>,
    pub play_method: Option<String>,
    pub source: Option<String>,
    pub search: Option<String>,
    pub range: Option<TimeRange>,
    pub date: Option<NaiveDate>,
    pub month: Option<NaiveDate>,
    pub limit: usize,
    pub offset: usize,
}

const PALETTE: &[&str] = &[
    "#22d3ee", "#a78bfa", "#38bdf8", "#10b981", "#f59e0b", "#f43f5e", "#818cf8", "#fb7185",
    "#34d399", "#fbbf24",
];

impl Database {
    /// Determines the effective reference timestamp for relative windows (`7d`, `30d`, `90d`, `365d`).
    /// If live data exists near `Utc::now()`, uses `Utc::now()`. If the database holds an imported
    /// historical archive (e.g., from Tautulli or Jellystat), anchors relative windows to the latest
    /// recorded session so charts immediately display the active window of that dataset.
    /// It carries the chosen time zone, which decides where days begin.
    pub fn anchor_now(&self) -> Result<DateTime<Tz>> {
        let zone = self.time_zone();
        let now = Utc::now().with_timezone(&zone);
        let max_epoch: Option<i64> = self.with_conn(|conn| {
            Ok(conn
                .query_row("SELECT MAX(ended_epoch) FROM playback_sessions", [], |r| {
                    r.get(0)
                })
                .optional()?
                .flatten())
        })?;

        if let Some(epoch) = max_epoch
            && let Some(latest) = zone.timestamp_opt(epoch, 0).single()
            && (now - latest) > Duration::hours(36)
        {
            return Ok(latest);
        }
        Ok(now)
    }

    pub fn overview_analytics(&self, range: TimeRange) -> Result<OverviewAnalytics> {
        let anchor = self.anchor_now()?;
        let (start_epoch, prev_start_epoch) = compute_window_epochs(anchor, range);

        let sessions = self.load_sessions_since(start_epoch, None)?;
        let prev_stats = if let Some(prev_start) = prev_start_epoch {
            Some(self.quick_window_totals(prev_start, start_epoch, None)?)
        } else {
            None
        };

        let total_plays = sessions.len() as i64;
        let total_watch_secs: i64 = sessions.iter().map(|s| s.duration_secs).sum();
        let active_user_set: BTreeSet<&str> = sessions.iter().map(|s| s.user_id.as_str()).collect();
        let active_users = active_user_set.len() as i64;

        let (plays_delta_pct, watch_delta_pct, users_delta_pct) =
            if let Some((p_plays, p_secs, p_users)) = prev_stats {
                (
                    pct_delta(total_plays as f64, p_plays as f64),
                    pct_delta(total_watch_secs as f64, p_secs as f64),
                    pct_delta(active_users as f64, p_users as f64),
                )
            } else {
                (None, None, None)
            };

        let direct_count = sessions
            .iter()
            .filter(|s| s.play_method == PlayMethod::DirectPlay)
            .count() as i64;
        let transcode_count = sessions
            .iter()
            .filter(|s| s.play_method == PlayMethod::Transcode)
            .count() as i64;
        let direct_play_pct = if total_plays > 0 {
            (direct_count as f64 / total_plays as f64) * 100.0
        } else {
            100.0
        };

        let avg_completion_pct = if total_plays > 0 {
            sessions.iter().map(|s| s.percent_complete).sum::<f64>() / total_plays as f64
        } else {
            0.0
        };

        let est_total_data_gb = estimate_data_gb(&sessions);

        // Daily stacks across the selected range. All Time covers the imported archive.
        let (daily_stacks, activity_by_month) = build_activity_stacks(&sessions, anchor, range);

        // Sparklines (last 14 buckets from daily_stacks or last 14 days)
        let spark_days = build_daily_stacks(&sessions, anchor, 14);
        let plays_sparkline: Vec<f64> = spark_days.iter().map(|d| d.play_count as f64).collect();
        let watch_sparkline: Vec<f64> = spark_days
            .iter()
            .map(|d| d.total_secs() as f64 / 3600.0)
            .collect();

        // Users & direct play daily sparkline (14d)
        let mut users_by_day: BTreeMap<NaiveDate, BTreeSet<&str>> = BTreeMap::new();
        let mut direct_by_day: BTreeMap<NaiveDate, (i64, i64)> = BTreeMap::new();
        for s in &sessions {
            let d = local_day(s.started_at, anchor.timezone());
            users_by_day.entry(d).or_default().insert(&s.user_id);
            let entry = direct_by_day.entry(d).or_insert((0, 0));
            entry.1 += 1;
            if s.play_method == PlayMethod::DirectPlay {
                entry.0 += 1;
            }
        }
        let users_sparkline: Vec<f64> = spark_days
            .iter()
            .map(|d| users_by_day.get(&d.date).map_or(0.0, |u| u.len() as f64))
            .collect();
        let direct_sparkline: Vec<f64> = spark_days
            .iter()
            .map(|d| {
                direct_by_day.get(&d.date).map_or(100.0, |(dp, tot)| {
                    if *tot > 0 {
                        (*dp as f64 / *tot as f64) * 100.0
                    } else {
                        100.0
                    }
                })
            })
            .collect();

        let (weekday_hour_matrix, hourly_clock_secs) =
            build_time_matrices(&sessions, anchor.timezone());

        // 365-day calendar always loads 365 days ending at anchor so the full year calendar is dense
        let year_start = (anchor - Duration::days(365)).timestamp();
        let calendar_days = self.load_daily_watch_calendar(year_start, anchor, None)?;

        // Reconstruct concurrency & bandwidth curve from session intervals
        let (concurrency_series, peak_concurrent_streams, peak_bandwidth_mbps) =
            compute_concurrency_curve(&sessions, anchor, range);

        // Breakdowns
        let play_methods = build_play_method_breakdown(&sessions);
        let media_types = build_media_type_breakdown(&sessions);
        let clients = build_top_breakdown(&sessions, 7, |s| s.client_name.clone());
        let video_codecs = build_top_breakdown(&sessions, 7, |s| {
            s.video_codec
                .clone()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| {
                    if s.media_type == MediaType::Audio {
                        s.audio_codec
                            .clone()
                            .unwrap_or_else(|| "FLAC/Audio".to_string())
                    } else {
                        "Unknown".to_string()
                    }
                })
                .to_ascii_uppercase()
        });
        let resolutions = build_top_breakdown(&sessions, 6, |s| {
            s.resolution
                .clone()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| {
                    if s.media_type == MediaType::Audio {
                        "Lossless / Audio".to_string()
                    } else {
                        "1080p".to_string()
                    }
                })
        });
        let sources_breakdown = build_top_breakdown(&sessions, 6, |s| s.source_badge().to_string());

        let (mut top_movies, mut top_series) = build_top_titles(&sessions, usize::MAX);
        let popular_movies = most_popular(&top_movies, 8);
        let popular_series = most_popular(&top_series, 8);
        top_movies.truncate(8);
        top_series.truncate(8);
        let mut top_users = self.user_directory(range)?;
        top_users.truncate(10);

        let preferences = self.preferences(&sessions)?;
        let user_genres = self.genre_mixes(&top_users, &sessions, 8)?;
        let mut recent_sessions = sessions;
        recent_sessions.truncate(20);

        Ok(OverviewAnalytics {
            preferences,
            range,
            total_plays,
            plays_delta_pct,
            total_watch_secs,
            watch_delta_pct,
            active_users,
            users_delta_pct,
            direct_play_pct,
            transcode_count,
            avg_completion_pct,
            peak_concurrent_streams,
            peak_bandwidth_mbps,
            est_total_data_gb,
            daily_stacks,
            plays_sparkline,
            watch_sparkline,
            users_sparkline,
            direct_sparkline,
            weekday_hour_matrix,
            hourly_clock_secs,
            calendar_days,
            concurrency_series,
            play_methods,
            media_types,
            clients,
            video_codecs,
            resolutions,
            sources_breakdown,
            top_movies,
            top_series,
            top_users,
            recent_sessions,
            activity_by_month,
            user_genres,
            popular_movies,
            popular_series,
        })
    }

    /// Genre mix of every viewer with plays in the period, most watch time first.
    pub fn user_genre_mixes(&self, range: TimeRange) -> Result<Vec<UserGenreMix>> {
        let (start_epoch, _) = compute_window_epochs(self.anchor_now()?, range);
        let sessions = self.load_sessions_since(start_epoch, None)?;
        self.genre_mixes(&self.user_directory(range)?, &sessions, usize::MAX)
    }

    /// `users` comes from `user_directory`, which ranks by watch time.
    fn genre_mixes(
        &self,
        users: &[UserDirectoryRow],
        sessions: &[PlaybackSession],
        limit: usize,
    ) -> Result<Vec<UserGenreMix>> {
        let mut by_user: HashMap<&str, Vec<PlaybackSession>> = HashMap::new();
        for s in sessions {
            by_user.entry(&s.user_id).or_default().push(s.clone());
        }
        users
            .iter()
            .filter(|user| user.play_count > 0)
            .take(limit)
            .map(|user| {
                Ok(UserGenreMix {
                    user_id: user.user_id.clone(),
                    username: user.username.clone(),
                    play_count: user.play_count,
                    preferences: self.preferences(
                        by_user
                            .get(user.user_id.as_str())
                            .map_or(&[][..], Vec::as_slice),
                    )?,
                })
            })
            .collect()
    }

    pub fn user_directory(&self, range: TimeRange) -> Result<Vec<UserDirectoryRow>> {
        let anchor = self.anchor_now()?;
        let (start_epoch, _) = compute_window_epochs(anchor, range);
        let canonical_users = self.list_canonical_users()?;
        let all_links = self.list_user_identity_links()?;
        let sessions = self.load_sessions_since(start_epoch, None)?;

        let mut links_by_target: HashMap<String, Vec<String>> = HashMap::new();
        for link in all_links {
            links_by_target
                .entry(link.target_user_id)
                .or_default()
                .push(format!("{} ({})", link.source_username, link.source_origin));
        }

        let mut by_user: HashMap<String, Vec<&PlaybackSession>> = HashMap::new();
        for s in &sessions {
            by_user.entry(s.user_id.clone()).or_default().push(s);
        }

        // Also include any user_id present in sessions even if no row in `users` table yet
        let mut seen_ids: BTreeSet<String> =
            canonical_users.iter().map(|u| u.user_id.clone()).collect();
        type UserMetaTuple = (String, String, String, bool, bool, Option<DateTime<Utc>>);
        let mut user_meta: Vec<UserMetaTuple> = canonical_users
            .into_iter()
            .map(|u| {
                let display = u.display_name().to_string();
                (
                    u.user_id,
                    display,
                    u.origin,
                    u.is_current_server_user,
                    u.is_admin,
                    u.last_seen_at,
                )
            })
            .collect();

        for s in &sessions {
            if !seen_ids.contains(&s.user_id) {
                seen_ids.insert(s.user_id.clone());
                user_meta.push((
                    s.user_id.clone(),
                    s.username.clone(),
                    "imported".to_string(),
                    false,
                    false,
                    Some(s.ended_at),
                ));
            }
        }

        let mut out = Vec::with_capacity(user_meta.len());
        for (uid, uname, origin, is_current, is_admin, fallback_last_seen) in user_meta {
            let user_sessions = by_user.get(&uid).cloned().unwrap_or_default();
            let row = build_user_directory_row(
                &uid,
                &uname,
                &origin,
                is_current,
                links_by_target.remove(&uid).unwrap_or_default(),
                is_admin,
                fallback_last_seen,
                &user_sessions,
                anchor,
            );
            out.push(row);
        }

        out.sort_by(|a, b| {
            b.total_watch_secs
                .cmp(&a.total_watch_secs)
                .then_with(|| b.play_count.cmp(&a.play_count))
                .then_with(|| a.username.to_lowercase().cmp(&b.username.to_lowercase()))
        });

        Ok(out)
    }

    pub fn user_detail_analytics(
        &self,
        user_id: &str,
        range: TimeRange,
    ) -> Result<Option<UserDetailAnalytics>> {
        self.user_detail_analytics_with_depth(user_id, range, 18)
    }

    pub fn user_detail_analytics_with_depth(
        &self,
        user_id: &str,
        range: TimeRange,
        swimlane_days_limit: usize,
    ) -> Result<Option<UserDetailAnalytics>> {
        // If user_id was merged into another canonical user, redirect/resolve cleanly
        let user_opt = self.with_conn(|conn| {
            conn.query_row(
                "
                SELECT user_id, server_id, username, friendly_name, email, origin,
                       is_current_server_user, is_admin, is_active, merged_into,
                       created_at, last_seen_at, is_demo
                FROM users
                WHERE user_id = ?1
                ",
                params![user_id],
                map_tracked_user,
            )
            .optional()
            .map_err(anyhow::Error::from)
        })?;

        let canonical_id = if let Some(ref u) = user_opt
            && let Some(ref target) = u.merged_into
        {
            target.clone()
        } else {
            user_id.to_string()
        };

        let user = if canonical_id != user_id {
            self.with_conn(|conn| {
                conn.query_row(
                    "
                    SELECT user_id, server_id, username, friendly_name, email, origin,
                           is_current_server_user, is_admin, is_active, merged_into,
                           created_at, last_seen_at, is_demo
                    FROM users
                    WHERE user_id = ?1
                    ",
                    params![canonical_id],
                    map_tracked_user,
                )
                .optional()
                .map_err(anyhow::Error::from)
            })?
        } else {
            user_opt
        };

        let anchor = self.anchor_now()?;
        let (start_epoch, _) = compute_window_epochs(anchor, range);
        let sessions = self.load_sessions_since(start_epoch, Some(&canonical_id))?;

        let user = match user {
            Some(u) => u,
            None => {
                if sessions.is_empty() {
                    return Ok(None);
                }
                let first = &sessions[0];
                crate::models::TrackedUser {
                    user_id: canonical_id.clone(),
                    server_id: first.server_id.clone(),
                    username: first.username.clone(),
                    friendly_name: None,
                    email: None,
                    origin: "imported".to_string(),
                    is_current_server_user: false,
                    is_admin: false,
                    is_active: true,
                    merged_into: None,
                    created_at: first.started_at,
                    last_seen_at: Some(first.ended_at),
                    is_demo: first.is_demo,
                }
            }
        };

        let linked_identities = self.list_links_for_target(&canonical_id)?;
        let alias_labels: Vec<String> = linked_identities
            .iter()
            .map(|l| format!("{} ({})", l.source_username, l.source_origin))
            .collect();

        let session_refs: Vec<&PlaybackSession> = sessions.iter().collect();
        let summary = build_user_directory_row(
            &user.user_id,
            user.display_name(),
            &user.origin,
            user.is_current_server_user,
            alias_labels,
            user.is_admin,
            user.last_seen_at,
            &session_refs,
            anchor,
        );

        // Streaks across all-time user calendar
        let year_start = (anchor - Duration::days(365)).timestamp();
        let calendar_days =
            self.load_daily_watch_calendar(year_start, anchor, Some(&canonical_id))?;
        let (current_streak_days, longest_streak_days) = compute_streaks(&calendar_days);

        let total_data_gb = estimate_data_gb(&sessions);
        let total_paused_secs: i64 = sessions.iter().map(|s| s.paused_secs).sum();
        let unique_titles_watched = sessions
            .iter()
            .map(|s| s.series_name.as_deref().unwrap_or(s.item_name.as_str()))
            .collect::<BTreeSet<_>>()
            .len() as i64;

        let (daily_stacks, activity_by_month) = build_activity_stacks(&sessions, anchor, range);

        // Build per-user 24h Swimlane Gantt Timeline for configurable depth (14..60 days)
        let swimlane_days =
            build_user_swimlanes(&sessions, anchor, swimlane_days_limit.clamp(7, 90));

        let (weekday_hour_matrix, hourly_clock_secs) =
            build_time_matrices(&sessions, anchor.timezone());
        // Matches the transcode share shown beside it, which ignores estimated plays.
        let recorded: Vec<PlaybackSession> = sessions
            .iter()
            .filter(|s| !s.is_estimated())
            .cloned()
            .collect();
        let play_methods = build_play_method_breakdown(&recorded);
        let media_types = build_media_type_breakdown(&sessions);
        let clients = build_top_breakdown(&sessions, 6, |s| s.client_name.clone());
        let devices = build_top_breakdown(&sessions, 6, |s| s.device_name.clone());
        let codecs = build_top_breakdown(&sessions, 6, |s| {
            s.video_codec
                .clone()
                .or_else(|| s.audio_codec.clone())
                .unwrap_or_else(|| "Direct".to_string())
                .to_ascii_uppercase()
        });
        let sources = build_top_breakdown(&sessions, 5, |s| s.source_badge().to_string());
        let completion_funnel = build_completion_funnel(&sessions);
        let (network_split, endpoints) = build_endpoint_audit(&sessions, 10);
        let (top_movies, top_series) = build_top_titles(&sessions, 8);
        let binge_chains = detect_binge_chains(&sessions, anchor.timezone());

        let preferences = self.preferences(&sessions)?;
        let mut concurrent = concurrent_streams(&sessions);
        let ip_history = ip_history(&sessions, &concurrent);
        let concurrent_total = concurrent.len() as i64;
        concurrent.truncate(50);
        let mut recent_sessions = sessions;
        recent_sessions.truncate(60);

        Ok(Some(UserDetailAnalytics {
            preferences,
            user,
            linked_identities,
            summary,
            range,
            current_streak_days,
            longest_streak_days,
            total_data_gb,
            total_paused_secs,
            unique_titles_watched,
            daily_stacks,
            activity_by_month,
            swimlane_days,
            weekday_hour_matrix,
            hourly_clock_secs,
            calendar_days,
            play_methods,
            media_types,
            clients,
            devices,
            codecs,
            sources,
            completion_funnel,
            network_split,
            endpoints,
            top_series,
            top_movies,
            binge_chains,
            recent_sessions,
            ip_history,
            concurrent_streams: concurrent,
            concurrent_total,
        }))
    }

    pub fn media_title_analytics(
        &self,
        title_query: &str,
        range: TimeRange,
    ) -> Result<Option<MediaTitleDossier>> {
        let clean = title_query.trim();
        if clean.is_empty() {
            return Ok(None);
        }
        let target_low = clean.to_lowercase();
        let anchor = self.anchor_now()?;
        let (start_epoch, _) = compute_window_epochs(anchor, range);
        let all_sessions = self.load_sessions_since(start_epoch, None)?;

        let matched: Vec<PlaybackSession> = all_sessions
            .into_iter()
            .filter(|s| {
                s.series_name
                    .as_deref()
                    .is_some_and(|sn| sn.to_lowercase() == target_low)
                    || s.item_name.to_lowercase() == target_low
            })
            .collect();

        if matched.is_empty() {
            return Ok(None);
        }

        let canonical_title = matched
            .iter()
            .find_map(|s| {
                s.series_name
                    .as_ref()
                    .filter(|sn| sn.to_lowercase() == target_low)
                    .cloned()
            })
            .unwrap_or_else(|| matched[0].item_name.clone());

        let is_series = matched.iter().any(|s| {
            s.media_type == MediaType::Episode
                && s.series_name
                    .as_deref()
                    .is_some_and(|sn| sn.to_lowercase() == target_low)
        });
        let media_type = if is_series {
            MediaType::Episode
        } else {
            matched[0].media_type
        };

        let total_plays = matched.len() as i64;
        let total_watch_secs: i64 = matched.iter().map(|s| s.duration_secs).sum();
        let unique_viewers = matched
            .iter()
            .map(|s| s.user_id.as_str())
            .collect::<BTreeSet<_>>()
            .len() as i64;
        let avg_completion_pct =
            matched.iter().map(|s| s.percent_complete).sum::<f64>() / total_plays as f64;
        let dp_cnt = matched
            .iter()
            .filter(|s| s.play_method == PlayMethod::DirectPlay)
            .count();
        let direct_play_pct = (dp_cnt as f64 / total_plays as f64) * 100.0;
        let est_data_gb = estimate_data_gb(&matched);

        let (daily_stacks, activity_by_month) = build_activity_stacks(&matched, anchor, range);
        let play_methods = build_play_method_breakdown(&matched);
        let resolutions = build_top_breakdown(&matched, 6, |s| {
            s.resolution.clone().unwrap_or_else(|| "1080p".to_string())
        });
        let codecs = build_top_breakdown(&matched, 6, |s| {
            s.video_codec
                .clone()
                .or_else(|| s.audio_codec.clone())
                .unwrap_or_else(|| "Direct".to_string())
                .to_ascii_uppercase()
        });
        let clients = build_top_breakdown(&matched, 6, |s| s.client_name.clone());
        let viewers = build_top_breakdown(&matched, 10, |s| s.username.clone());

        // Episode-by-episode retention breakdown for TV Series
        let mut episodes = Vec::new();
        if is_series {
            struct EpAcc {
                sn: i32,
                en: i32,
                title: String,
                plays: i64,
                users: BTreeSet<String>,
                secs: i64,
                comp_sum: f64,
                tc_cnt: i64,
            }
            let mut ep_map: BTreeMap<(i32, i32, String), EpAcc> = BTreeMap::new();
            for s in &matched {
                let sn = s.season_number.unwrap_or(1);
                let en = s.episode_number.unwrap_or(0);
                let key = (sn, en, s.item_name.to_lowercase());
                let acc = ep_map.entry(key).or_insert_with(|| EpAcc {
                    sn,
                    en,
                    title: s.item_name.clone(),
                    plays: 0,
                    users: BTreeSet::new(),
                    secs: 0,
                    comp_sum: 0.0,
                    tc_cnt: 0,
                });
                acc.plays += 1;
                acc.users.insert(s.user_id.clone());
                acc.secs += s.duration_secs;
                acc.comp_sum += s.percent_complete;
                if s.play_method == PlayMethod::Transcode {
                    acc.tc_cnt += 1;
                }
            }
            for ((sn, en, _), a) in ep_map {
                let code = if en > 0 {
                    format!("S{sn:02}E{en:02}")
                } else {
                    format!("S{sn:02}")
                };
                episodes.push(EpisodeRetentionRow {
                    season_number: a.sn,
                    episode_number: a.en,
                    episode_code: code,
                    title: a.title,
                    play_count: a.plays,
                    unique_users: a.users.len() as i64,
                    total_watch_secs: a.secs,
                    avg_completion_pct: a.comp_sum / a.plays as f64,
                    transcode_pct: (a.tc_cnt as f64 / a.plays as f64) * 100.0,
                });
            }
        }

        let mut recent_sessions = matched;
        recent_sessions.truncate(50);

        Ok(Some(MediaTitleDossier {
            title: canonical_title,
            media_type,
            range,
            total_plays,
            total_watch_secs,
            unique_viewers,
            avg_completion_pct,
            direct_play_pct,
            est_data_gb,
            daily_stacks,
            activity_by_month,
            play_methods,
            resolutions,
            codecs,
            clients,
            viewers,
            episodes,
            recent_sessions,
        }))
    }

    pub fn network_and_transcode_analytics(
        &self,
        range: TimeRange,
    ) -> Result<NetworkAndTranscodeAnalytics> {
        let anchor = self.anchor_now()?;
        let (start_epoch, _) = compute_window_epochs(anchor, range);
        let sessions = self.load_sessions_since(start_epoch, None)?;

        let total_plays = sessions.len() as i64;
        let mut lan_sessions = Vec::new();
        let mut wan_sessions = Vec::new();
        for s in &sessions {
            if is_lan_ip(s.ip_address.as_deref()) {
                lan_sessions.push(s.clone());
            } else {
                wan_sessions.push(s.clone());
            }
        }

        let lan_plays = lan_sessions.len() as i64;
        let wan_plays = wan_sessions.len() as i64;
        let lan_watch_secs: i64 = lan_sessions.iter().map(|s| s.duration_secs).sum();
        let wan_watch_secs: i64 = wan_sessions.iter().map(|s| s.duration_secs).sum();
        let lan_data_gb = estimate_data_gb(&lan_sessions);
        let wan_data_gb = estimate_data_gb(&wan_sessions);

        let calc_tc = |list: &[PlaybackSession]| -> f64 {
            if list.is_empty() {
                0.0
            } else {
                let tc = list
                    .iter()
                    .filter(|s| s.play_method == PlayMethod::Transcode)
                    .count();
                (tc as f64 / list.len() as f64) * 100.0
            }
        };
        let lan_transcode_pct = calc_tc(&lan_sessions);
        let wan_transcode_pct = calc_tc(&wan_sessions);

        let (network_split, endpoints) = build_endpoint_audit(&sessions, 25);
        let bitrate_tiers = build_bitrate_tiers(&sessions);
        let completion_funnel = build_completion_funnel(&sessions);
        let container_mix = build_top_breakdown(&sessions, 6, |s| {
            s.container
                .clone()
                .unwrap_or_else(|| "mkv".to_string())
                .to_ascii_uppercase()
        });
        let audio_codecs = build_top_breakdown(&sessions, 6, |s| {
            s.audio_codec
                .clone()
                .unwrap_or_else(|| "eac3".to_string())
                .to_ascii_uppercase()
        });

        let client_transcode_matrix =
            build_transcode_culprits(&sessions, 10, |s| s.client_name.clone());
        let codec_transcode_matrix = build_transcode_culprits(&sessions, 10, |s| {
            s.video_codec
                .clone()
                .or_else(|| s.audio_codec.clone())
                .unwrap_or_else(|| "Unknown".to_string())
                .to_ascii_uppercase()
        });
        let user_transcode_matrix = build_transcode_culprits(&sessions, 10, |s| s.username.clone());

        Ok(NetworkAndTranscodeAnalytics {
            range,
            total_plays,
            lan_plays,
            wan_plays,
            lan_watch_secs,
            wan_watch_secs,
            lan_data_gb,
            wan_data_gb,
            lan_transcode_pct,
            wan_transcode_pct,
            network_split,
            bitrate_tiers,
            completion_funnel,
            container_mix,
            audio_codecs,
            client_transcode_matrix,
            codec_transcode_matrix,
            user_transcode_matrix,
            endpoints,
        })
    }

    pub fn library_analytics(
        &self,
        range: TimeRange,
    ) -> Result<(
        Vec<LibraryAnalyticsRow>,
        Vec<TopTitleStat>,
        Vec<TopTitleStat>,
    )> {
        let anchor = self.anchor_now()?;
        let (start_epoch, _) = compute_window_epochs(anchor, range);
        let sessions = self.load_sessions_since(start_epoch, None)?;

        let libraries = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "
                SELECT library_id, server_id, name, collection_type, item_count,
                       total_runtime_secs, total_size_bytes, is_demo
                FROM libraries
                ORDER BY name ASC
                ",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(LibraryRecord {
                    library_id: r.get(0)?,
                    server_id: r.get(1)?,
                    name: r.get(2)?,
                    collection_type: r.get(3)?,
                    item_count: r.get(4)?,
                    total_runtime_secs: r.get(5)?,
                    total_size_bytes: r.get(6)?,
                    is_demo: r.get::<_, i64>(7)? != 0,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })?;

        let item_counts_by_lib = self.with_conn(|conn| {
            let mut map = HashMap::<String, i64>::new();
            let mut stmt = conn.prepare(
                "SELECT COALESCE(library_id, ''), COUNT(*) FROM media_items GROUP BY library_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for r in rows {
                let (k, v) = r?;
                map.insert(k, v);
            }
            Ok(map)
        })?;

        let mut rows = Vec::new();
        let mut matched_session_ids = BTreeSet::new();

        for lib in libraries {
            let lib_sessions: Vec<&PlaybackSession> = sessions
                .iter()
                .filter(|s| {
                    if s.library_id.as_deref() == Some(lib.library_id.as_str()) {
                        return true;
                    }
                    // Fallback match by collection_type when imported records omitted library_id
                    if s.library_id.is_none() {
                        let ct = lib.collection_type.to_ascii_lowercase();
                        return (ct.contains("movie") && s.media_type == MediaType::Movie)
                            || ((ct.contains("tv") || ct.contains("show"))
                                && s.media_type == MediaType::Episode)
                            || ((ct.contains("music") || ct.contains("audio"))
                                && s.media_type == MediaType::Audio);
                    }
                    false
                })
                .collect();

            for s in &lib_sessions {
                matched_session_ids.insert(s.id);
            }

            let total_plays = lib_sessions.len() as i64;
            let total_watch_secs: i64 = lib_sessions.iter().map(|s| s.duration_secs).sum();
            let unique_viewers = lib_sessions
                .iter()
                .map(|s| s.user_id.as_str())
                .collect::<BTreeSet<_>>()
                .len() as i64;
            let dp = lib_sessions
                .iter()
                .filter(|s| s.play_method == PlayMethod::DirectPlay)
                .count();
            let direct_play_pct = if total_plays > 0 {
                (dp as f64 / total_plays as f64) * 100.0
            } else {
                100.0
            };
            let last_played_at = lib_sessions.iter().map(|s| s.ended_at).max();
            let tracked_items = item_counts_by_lib
                .get(&lib.library_id)
                .copied()
                .unwrap_or(0)
                .max(lib.item_count);

            rows.push(LibraryAnalyticsRow {
                library: lib,
                total_plays,
                total_watch_secs,
                unique_viewers,
                tracked_items,
                direct_play_pct,
                last_played_at,
            });
        }

        // Synthesize virtual libraries by media type if imported sessions weren't attached to explicit library rows
        let unmatched: Vec<&PlaybackSession> = sessions
            .iter()
            .filter(|s| !matched_session_ids.contains(&s.id))
            .collect();
        if !unmatched.is_empty() {
            for mt in [
                MediaType::Movie,
                MediaType::Episode,
                MediaType::Audio,
                MediaType::LiveTv,
            ] {
                let bucket: Vec<&&PlaybackSession> =
                    unmatched.iter().filter(|s| s.media_type == mt).collect();
                if bucket.is_empty() {
                    continue;
                }
                let total_plays = bucket.len() as i64;
                let total_watch_secs: i64 = bucket.iter().map(|s| s.duration_secs).sum();
                let unique_viewers = bucket
                    .iter()
                    .map(|s| s.user_id.as_str())
                    .collect::<BTreeSet<_>>()
                    .len() as i64;
                let tracked_items = bucket
                    .iter()
                    .map(|s| s.item_id.as_str())
                    .collect::<BTreeSet<_>>()
                    .len() as i64;
                let dp = bucket
                    .iter()
                    .filter(|s| s.play_method == PlayMethod::DirectPlay)
                    .count();
                rows.push(LibraryAnalyticsRow {
                    library: LibraryRecord {
                        library_id: format!("virtual:{}", mt.as_str()),
                        server_id: "imported".to_string(),
                        name: format!("{} (Imported)", mt.label()),
                        collection_type: mt.as_str().to_ascii_lowercase(),
                        item_count: tracked_items,
                        total_runtime_secs: 0,
                        total_size_bytes: 0,
                        is_demo: false,
                    },
                    total_plays,
                    total_watch_secs,
                    unique_viewers,
                    tracked_items,
                    direct_play_pct: (dp as f64 / total_plays as f64) * 100.0,
                    last_played_at: bucket.iter().map(|s| s.ended_at).max(),
                });
            }
        }

        rows.sort_by_key(|a| std::cmp::Reverse(a.total_watch_secs));
        let (top_movies, top_series) = build_top_titles(&sessions, 15);
        Ok((rows, top_movies, top_series))
    }

    pub fn query_history(&self, filter: &HistoryFilter) -> Result<(Vec<PlaybackSession>, i64)> {
        let anchor = self.anchor_now()?;
        // An explicit day or month replaces the rolling range, which could otherwise hide it.
        let start_epoch = filter
            .range
            .filter(|_| filter.date.is_none() && filter.month.is_none())
            .map(|r| compute_window_epochs(anchor, r).0)
            .unwrap_or(0);
        let zone = anchor.timezone();

        self.with_conn(|conn| {
            let mut where_clauses = vec!["started_epoch >= ?1".to_string()];
            let mut values: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Integer(start_epoch)];

            if let Some(ref uid) = filter.only_user_id {
                values.push(rusqlite::types::Value::Text(uid.clone()));
                where_clauses.push(format!("user_id = ?{}", values.len()));
            }
            if let Some(ref uid) = filter.user_id
                && !uid.trim().is_empty()
                && uid != "all"
            {
                values.push(rusqlite::types::Value::Text(uid.trim().to_string()));
                where_clauses.push(format!("user_id = ?{}", values.len()));
            }
            if let Some(ref mt) = filter.media_type
                && !mt.trim().is_empty()
                && mt != "all"
            {
                values.push(rusqlite::types::Value::Text(mt.trim().to_string()));
                where_clauses.push(format!("media_type = ?{}", values.len()));
            }
            if let Some(ref pm) = filter.play_method
                && !pm.trim().is_empty()
                && pm != "all"
            {
                values.push(rusqlite::types::Value::Text(pm.trim().to_string()));
                where_clauses.push(format!("play_method = ?{}", values.len()));
            }
            if let Some(ref src) = filter.source
                && !src.trim().is_empty()
                && src != "all"
            {
                values.push(rusqlite::types::Value::Text(format!("{}%", src.trim())));
                where_clauses.push(format!("source LIKE ?{}", values.len()));
            }
            if let Some(ref q) = filter.search
                && !q.trim().is_empty()
            {
                let pat = format!("%{}%", q.trim().to_lowercase());
                values.push(rusqlite::types::Value::Text(pat));
                let idx = values.len();
                where_clauses.push(format!(
                    "(LOWER(item_name) LIKE ?{idx} OR LOWER(COALESCE(series_name, '')) LIKE ?{idx} OR LOWER(username) LIKE ?{idx} OR LOWER(client_name) LIKE ?{idx} OR LOWER(device_name) LIKE ?{idx})"
                ));
            }
            if let Some(date) = filter.date {
                let (start, end) = day_bounds(date, zone);
                values.push(rusqlite::types::Value::Integer(start));
                where_clauses.push(format!("started_epoch >= ?{}", values.len()));
                values.push(rusqlite::types::Value::Integer(end));
                where_clauses.push(format!("started_epoch < ?{}", values.len()));
            } else if let Some(month) = filter.month {
                let start_date = month_start(month);
                let (start, _) = day_bounds(start_date, zone);
                let (end, _) = day_bounds(next_month(start_date), zone);
                values.push(rusqlite::types::Value::Integer(start));
                where_clauses.push(format!("started_epoch >= ?{}", values.len()));
                values.push(rusqlite::types::Value::Integer(end));
                where_clauses.push(format!("started_epoch < ?{}", values.len()));
            }

            let where_sql = where_clauses.join(" AND ");
            let count_sql = format!("SELECT COUNT(*) FROM playback_sessions WHERE {where_sql}");
            let total: i64 =
                conn.query_row(&count_sql, rusqlite::params_from_iter(values.iter()), |r| {
                    r.get(0)
                })?;

            let limit = filter.limit.clamp(1, 5000) as i64;
            let offset = filter.offset as i64;
            values.push(rusqlite::types::Value::Integer(limit));
            let limit_idx = values.len();
            values.push(rusqlite::types::Value::Integer(offset));
            let offset_idx = values.len();

            let query_sql = format!(
                "
                SELECT {SESSION_COLUMNS}
                FROM playback_sessions
                WHERE {where_sql}
                ORDER BY started_epoch DESC, id DESC
                LIMIT ?{limit_idx} OFFSET ?{offset_idx}
                "
            );

            let mut stmt = conn.prepare(&query_sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(values.iter()), map_session_row)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok((out, total))
        })
    }

    /// Recent item IDs recorded for a movie or series title, or `None` if nobody watched it.
    /// With `user_id`, only that viewer's plays count.
    pub(crate) fn watched_item_ids(
        &self,
        media_type: MediaType,
        title: &str,
        user_id: Option<&str>,
    ) -> Result<Option<Vec<String>>> {
        let title_column = if media_type == MediaType::Episode {
            "COALESCE(NULLIF(TRIM(series_name), ''), item_name)"
        } else {
            "item_name"
        };
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT item_id FROM playback_sessions
                 WHERE media_type = ?1 AND is_demo = 0 AND TRIM({title_column}) = TRIM(?2) COLLATE NOCASE
                 AND (?3 IS NULL OR user_id = ?3)
                 GROUP BY item_id ORDER BY MAX(started_epoch) DESC LIMIT 20"
            ))?;
            let ids = stmt
                .query_map(params![media_type.as_str(), title, user_id], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok((!ids.is_empty()).then_some(ids))
        })
    }

    fn load_sessions_since(
        &self,
        start_epoch: i64,
        user_id: Option<&str>,
    ) -> Result<Vec<PlaybackSession>> {
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(uid) = user_id {
                let sql = format!(
                    "SELECT {SESSION_COLUMNS} FROM playback_sessions WHERE user_id = ?1 AND started_epoch >= ?2 ORDER BY started_epoch DESC, id DESC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![uid, start_epoch], map_session_row)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let sql = format!(
                    "SELECT {SESSION_COLUMNS} FROM playback_sessions WHERE started_epoch >= ?1 ORDER BY started_epoch DESC, id DESC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![start_epoch], map_session_row)?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
    }

    fn quick_window_totals(
        &self,
        start_epoch: i64,
        end_epoch: i64,
        user_id: Option<&str>,
    ) -> Result<(i64, i64, i64)> {
        self.with_conn(|conn| {
            if let Some(uid) = user_id {
                Ok(conn.query_row(
                    "
                    SELECT COUNT(*), COALESCE(SUM(duration_secs), 0), COUNT(DISTINCT user_id)
                    FROM playback_sessions
                    WHERE user_id = ?1 AND started_epoch >= ?2 AND started_epoch < ?3
                    ",
                    params![uid, start_epoch, end_epoch],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            } else {
                Ok(conn.query_row(
                    "
                    SELECT COUNT(*), COALESCE(SUM(duration_secs), 0), COUNT(DISTINCT user_id)
                    FROM playback_sessions
                    WHERE started_epoch >= ?1 AND started_epoch < ?2
                    ",
                    params![start_epoch, end_epoch],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            }
        })
    }

    fn load_daily_watch_calendar(
        &self,
        start_epoch: i64,
        anchor: DateTime<Tz>,
        user_id: Option<&str>,
    ) -> Result<Vec<(NaiveDate, i64)>> {
        let (zone, end_date) = (anchor.timezone(), anchor.date_naive());
        let map = self.with_conn(|conn| {
            let mut m = HashMap::<NaiveDate, i64>::new();
            // Days of every zone begin on a quarter of an hour, so these sums never span two.
            let mut stmt = conn.prepare(
                "SELECT started_epoch / 900 * 900 AS quarter, COALESCE(SUM(duration_secs), 0)
                 FROM playback_sessions
                 WHERE started_epoch >= ?1 AND (?2 IS NULL OR user_id = ?2) GROUP BY quarter",
            )?;
            let rows = stmt.query_map(params![start_epoch, user_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })?;
            for r in rows {
                let (quarter, secs) = r?;
                if let Some(at) = zone.timestamp_opt(quarter, 0).single() {
                    *m.entry(at.date_naive()).or_insert(0) += secs;
                }
            }
            Ok(m)
        })?;

        let mut days = Vec::with_capacity(365);
        for offset in (0..364).rev() {
            let d = end_date - Duration::days(offset);
            let secs = map.get(&d).copied().unwrap_or(0);
            days.push((d, secs));
        }
        Ok(days)
    }
}

const SESSION_COLUMNS: &str = "
    id, fingerprint, server_id, user_id, username, raw_user_id, raw_username,
    item_id, library_id, media_type, item_name, series_name, season_name,
    season_number, episode_number, started_at, ended_at, duration_secs,
    paused_secs, runtime_secs, percent_complete, completed, play_method,
    client_name, device_name, platform, ip_address, video_codec, audio_codec,
    target_video_codec, target_audio_codec, resolution, container, bitrate_kbps,
    source, is_demo
";

fn map_session_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PlaybackSession> {
    let media_str: String = row.get(9)?;
    let started_str: String = row.get(15)?;
    let ended_str: String = row.get(16)?;
    let pm_str: String = row.get(22)?;
    Ok(PlaybackSession {
        id: row.get(0)?,
        fingerprint: row.get(1)?,
        server_id: row.get(2)?,
        user_id: row.get(3)?,
        username: row.get(4)?,
        raw_user_id: row.get(5)?,
        raw_username: row.get(6)?,
        item_id: row.get(7)?,
        library_id: row.get(8)?,
        media_type: MediaType::from_loose(&media_str),
        item_name: row.get(10)?,
        series_name: row.get(11)?,
        season_name: row.get(12)?,
        season_number: row.get(13)?,
        episode_number: row.get(14)?,
        started_at: parse_dt_opt(&started_str).unwrap_or_else(Utc::now),
        ended_at: parse_dt_opt(&ended_str).unwrap_or_else(Utc::now),
        duration_secs: row.get(17)?,
        paused_secs: row.get(18)?,
        runtime_secs: row.get(19)?,
        percent_complete: row.get(20)?,
        completed: row.get::<_, i64>(21)? != 0,
        play_method: PlayMethod::from_loose(&pm_str),
        client_name: row.get(23)?,
        device_name: row.get(24)?,
        platform: row.get(25)?,
        ip_address: row.get(26)?,
        video_codec: row.get(27)?,
        audio_codec: row.get(28)?,
        target_video_codec: row.get(29)?,
        target_audio_codec: row.get(30)?,
        resolution: row.get(31)?,
        container: row.get(32)?,
        bitrate_kbps: row.get(33)?,
        source: row.get(34)?,
        is_demo: row.get::<_, i64>(35)? != 0,
    })
}

fn compute_window_epochs(anchor: DateTime<Tz>, range: TimeRange) -> (i64, Option<i64>) {
    if let Some(days) = range.days() {
        let start = (anchor - Duration::days(days)).timestamp();
        let prev = (anchor - Duration::days(days * 2)).timestamp();
        (start, Some(prev))
    } else {
        (0, None)
    }
}

fn pct_delta(curr: f64, prev: f64) -> Option<f64> {
    if prev <= 0.0 {
        if curr > 0.0 { Some(100.0) } else { None }
    } else {
        Some(((curr - prev) / prev) * 100.0)
    }
}

fn estimate_data_gb(sessions: &[PlaybackSession]) -> f64 {
    let total_bytes: f64 = sessions
        .iter()
        .map(|s| {
            let kbps = s.bitrate_kbps.unwrap_or(match s.media_type {
                MediaType::Movie => 14_500,
                MediaType::Episode => 8_200,
                MediaType::Audio => 900,
                MediaType::LiveTv => 10_000,
                MediaType::Other => 5_000,
            }) as f64;
            // kbps * secs / 8 = KB
            (kbps * 1000.0 / 8.0) * (s.duration_secs.max(0) as f64)
        })
        .sum();
    total_bytes / 1_073_741_824.0
}

fn chart_span_days(range: TimeRange, sessions: &[PlaybackSession], anchor: DateTime<Tz>) -> i64 {
    if let Some(days) = range.days() {
        days
    } else {
        sessions
            .iter()
            .map(|session| local_day(session.started_at, anchor.timezone()))
            .min()
            .map(|earliest| (anchor.date_naive() - earliest).num_days().max(0) + 1)
            .unwrap_or(60)
    }
}

fn build_activity_stacks(
    sessions: &[PlaybackSession],
    anchor: DateTime<Tz>,
    range: TimeRange,
) -> (Vec<DailyMediaStack>, bool) {
    let span_days = chart_span_days(range, sessions, anchor);
    if range == TimeRange::All && span_days > 180 {
        (build_monthly_stacks(sessions, anchor), true)
    } else {
        (build_daily_stacks(sessions, anchor, span_days), false)
    }
}

fn local_day(at: DateTime<Utc>, zone: Tz) -> NaiveDate {
    at.with_timezone(&zone).date_naive()
}

/// The first moment of a day. Where clocks jump over midnight, the day begins right after the gap.
fn day_start(date: NaiveDate, zone: Tz) -> DateTime<Utc> {
    let midnight = date.and_time(chrono::NaiveTime::MIN);
    (0..=96)
        .find_map(|quarter| {
            zone.from_local_datetime(&(midnight + Duration::minutes(15 * quarter)))
                .earliest()
        })
        .map_or_else(|| midnight.and_utc(), |at| at.with_timezone(&Utc))
}

fn day_bounds(date: NaiveDate, zone: Tz) -> (i64, i64) {
    (
        day_start(date, zone).timestamp(),
        day_start(date + Duration::days(1), zone).timestamp(),
    )
}

fn month_start(date: NaiveDate) -> NaiveDate {
    NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date)
}

fn next_month(date: NaiveDate) -> NaiveDate {
    if date.month() == 12 {
        NaiveDate::from_ymd_opt(date.year() + 1, 1, 1).unwrap_or(date)
    } else {
        NaiveDate::from_ymd_opt(date.year(), date.month() + 1, 1).unwrap_or(date)
    }
}

fn build_monthly_stacks(
    sessions: &[PlaybackSession],
    anchor: DateTime<Tz>,
) -> Vec<DailyMediaStack> {
    let (zone, end_date) = (anchor.timezone(), anchor.date_naive());
    let start = sessions
        .iter()
        .map(|session| month_start(local_day(session.started_at, zone)))
        .min()
        .unwrap_or_else(|| month_start(end_date));
    let end = month_start(end_date);
    let mut map: BTreeMap<NaiveDate, DailyMediaStack> = BTreeMap::new();
    let mut cursor = start;
    while cursor <= end {
        map.insert(
            cursor,
            DailyMediaStack {
                date: cursor,
                movie_secs: 0,
                episode_secs: 0,
                audio_secs: 0,
                other_secs: 0,
                play_count: 0,
            },
        );
        cursor = next_month(cursor);
    }

    for session in sessions {
        let month = month_start(local_day(session.started_at, zone));
        if let Some(entry) = map.get_mut(&month) {
            entry.play_count += 1;
            match session.media_type {
                MediaType::Movie => entry.movie_secs += session.duration_secs,
                MediaType::Episode => entry.episode_secs += session.duration_secs,
                MediaType::Audio => entry.audio_secs += session.duration_secs,
                MediaType::LiveTv | MediaType::Other => entry.other_secs += session.duration_secs,
            }
        }
    }

    map.into_values().collect()
}

fn build_daily_stacks(
    sessions: &[PlaybackSession],
    anchor: DateTime<Tz>,
    num_days: i64,
) -> Vec<DailyMediaStack> {
    let (zone, end_date) = (anchor.timezone(), anchor.date_naive());
    let days = num_days.max(7);
    let mut map: BTreeMap<NaiveDate, DailyMediaStack> = BTreeMap::new();
    for i in (0..days).rev() {
        let d = end_date - Duration::days(i);
        map.insert(
            d,
            DailyMediaStack {
                date: d,
                movie_secs: 0,
                episode_secs: 0,
                audio_secs: 0,
                other_secs: 0,
                play_count: 0,
            },
        );
    }

    for s in sessions {
        let d = local_day(s.started_at, zone);
        if let Some(entry) = map.get_mut(&d) {
            entry.play_count += 1;
            match s.media_type {
                MediaType::Movie => entry.movie_secs += s.duration_secs,
                MediaType::Episode => entry.episode_secs += s.duration_secs,
                MediaType::Audio => entry.audio_secs += s.duration_secs,
                MediaType::LiveTv | MediaType::Other => entry.other_secs += s.duration_secs,
            }
        }
    }

    map.into_values().collect()
}

fn build_time_matrices(sessions: &[PlaybackSession], zone: Tz) -> ([[i64; 24]; 7], [i64; 24]) {
    let mut matrix = [[0i64; 24]; 7];
    let mut clock = [0i64; 24];
    for s in sessions {
        let started = s.started_at.with_timezone(&zone);
        let wd = started.weekday().num_days_from_monday() as usize;
        let hr = started.hour() as usize;
        matrix[wd][hr] += s.duration_secs;
        clock[hr] += s.duration_secs;
    }
    (matrix, clock)
}

fn build_play_method_breakdown(sessions: &[PlaybackSession]) -> Vec<BreakdownBucket> {
    let mut map: HashMap<PlayMethod, (i64, i64)> = HashMap::new();
    for s in sessions {
        let e = map.entry(s.play_method).or_insert((0, 0));
        e.0 += 1;
        e.1 += s.duration_secs;
    }
    [
        PlayMethod::DirectPlay,
        PlayMethod::DirectStream,
        PlayMethod::Transcode,
    ]
    .into_iter()
    .map(|pm| {
        let (cnt, secs) = map.get(&pm).copied().unwrap_or((0, 0));
        BreakdownBucket {
            label: pm.label().to_string(),
            count: cnt,
            duration_secs: secs,
            color: pm.color().to_string(),
        }
    })
    .collect()
}

fn build_media_type_breakdown(sessions: &[PlaybackSession]) -> Vec<BreakdownBucket> {
    let mut map: HashMap<MediaType, (i64, i64)> = HashMap::new();
    for s in sessions {
        let e = map.entry(s.media_type).or_insert((0, 0));
        e.0 += 1;
        e.1 += s.duration_secs;
    }
    [
        MediaType::Episode,
        MediaType::Movie,
        MediaType::Audio,
        MediaType::LiveTv,
    ]
    .into_iter()
    .filter_map(|mt| {
        let (cnt, secs) = map.get(&mt).copied().unwrap_or((0, 0));
        if cnt == 0 && mt == MediaType::LiveTv {
            return None;
        }
        Some(BreakdownBucket {
            label: mt.label().to_string(),
            count: cnt,
            duration_secs: secs,
            color: mt.color().to_string(),
        })
    })
    .collect()
}

fn build_top_breakdown<F>(
    sessions: &[PlaybackSession],
    max_buckets: usize,
    extract: F,
) -> Vec<BreakdownBucket>
where
    F: Fn(&PlaybackSession) -> String,
{
    let mut map: HashMap<String, (i64, i64)> = HashMap::new();
    for s in sessions {
        let key = {
            let raw = extract(s);
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                "Unknown".to_string()
            } else {
                trimmed.to_string()
            }
        };
        let e = map.entry(key).or_insert((0, 0));
        e.0 += 1;
        e.1 += s.duration_secs;
    }

    let mut vec: Vec<(String, i64, i64)> = map.into_iter().map(|(k, (c, d))| (k, c, d)).collect();
    vec.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)));

    if vec.len() > max_buckets {
        let rest = vec.split_off(max_buckets - 1);
        let other_cnt: i64 = rest.iter().map(|r| r.1).sum();
        let other_secs: i64 = rest.iter().map(|r| r.2).sum();
        vec.push(("Other".to_string(), other_cnt, other_secs));
    }

    vec.into_iter()
        .enumerate()
        .map(|(idx, (label, count, duration_secs))| BreakdownBucket {
            label,
            count,
            duration_secs,
            color: PALETTE[idx % PALETTE.len()].to_string(),
        })
        .collect()
}

fn build_top_titles(
    sessions: &[PlaybackSession],
    limit: usize,
) -> (Vec<TopTitleStat>, Vec<TopTitleStat>) {
    struct Acc {
        title: String,
        subtitle: Option<String>,
        media_type: MediaType,
        plays: i64,
        users: BTreeSet<String>,
        secs: i64,
        comp_sum: f64,
    }

    let mut movies: HashMap<String, Acc> = HashMap::new();
    let mut series: HashMap<String, Acc> = HashMap::new();

    for s in sessions {
        match s.media_type {
            MediaType::Movie => {
                let key = s.item_name.to_lowercase();
                let entry = movies.entry(key.clone()).or_insert_with(|| Acc {
                    title: s.item_name.clone(),
                    subtitle: s.resolution.clone(),
                    media_type: MediaType::Movie,
                    plays: 0,
                    users: BTreeSet::new(),
                    secs: 0,
                    comp_sum: 0.0,
                });
                entry.plays += 1;
                entry.users.insert(s.user_id.clone());
                entry.secs += s.duration_secs;
                entry.comp_sum += s.percent_complete;
            }
            MediaType::Episode => {
                let show = s
                    .series_name
                    .as_deref()
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or(&s.item_name);
                let key = show.to_lowercase();
                let entry = series.entry(key).or_insert_with(|| Acc {
                    title: show.to_string(),
                    subtitle: None,
                    media_type: MediaType::Episode,
                    plays: 0,
                    users: BTreeSet::new(),
                    secs: 0,
                    comp_sum: 0.0,
                });
                entry.plays += 1;
                entry.users.insert(s.user_id.clone());
                entry.secs += s.duration_secs;
                entry.comp_sum += s.percent_complete;
            }
            _ => {}
        }
    }

    let finalize = |map: HashMap<String, Acc>| -> Vec<TopTitleStat> {
        let mut list: Vec<TopTitleStat> = map
            .into_iter()
            .map(|(k, a)| TopTitleStat {
                item_key: k,
                title: a.title,
                subtitle: a.subtitle,
                media_type: a.media_type,
                play_count: a.plays,
                unique_users: a.users.len() as i64,
                total_duration_secs: a.secs,
                avg_completion: if a.plays > 0 {
                    a.comp_sum / a.plays as f64
                } else {
                    0.0
                },
            })
            .collect();
        list.sort_by(|a, b| {
            b.total_duration_secs
                .cmp(&a.total_duration_secs)
                .then_with(|| b.play_count.cmp(&a.play_count))
        });
        list.truncate(limit);
        list
    };

    (finalize(movies), finalize(series))
}

/// Ranks titles by how many people watched them, then by plays and watch time.
fn most_popular(titles: &[TopTitleStat], limit: usize) -> Vec<TopTitleStat> {
    let mut list = titles.to_vec();
    list.sort_by(|a, b| {
        (b.unique_users, b.play_count, b.total_duration_secs)
            .cmp(&(a.unique_users, a.play_count, a.total_duration_secs))
            .then_with(|| a.title.cmp(&b.title))
    });
    list.truncate(limit);
    list
}

#[allow(clippy::too_many_arguments)]
fn build_user_directory_row(
    uid: &str,
    username: &str,
    origin: &str,
    is_current_server_user: bool,
    linked_aliases: Vec<String>,
    is_admin: bool,
    fallback_last_seen: Option<DateTime<Utc>>,
    sessions: &[&PlaybackSession],
    anchor: DateTime<Tz>,
) -> UserDirectoryRow {
    let (zone, anchor_date) = (anchor.timezone(), anchor.date_naive());
    let play_count = sessions.len() as i64;
    let total_watch_secs: i64 = sessions.iter().map(|s| s.duration_secs).sum();
    let avg_session_secs = if play_count > 0 {
        total_watch_secs / play_count
    } else {
        0
    };
    let avg_completion_pct = if play_count > 0 {
        sessions.iter().map(|s| s.percent_complete).sum::<f64>() / play_count as f64
    } else {
        0.0
    };
    let recorded = sessions.iter().filter(|s| !s.is_estimated()).count();
    let transcodes = sessions
        .iter()
        .filter(|s| !s.is_estimated() && s.play_method == PlayMethod::Transcode)
        .count();
    let transcode_pct = if recorded > 0 {
        Some((transcodes as f64 / recorded as f64) * 100.0)
    } else {
        // No plays at all is a plain 0%; only estimated plays means the share is unknown.
        sessions.is_empty().then_some(0.0)
    };

    let mut movie_secs = 0i64;
    let mut episode_secs = 0i64;
    let mut audio_secs = 0i64;
    let mut clients: HashMap<&str, i64> = HashMap::new();
    let mut devices: HashMap<&str, i64> = HashMap::new();
    let mut hours = [0i64; 24];
    let mut day_secs: HashMap<NaiveDate, i64> = HashMap::new();

    for s in sessions {
        match s.media_type {
            MediaType::Movie => movie_secs += s.duration_secs,
            MediaType::Episode => episode_secs += s.duration_secs,
            MediaType::Audio => audio_secs += s.duration_secs,
            _ => {}
        }
        if !s.is_estimated() {
            *clients.entry(s.client_name.as_str()).or_insert(0) += s.duration_secs.max(1);
        }
        // Estimated plays do name a device, but only use it when nothing was recorded.
        if recorded == 0 || !s.is_estimated() {
            *devices.entry(s.device_name.as_str()).or_insert(0) += s.duration_secs.max(1);
        }
        hours[s.started_at.with_timezone(&zone).hour() as usize] += s.duration_secs.max(1);
        *day_secs.entry(local_day(s.started_at, zone)).or_insert(0) += s.duration_secs;
    }

    let top_client = clients
        .into_iter()
        .max_by_key(|(_, v)| *v)
        .map(|(k, _)| k.to_string())
        .unwrap_or_else(|| "—".to_string());
    let top_device = devices
        .into_iter()
        .max_by_key(|(_, v)| *v)
        .map(|(k, _)| k.to_string())
        .unwrap_or_else(|| "—".to_string());
    let peak_hour = hours
        .iter()
        .enumerate()
        .max_by_key(|(_, v)| *v)
        .map(|(idx, _)| idx)
        .unwrap_or(20);

    let last_seen = sessions.first().map(|s| s.ended_at).or(fallback_last_seen);
    let last_watched_title = sessions.first().map(|s| {
        if let Some(ref show) = s.series_name
            && !show.is_empty()
        {
            format!("{show} · {}", s.item_name)
        } else {
            s.item_name.clone()
        }
    });

    let sparkline_14d = (0..14)
        .rev()
        .map(|offset| {
            let d = anchor_date - Duration::days(offset);
            day_secs.get(&d).copied().unwrap_or(0) as f64 / 3600.0
        })
        .collect();

    UserDirectoryRow {
        user_id: uid.to_string(),
        username: username.to_string(),
        origin: origin.to_string(),
        is_current_server_user,
        linked_aliases,
        is_admin,
        play_count,
        total_watch_secs,
        avg_session_secs,
        avg_completion_pct,
        transcode_pct,
        movie_secs,
        episode_secs,
        audio_secs,
        top_client,
        top_device,
        peak_hour,
        last_seen,
        last_watched_title,
        sparkline_14d,
    }
}

/// Builds a 24-hour (`00:00`..`24:00`) multi-day Gantt swimlane timeline for a user.
/// Automatically splits sessions that cross midnight across consecutive dates.
fn build_user_swimlanes(
    sessions: &[PlaybackSession],
    anchor: DateTime<Tz>,
    max_days: usize,
) -> Vec<UserSwimlaneDay> {
    let (zone, anchor_date) = (anchor.timezone(), anchor.date_naive());
    let mut by_day: BTreeMap<NaiveDate, (i64, BTreeSet<i64>, Vec<TimelineSegment>)> =
        BTreeMap::new();

    for s in sessions {
        let start = s.started_at.with_timezone(&zone);
        // Ensure visible minimum block width even for short audio tracks
        let effective_end = if s.ended_at > s.started_at {
            s.ended_at.with_timezone(&zone)
        } else {
            start + Duration::seconds(s.duration_secs.max(120))
        };

        let mut cursor = start;
        while cursor < effective_end {
            let day = cursor.date_naive();
            let next_midnight = day_start(day + Duration::days(1), zone).with_timezone(&zone);
            let seg_end = effective_end.min(next_midnight);

            let start_min = cursor.hour() as f64 * 60.0
                + cursor.minute() as f64
                + cursor.second() as f64 / 60.0;
            let mut end_min = if seg_end == next_midnight {
                1440.0
            } else {
                seg_end.hour() as f64 * 60.0
                    + seg_end.minute() as f64
                    + seg_end.second() as f64 / 60.0
            };
            if end_min - start_min < 8.0 {
                end_min = (start_min + 8.0).min(1440.0);
            }

            let seg_secs = (seg_end - cursor)
                .num_seconds()
                .max(1)
                .min(s.duration_secs.max(1));
            let subtitle = match (&s.series_name, s.season_number, s.episode_number) {
                (Some(show), Some(sn), Some(en)) => Some(format!("{show} · S{sn:02}E{en:02}")),
                (Some(show), _, _) if !show.is_empty() => Some(show.clone()),
                _ => None,
            };
            let codec_summary = match (&s.video_codec, &s.resolution) {
                (Some(vc), Some(res)) => format!("{} · {}", vc.to_uppercase(), res),
                (Some(vc), None) => vc.to_uppercase(),
                (None, Some(res)) => res.clone(),
                (None, None) => s
                    .audio_codec
                    .as_deref()
                    .map(str::to_uppercase)
                    .unwrap_or_else(|| s.play_method.label().to_string()),
            };

            let entry = by_day
                .entry(day)
                .or_insert_with(|| (0, BTreeSet::new(), Vec::new()));
            entry.0 += seg_secs;
            entry.1.insert(s.id);
            entry.2.push(TimelineSegment {
                session_id: s.id,
                start_minute_of_day: start_min,
                end_minute_of_day: end_min,
                title: s.item_name.clone(),
                subtitle,
                media_title: s
                    .series_name
                    .as_deref()
                    .filter(|show| !show.is_empty())
                    .unwrap_or(&s.item_name)
                    .to_string(),
                media_type: s.media_type,
                play_method: s.play_method,
                duration_secs: s.duration_secs,
                percent_complete: s.percent_complete,
                client_name: s.client_name.clone(),
                device_name: s.device_name.clone(),
                codec_summary,
                bitrate_kbps: s.bitrate_kbps,
                source_badge: s.source_badge().to_string(),
                started_label: start.format("%H:%M").to_string(),
                ended_label: effective_end.format("%H:%M").to_string(),
            });

            cursor = seg_end;
            // Guard against corrupt multi-week session spans
            if (cursor - start) > Duration::hours(36) {
                break;
            }
        }
    }

    // If user has fewer active days than 10, fill recent calendar days so timeline grid looks cohesive
    if by_day.len() < 10 {
        for offset in 0..10 {
            let d = anchor_date - Duration::days(offset);
            by_day
                .entry(d)
                .or_insert_with(|| (0, BTreeSet::new(), Vec::new()));
        }
    }

    let mut days: Vec<UserSwimlaneDay> = by_day
        .into_iter()
        .rev()
        .take(max_days)
        .map(|(date, (total_watch_secs, ids, mut segments))| {
            segments.sort_by(|a, b| {
                a.start_minute_of_day
                    .partial_cmp(&b.start_minute_of_day)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            UserSwimlaneDay {
                date,
                total_watch_secs,
                session_count: ids.len() as i64,
                segments,
            }
        })
        .collect();

    days.sort_by_key(|a| std::cmp::Reverse(a.date));
    days
}

fn detect_binge_chains(sessions: &[PlaybackSession], zone: Tz) -> Vec<BingeChain> {
    let mut grouped: BTreeMap<(NaiveDate, String), Vec<&PlaybackSession>> = BTreeMap::new();
    for s in sessions {
        if s.media_type == MediaType::Episode
            && let Some(ref show) = s.series_name
            && !show.trim().is_empty()
        {
            grouped
                .entry((local_day(s.started_at, zone), show.clone()))
                .or_default()
                .push(s);
        }
    }

    let mut chains = Vec::new();
    for ((date, series_name), mut eps) in grouped {
        if eps.len() >= 3 {
            eps.sort_by_key(|e| e.started_at);
            let total_duration_secs: i64 = eps.iter().map(|e| e.duration_secs).sum();
            let fmt_ep = |e: &PlaybackSession| match (e.season_number, e.episode_number) {
                (Some(sn), Some(en)) => format!("S{sn:02}E{en:02} {}", e.item_name),
                _ => e.item_name.clone(),
            };
            chains.push(BingeChain {
                series_name,
                date,
                episode_count: eps.len(),
                total_duration_secs,
                first_episode: fmt_ep(eps[0]),
                last_episode: fmt_ep(eps[eps.len() - 1]),
            });
        }
    }

    chains.sort_by(|a, b| {
        b.episode_count
            .cmp(&a.episode_count)
            .then_with(|| b.date.cmp(&a.date))
    });
    chains.truncate(8);
    chains
}

fn compute_streaks(calendar_days: &[(NaiveDate, i64)]) -> (i64, i64) {
    let mut longest = 0i64;
    let mut running = 0i64;
    for (_, secs) in calendar_days {
        if *secs >= 300 {
            running += 1;
            longest = longest.max(running);
        } else {
            running = 0;
        }
    }

    // Current streak walking backward from latest day (allowing today to be 0 if yesterday was active)
    let mut current = 0i64;
    for (idx, (_, secs)) in calendar_days.iter().rev().enumerate() {
        if *secs >= 300 {
            current += 1;
        } else if idx == 0 {
            continue;
        } else {
            break;
        }
    }
    (current, longest)
}

/// Reconstructs historical concurrency and bandwidth time-series directly from session intervals!
/// Works seamlessly on live Jellyfin/Ferrofin sessions AND imported Jellystat / Tautulli archives.
fn compute_concurrency_curve(
    sessions: &[PlaybackSession],
    anchor: DateTime<Tz>,
    range: TimeRange,
) -> (Vec<ConcurrencyPoint>, i64, f64) {
    // Exact sweep-line peak concurrency across all sessions in range
    let mut events: Vec<(i64, i64, i64, f64)> = Vec::with_capacity(sessions.len() * 2);
    for s in sessions {
        let start = s.started_at.timestamp();
        let end = s.ended_at.timestamp().max(start + s.duration_secs.max(60));
        let is_tc = i64::from(s.play_method == PlayMethod::Transcode);
        let mbps = s.bitrate_kbps.unwrap_or(match s.media_type {
            MediaType::Movie => 14_500,
            MediaType::Episode => 8_200,
            MediaType::Audio => 900,
            _ => 6_000,
        }) as f64
            / 1000.0;
        events.push((start, 1, is_tc, mbps));
        events.push((end, -1, -is_tc, -mbps));
    }
    events.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut cur_streams = 0i64;
    let mut peak_streams = 0i64;
    let mut cur_mbps = 0.0f64;
    let mut peak_mbps = 0.0f64;

    for (_, ds, _, dm) in &events {
        cur_streams += *ds;
        cur_mbps = (cur_mbps + *dm).max(0.0);
        peak_streams = peak_streams.max(cur_streams);
        peak_mbps = peak_mbps.max(cur_mbps);
    }

    // Build 36 evenly-spaced buckets across the active chart window showing peak concurrent streams & Mbps per bucket
    let num_buckets = 36usize;
    let span_secs = match range {
        TimeRange::Days7 => 7 * 86_400,
        TimeRange::Days30 => 30 * 86_400,
        TimeRange::Days90 => 90 * 86_400,
        TimeRange::Days365 => 365 * 86_400,
        TimeRange::All => sessions
            .iter()
            .map(|session| session.started_at.timestamp())
            .min()
            .map(|earliest| (anchor.timestamp() - earliest).max(86_400))
            .unwrap_or(90 * 86_400),
    };
    let bucket_secs = (span_secs / num_buckets as i64).max(3600);
    let end_ep = anchor.timestamp();
    let start_ep = end_ep - bucket_secs * (num_buckets as i64);

    let mut points = Vec::with_capacity(num_buckets);
    for b in 0..num_buckets {
        let b_start = start_ep + (b as i64) * bucket_secs;
        let b_end = b_start + bucket_secs;

        // Sweep overlapping sessions inside [b_start, b_end] to find true peak concurrency in that bucket
        let mut sub_events: Vec<(i64, i64, i64, f64)> = Vec::new();
        for s in sessions {
            let s0 = s.started_at.timestamp();
            let s1 = s.ended_at.timestamp().max(s0 + s.duration_secs.max(60));
            if s1 <= b_start || s0 >= b_end {
                continue;
            }
            let c0 = s0.max(b_start);
            let c1 = s1.min(b_end);
            let is_tc = i64::from(s.play_method == PlayMethod::Transcode);
            let mbps = s.bitrate_kbps.unwrap_or(match s.media_type {
                MediaType::Movie => 14_500,
                MediaType::Episode => 8_200,
                MediaType::Audio => 900,
                _ => 6_000,
            }) as f64
                / 1000.0;
            sub_events.push((c0, 1, is_tc, mbps));
            sub_events.push((c1, -1, -is_tc, -mbps));
        }
        sub_events.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let mut cs = 0i64;
        let mut ctc = 0i64;
        let mut cm = 0.0f64;
        let mut max_s = 0i64;
        let mut max_tc = 0i64;
        let mut max_m = 0.0f64;
        for (_, ds, dtc, dm) in sub_events {
            cs += ds;
            ctc += dtc;
            cm = (cm + dm).max(0.0);
            max_s = max_s.max(cs);
            max_tc = max_tc.max(ctc);
            max_m = max_m.max(cm);
        }

        let ts = anchor
            .timezone()
            .timestamp_opt(b_start + bucket_secs / 2, 0)
            .single()
            .unwrap_or(anchor);
        let label = if range == TimeRange::Days7 {
            ts.format("%b %d %H:00").to_string()
        } else {
            ts.format("%b %d").to_string()
        };

        points.push(ConcurrencyPoint {
            label,
            date: ts.date_naive(),
            timestamp: ts.with_timezone(&Utc),
            total_streams: max_s,
            transcode_streams: max_tc,
            total_mbps: (max_m * 10.0).round() / 10.0,
        });
    }

    (points, peak_streams, (peak_mbps * 10.0).round() / 10.0)
}

pub fn is_lan_ip(ip_opt: Option<&str>) -> bool {
    let Some(raw) = ip_opt else {
        return true;
    };
    let ip = raw.trim().trim_start_matches("::ffff:");
    if ip.is_empty()
        || ip == "127.0.0.1"
        || ip == "::1"
        || ip.eq_ignore_ascii_case("localhost")
        || ip.starts_with("10.")
        || ip.starts_with("192.168.")
        || ip.starts_with("100.64.")
        || ip.starts_with("fd")
        || ip.starts_with("fe80:")
    {
        return true;
    }
    if let Some(rest) = ip.strip_prefix("172.")
        && let Some((second, _)) = rest.split_once('.')
        && let Ok(oct) = second.parse::<u8>()
        && (16..=31).contains(&oct)
    {
        return true;
    }
    false
}

fn build_completion_funnel(sessions: &[PlaybackSession]) -> Vec<BreakdownBucket> {
    let mut tiers = [
        ("85–100% Completed", 0i64, 0i64, "#10b981"),
        ("50–84% Partial Watch", 0i64, 0i64, "#22d3ee"),
        ("25–49% Mid Drop-Off", 0i64, 0i64, "#f59e0b"),
        ("0–24% Early Abandon", 0i64, 0i64, "#f43f5e"),
    ];
    for s in sessions {
        let idx = if s.percent_complete >= 85.0 {
            0
        } else if s.percent_complete >= 50.0 {
            1
        } else if s.percent_complete >= 25.0 {
            2
        } else {
            3
        };
        tiers[idx].1 += 1;
        tiers[idx].2 += s.duration_secs;
    }
    tiers
        .into_iter()
        .map(|(l, c, d, col)| BreakdownBucket {
            label: l.to_string(),
            count: c,
            duration_secs: d,
            color: col.to_string(),
        })
        .collect()
}

fn build_bitrate_tiers(sessions: &[PlaybackSession]) -> Vec<BreakdownBucket> {
    let mut tiers = [
        ("35+ Mbps (4K Remux)", 0i64, 0i64, "#a78bfa"),
        ("15–35 Mbps (4K HDR / High)", 0i64, 0i64, "#22d3ee"),
        ("6–15 Mbps (1080p Standard)", 0i64, 0i64, "#38bdf8"),
        ("2–6 Mbps (720p / Mobile)", 0i64, 0i64, "#f59e0b"),
        ("< 2 Mbps (Audio / Low)", 0i64, 0i64, "#10b981"),
    ];
    for s in sessions {
        let kbps = s.bitrate_kbps.unwrap_or(match s.media_type {
            MediaType::Movie => 14_500,
            MediaType::Episode => 8_200,
            MediaType::Audio => 900,
            _ => 5_000,
        });
        let idx = if kbps >= 35_000 {
            0
        } else if kbps >= 15_000 {
            1
        } else if kbps >= 6_000 {
            2
        } else if kbps >= 2_000 {
            3
        } else {
            4
        };
        tiers[idx].1 += 1;
        tiers[idx].2 += s.duration_secs;
    }
    tiers
        .into_iter()
        .map(|(l, c, d, col)| BreakdownBucket {
            label: l.to_string(),
            count: c,
            duration_secs: d,
            color: col.to_string(),
        })
        .collect()
}

fn build_transcode_culprits<F>(
    sessions: &[PlaybackSession],
    limit: usize,
    extract: F,
) -> Vec<TranscodeCulpritRow>
where
    F: Fn(&PlaybackSession) -> String,
{
    struct Acc {
        total: i64,
        tc: i64,
        ds: i64,
        dp: i64,
        secs: i64,
    }
    let mut map: HashMap<String, Acc> = HashMap::new();
    for s in sessions {
        let key = extract(s);
        let acc = map.entry(key).or_insert(Acc {
            total: 0,
            tc: 0,
            ds: 0,
            dp: 0,
            secs: 0,
        });
        acc.total += 1;
        acc.secs += s.duration_secs;
        match s.play_method {
            PlayMethod::Transcode => acc.tc += 1,
            PlayMethod::DirectStream => acc.ds += 1,
            PlayMethod::DirectPlay => acc.dp += 1,
        }
    }

    let mut rows: Vec<TranscodeCulpritRow> = map
        .into_iter()
        .map(|(label, a)| TranscodeCulpritRow {
            label,
            total_plays: a.total,
            transcode_plays: a.tc,
            direct_stream_plays: a.ds,
            direct_play_plays: a.dp,
            transcode_pct: if a.total > 0 {
                (a.tc as f64 / a.total as f64) * 100.0
            } else {
                0.0
            },
            total_watch_secs: a.secs,
        })
        .collect();
    rows.sort_by(|a, b| {
        b.transcode_plays
            .cmp(&a.transcode_plays)
            .then_with(|| b.total_plays.cmp(&a.total_plays))
    });
    rows.truncate(limit);
    rows
}

fn build_endpoint_audit(
    sessions: &[PlaybackSession],
    limit: usize,
) -> (Vec<BreakdownBucket>, Vec<EndpointAuditRow>) {
    let mut lan_cnt = 0i64;
    let mut lan_secs = 0i64;
    let mut wan_cnt = 0i64;
    let mut wan_secs = 0i64;

    struct EpAcc {
        is_lan: bool,
        plays: i64,
        secs: i64,
        tc: i64,
        bytes: f64,
        users: BTreeSet<String>,
        devices: HashMap<String, i64>,
        last_seen: DateTime<Utc>,
    }
    let mut by_ip: HashMap<String, EpAcc> = HashMap::new();

    for s in sessions {
        let ip = s
            .ip_address
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or("Local / Unrecorded")
            .trim()
            .to_string();
        let is_lan = is_lan_ip(Some(&ip));
        if is_lan {
            lan_cnt += 1;
            lan_secs += s.duration_secs;
        } else {
            wan_cnt += 1;
            wan_secs += s.duration_secs;
        }

        let kbps = s.bitrate_kbps.unwrap_or(8_000) as f64;
        let est_b = (kbps * 1000.0 / 8.0) * (s.duration_secs.max(0) as f64);

        let entry = by_ip.entry(ip).or_insert_with(|| EpAcc {
            is_lan,
            plays: 0,
            secs: 0,
            tc: 0,
            bytes: 0.0,
            users: BTreeSet::new(),
            devices: HashMap::new(),
            last_seen: s.ended_at,
        });
        entry.plays += 1;
        entry.secs += s.duration_secs;
        if s.play_method == PlayMethod::Transcode {
            entry.tc += 1;
        }
        entry.bytes += est_b;
        entry.users.insert(s.username.clone());
        *entry.devices.entry(s.device_name.clone()).or_insert(0) += 1;
        if s.ended_at > entry.last_seen {
            entry.last_seen = s.ended_at;
        }
    }

    let split = vec![
        BreakdownBucket {
            label: "Local Network (LAN)".to_string(),
            count: lan_cnt,
            duration_secs: lan_secs,
            color: "#10b981".to_string(),
        },
        BreakdownBucket {
            label: "Remote / WAN".to_string(),
            count: wan_cnt,
            duration_secs: wan_secs,
            color: "#38bdf8".to_string(),
        },
    ];

    let mut rows: Vec<EndpointAuditRow> = by_ip
        .into_iter()
        .map(|(ip_address, a)| {
            let primary_device = a
                .devices
                .into_iter()
                .max_by_key(|(_, c)| *c)
                .map(|(d, _)| d)
                .unwrap_or_else(|| "Device".to_string());
            EndpointAuditRow {
                ip_address,
                is_lan: a.is_lan,
                play_count: a.plays,
                total_watch_secs: a.secs,
                est_data_gb: a.bytes / 1_073_741_824.0,
                transcode_pct: (a.tc as f64 / a.plays.max(1) as f64) * 100.0,
                users: a.users.into_iter().collect(),
                primary_device,
                last_seen: a.last_seen,
            }
        })
        .collect();
    rows.sort_by_key(|a| std::cmp::Reverse(a.total_watch_secs));
    rows.truncate(limit);

    (split, rows)
}
