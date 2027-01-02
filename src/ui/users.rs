use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use maud::{Markup, PreEscaped, html};

use crate::charts::{
    ChartScope, fmt_duration_short, fmt_hours_decimal, render_calendar_heatmap, render_donut_chart,
    render_horizontal_bars, render_polar_clock_24h, render_sparkline,
    render_stacked_media_timeline, render_user_swimlane_timeline, render_weekday_hour_heatmap,
};
use crate::models::{
    ConcurrentStreams, IdentityPatchbayData, MediaType, PlaybackSession, TimeRange,
    UserDetailAnalytics, UserDirectoryRow, UserPageLayout,
};
use crate::preferences::Preferences;
use crate::ui::layout::{fmt_int, share};
use crate::ui::overview::{genre_donut, layout_dialog, play_method_pill, poster, url_enc};

/// Transcode share of recorded plays, or a dash when only estimated plays exist.
pub(crate) fn transcode_pill(pct: Option<f64>) -> Markup {
    let Some(pct) = pct else {
        return html! {
            span class="pill pill-slate" title="Estimated plays have no recorded play method" { "—" }
        };
    };
    let class = if pct > 40.0 {
        "pill pill-rose"
    } else if pct > 15.0 {
        "pill pill-amber"
    } else {
        "pill pill-emerald"
    };
    html! { span class=(class) { (format!("{pct:.0}%")) } }
}

pub fn render_users_directory(users: &[UserDirectoryRow], range: TimeRange, zone: Tz) -> Markup {
    let (assigned, unassigned): (Vec<_>, Vec<_>) =
        users.iter().partition(|u| u.is_current_server_user);
    // Before any current user exists, collapsing would leave the directory empty.
    let expand_unassigned = assigned.is_empty();

    html! {
        // Users Comparison Matrix
        section class="panel" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Directory (" (users.len()) ")" }
                    div class="panel-sub" { "Select a viewer to see their data and preferences." }
                }
                input type="text" placeholder="Filter users, devices, titles..." data-quick-filter="users-table" style="width:230px;";
            }
            div class="panel-body-tight table-scroll" {
                table class="data-table" id="users-table" {
                    thead {
                        tr {
                            th { "User / Origin" }
                            th { "Watch Hours" }
                            th { "Sessions" }
                            th { "Avg Session" }
                            th { "Avg Completion" }
                            th { "Media Mix" }
                            th { "Transcode" }
                            th title=(crate::ui::layout::zone_label(zone)) { "Peak Hour" }
                            th { "Top Client & Device" }
                            th { "14d Activity" }

                        }
                    }
                    tbody {
                        @for u in &assigned { (render_directory_row(u, range)) }
                    }
                    @if !unassigned.is_empty() {
                        tbody {
                            tr class="group-toggle-row" {
                                td colspan="10" {
                                    button type="button" class="group-toggle" data-group-toggle="unassigned-users" aria-controls="unassigned-users" aria-expanded=(expand_unassigned) {
                                        "Unassigned users (" (unassigned.len()) ")"
                                    }
                                }
                            }
                        }
                        tbody id="unassigned-users" hidden[!expand_unassigned] {
                            @for u in &unassigned { (render_directory_row(u, range)) }
                        }
                    }
                }
            }
        }
    }
}

fn render_directory_row(u: &UserDirectoryRow, range: TimeRange) -> Markup {
    html! {
        @let tot = (u.movie_secs + u.episode_secs + u.audio_secs).max(1) as f64;
        tr {
            td {
                div style="display:flex; align-items:center; gap:7px; flex-wrap:wrap;" {
                    a class="row-link" href=(format!("/users/{}?range={}", url_enc(&u.user_id), range.code())) {
                        (u.username)
                    }
                    @if u.is_admin {
                        span class="pill pill-violet" { "ADMIN" }
                    }
                    span class=(origin_pill_cls(&u.origin, u.is_current_server_user)) {
                        (origin_short_label(&u.origin, u.is_current_server_user))
                    }
                }
                @if !u.linked_aliases.is_empty() {
                    div style="font-size:12px; color:var(--cyan); margin-top:2px;" class="mono" {
                        "Unified: " (u.linked_aliases.join(" + "))
                    }
                }
            }
            td class="mono" { strong { (fmt_duration_short(u.total_watch_secs)) } }
            td class="mono" { (fmt_int(u.play_count)) }
            td class="mono" { (fmt_duration_short(u.avg_session_secs)) }
            td class="mono" { (format!("{:.0}%", u.avg_completion_pct)) }
            td {
                div class="split-mini" title=(format!("TV: {} · Movies: {} · Audio: {}", fmt_duration_short(u.episode_secs), fmt_duration_short(u.movie_secs), fmt_duration_short(u.audio_secs))) {
                    div style=(format!("width:{:.1}%; background:{}", (u.episode_secs as f64 / tot) * 100.0, crate::charts::themed(MediaType::Episode.color()))) {}
                    div style=(format!("width:{:.1}%; background:{}", (u.movie_secs as f64 / tot) * 100.0, crate::charts::themed(MediaType::Movie.color()))) {}
                    div style=(format!("width:{:.1}%; background:{}", (u.audio_secs as f64 / tot) * 100.0, crate::charts::themed(MediaType::Audio.color()))) {}
                }
            }
            td class="mono" {
                (transcode_pill(u.transcode_pct))
            }
            td class="mono" { (format!("{:02}:00", u.peak_hour)) }
            td style="color:var(--text-muted);" { (u.top_client) " · " (u.top_device) }
            td { (render_sparkline(&u.sparkline_14d, 94, 24)) }

        }
    }
}

/// Imported accounts that are neither current users nor matched to one.
pub fn unassigned_account_count(patchbay: &IdentityPatchbayData) -> usize {
    patchbay
        .columns
        .iter()
        .filter(|c| !c.is_target_column)
        .flat_map(|c| &c.nodes)
        .filter(|n| n.merged_into.is_none())
        .count()
}

pub fn render_identity_patchbay(patchbay: &IdentityPatchbayData, redirect_to: &str) -> Markup {
    // Separate import source columns from the right-hand target Current Users column
    let import_cols: Vec<_> = patchbay
        .columns
        .iter()
        .filter(|c| !c.is_target_column)
        .collect();
    let target_col = patchbay.columns.iter().find(|c| c.is_target_column);

    // Cards nest under the account they were linked to directly, when it is on the board
    let current_ids: std::collections::HashSet<&str> = target_col
        .iter()
        .flat_map(|c| &c.nodes)
        .map(|n| n.user_id.as_str())
        .collect();

    let initial_links_json = serde_json::to_string(
        &patchbay
            .active_links
            .iter()
            .map(|l| {
                serde_json::json!({
                    "source": l.source_user_id,
                    "target": if current_ids.contains(l.parent_user_id.as_str()) {
                        &l.parent_user_id
                    } else {
                        &l.target_user_id
                    },
                })
            })
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".to_string());

    let suggestions_json = serde_json::to_string(
        &import_cols
            .iter()
            .flat_map(|c| c.nodes.iter())
            .filter_map(|n| {
                if n.merged_into.is_none()
                    && let Some(ref tgt) = n.suggested_target_id
                {
                    Some(serde_json::json!({
                        "source": n.user_id,
                        "target": tgt,
                    }))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".to_string());

    let has_suggestions = import_cols
        .iter()
        .flat_map(|c| c.nodes.iter())
        .any(|n| n.merged_into.is_none() && n.suggested_target_id.is_some());

    // Build lookup of target names for suggestion hint pills on source cards
    let mut target_names = std::collections::HashMap::<&str, &str>::new();
    if let Some(tc) = target_col {
        for tn in &tc.nodes {
            target_names.insert(tn.user_id.as_str(), tn.display_name.as_str());
        }
    }

    html! {
        section class="panel" id="dnd-merger-panel" {
            div class="panel-head" style="flex-wrap:wrap; gap:12px;" {
                div {
                    h2 class="panel-title" {
                        "Match and combine accounts"
                    }
                    div class="panel-sub" {
                        "Drag an account onto a current user, or select one and then the other. Current users can be nested too, such as one person's Jellyfin and Plex accounts. The outer account keeps its name. Review changes before saving."
                    }
                }

                div class="patchbay-toolbar" {
                    input type="text" id="dnd-card-filter" placeholder="Filter user cards..." style="width:155px; padding:5px 9px; font-size:12px;";

                    form method="post" action="/api/v1/users/create" style="display:inline-flex; gap:6px; align-items:center;" {
                        input type="hidden" name="redirect_to" value=(redirect_to);
                        input type="text" name="username" placeholder="+ New current user..." required style="width:145px; padding:5px 8px; font-size:12px;";
                        button type="submit" class="btn btn-sm" { "Add" }
                    }

                    @if has_suggestions {
                        button type="button" id="dnd-auto-suggest-btn" class="btn btn-sm" style="border-color:var(--cyan); color:var(--cyan);" {
                            "Apply suggestions"
                        }
                    }

                    button type="button" id="dnd-reset-btn" class="btn btn-sm" hidden {
                        "↺ Reset"
                    }

                    form id="dnd-commit-form" method="post" action="/api/v1/users/batch-links" style="display:inline-flex;" {
                        input type="hidden" name="redirect_to" value=(redirect_to);
                        input type="hidden" id="dnd-changes-input" name="changes_json" value="{}";
                        button type="submit" id="dnd-apply-btn" class="btn btn-primary btn-sm" disabled {
                            "Save matches (0)"
                        }
                    }
                }
            }

            div class="panel-body" style="padding:14px 16px; display:flex; flex-direction:column; gap:12px;" {
                div id="dnd-board"
                    class="dnd-board"
                    data-initial-links=(initial_links_json)
                    data-suggestions=(suggestions_json) {

                    // LEFT SIDE: Columns of Unassigned Imported Accounts (one column per Import / Past Server)
                    div class="dnd-imports-area" {
                        @if import_cols.is_empty() {
                            div class="dnd-import-col" {
                                div class="patch-col-head" {
                                    span class="patch-col-title" { "Imported Accounts Pool" }
                                    div class="patch-col-sub mono" { "Jellystat & Tautulli / Plex" }
                                }
                                div class="empty-mini" style="padding:26px 14px;" {
                                    "No imported accounts yet. Upload a Jellystat or Tautulli backup above and each import's user cards will appear here ready to drag into Current Users."
                                }
                            }
                        } @else {
                            @for (c_idx, col) in import_cols.iter().enumerate() {
                                div class="dnd-import-col" data-home-col=(col.column_id) {
                                    div class="patch-col-head" {
                                        div style="display:flex; justify-content:space-between; align-items:center; gap:6px;" {
                                            span class="patch-col-title" { (col.title) }
                                            span class=(format!("pill pill-{}", col.badge_style)) data-unassigned-count=(col.column_id) {
                                                "IMPORT " (c_idx + 1)
                                            }
                                        }
                                        div class="patch-col-sub mono" {
                                            (col.subtitle) " · Drop here to unmerge"
                                        }
                                    }

                                    div class="dnd-pool-list" data-pool-id=(col.column_id) {
                                        @for node in &col.nodes {
                                            @let sug_name = node.suggested_target_id.as_deref().and_then(|id| target_names.get(id)).copied();
                                            div class="dnd-account-card"
                                                draggable="true"
                                                data-source-id=(node.user_id)
                                                data-home-pool=(col.column_id)
                                                data-display-name=(node.display_name)
                                                data-origin=(node.origin_badge)
                                                data-plays=(node.raw_session_count)
                                                data-duration=(fmt_duration_short(node.raw_watch_secs)) {

                                                div class="dnd-card-main" {
                                                    span class="dnd-grip" title="Drag card onto a Current User" { "⠿" }
                                                    div class="dnd-card-info" {
                                                        div class="dnd-card-title-row" {
                                                            span class="dnd-card-name" { (node.display_name) }
                                                            @if node.raw_username != node.display_name {
                                                                span class="patch-node-handle mono" { "@" (node.raw_username) }
                                                            }
                                                            span class="dnd-card-origin mono" { (node.origin_badge) }
                                                        }
                                                        div class="dnd-card-stats mono" {
                                                            span { (node.raw_session_count) " plays · " (fmt_duration_short(node.raw_watch_secs)) }
                                                            @if let Some(sname) = sug_name {
                                                                span class="dnd-sug-hint" { "Suggested → " (sname) }
                                                            }
                                                        }
                                                    }
                                                    button type="button" class="dnd-undock-btn" title="Remove from this user and return to import column" { "×" }
                                                }

                                                form method="post" action="/api/v1/users/promote" class="promote-inline-form dnd-promote-wrap" {
                                                    input type="hidden" name="user_id" value=(node.user_id);
                                                    input type="hidden" name="redirect_to" value=(redirect_to);
                                                    button type="submit" class="promote-btn" title="Promote this account into its own Current User bucket" {
                                                        "Make current"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // RIGHT SIDE: Current Server Users Drop-Zone Card Grid
                    div class="dnd-targets-area" {
                        @if let Some(tc) = target_col {
                            div class="dnd-targets-panel" {
                                div class="patch-col-head" {
                                    div style="display:flex; justify-content:space-between; align-items:center; gap:8px;" {
                                        span class="patch-col-title" { (tc.title) "" }
                                        span class="pill pill-cyan" { (tc.nodes.iter().filter(|n| n.merged_into.is_none()).count()) " CURRENT USERS" }
                                    }
                                    div class="patch-col-sub mono" { (tc.subtitle) }
                                }

                                @if tc.nodes.is_empty() {
                                    div class="empty-mini" style="padding:28px 16px;" {
                                        "No current server users yet — sync your media server, add a current user above, or click '★ Make Current' on an imported card."
                                    }
                                } @else {
                                    div class="dnd-targets-grid" {
                                        @for tgt in &tc.nodes {
                                            @let (plays, secs) = if tgt.merged_into.is_some() {
                                                (tgt.raw_session_count, tgt.raw_watch_secs)
                                            } else {
                                                (tgt.unified_session_count, tgt.unified_watch_secs)
                                            };
                                            div class="dnd-target-bucket" draggable="true"
                                                data-target-id=(tgt.user_id)
                                                data-target-name=(tgt.display_name) {
                                                div class="dnd-bucket-head" {
                                                    div style="display:flex; align-items:center; gap:7px; min-width:0;" {
                                                        span class="dnd-grip" title="Drag onto another user to combine them" { "⠿" }
                                                        a class="row-link" draggable="false" href=(format!("/users/{}", url_enc(&tgt.user_id))) style="overflow:hidden; text-overflow:ellipsis; white-space:nowrap;" {
                                                            (tgt.display_name)
                                                        }
                                                        span class="dnd-card-origin mono" { (tgt.origin_badge) }
                                                    }
                                                    span class="mono" style="font-size:12px; color:var(--text-dim); flex-shrink:0;" {
                                                        (plays) "p · " (fmt_duration_short(secs))
                                                    }
                                                    button type="button" class="dnd-undock-btn" title="Separate from this user" aria-label=(format!("Separate {}", tgt.display_name)) { "×" }
                                                }

                                                div class="dnd-bucket-tray" data-tray-for=(tgt.user_id) {
                                                    div class="dnd-empty-slot mono" {
                                                        "+ Drop accounts here"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A viewer's data page (`/users/{id}`)
pub fn render_user_detail(
    detail: &UserDetailAnalytics,
    is_admin_view: bool,
    layout: Option<&UserPageLayout>,
    zone: Tz,
) -> Markup {
    let u = &detail.summary;

    html! {
        // User Profile Header Banner + Linked Identities
        section class="panel" {
            div class="panel-body" style="display:flex; justify-content:space-between; align-items:center; gap:16px; flex-wrap:wrap;" {
                div style="display:flex; flex-direction:column; gap:6px;" {
                    div style="display:flex; align-items:center; gap:9px; flex-wrap:wrap;" {
                        @if is_admin_view {
                            a href=(format!("/users?range={}", detail.range.code())) class="btn btn-sm" { "← Users" }
                        }
                        h2 style="font-size:19px; font-weight:600;" { (detail.user.display_name()) }
                        span class=(origin_pill_cls(&detail.user.origin, detail.user.is_current_server_user)) {
                            (detail.user.origin_badge())
                        }
                        @if detail.user.is_admin {
                            span class="pill pill-violet" { "ADMIN" }
                        }
                        span class="pill pill-emerald" {
                            "🔥 " (detail.current_streak_days) "d streak (Best: " (detail.longest_streak_days) "d)"
                        }
                    }
                    @if !detail.linked_identities.is_empty() {
                        div style="display:flex; align-items:center; gap:6px; flex-wrap:wrap; font-size:12px; color:var(--text-muted);" {
                            span class="mono" style="color:var(--cyan);" { "Unified History:" }
                            @for link in &detail.linked_identities {
                                span class="pill pill-slate" {
                                    (link.source_username) " · " (link.source_origin) " (" (link.linked_sessions) " plays)"
                                }
                            }
                        }
                    }
                }
                @if is_admin_view {
                    button type="button" id="customize" class="btn" aria-haspopup="dialog" hidden { "Customize" }
                }
            }
        }
        @if is_admin_view { (layout_dialog(true)) }
        p id="settings-status" role="status" hidden {}

        div id="home-panels" data-save-url="/api/v1/users/layout" data-compact="stats timeline sessions"
            data-layout=(serde_json::to_string(&layout).unwrap_or_else(|_| "null".into())) {
        // 6 User KPI Cards
        section data-widget="stats" data-name="Key numbers" class="kpi-grid" {
            div class="kpi-card" {
                div class="kpi-top" { span class="kpi-label" { "User Watch Time" } }
                div class="kpi-mid" {
                    div class="kpi-val mono" { (fmt_hours_decimal(u.total_watch_secs)) }
                    (render_sparkline(&u.sparkline_14d, 84, 26))
                }
                div class="kpi-foot mono" {
                    span { (fmt_duration_short(u.total_watch_secs)) }
                    span { (format!("Avg {} / play", fmt_duration_short(u.avg_session_secs))) }
                }
            }
            div class="kpi-card" {
                div class="kpi-top" { span class="kpi-label" { "Sessions & Titles" } }
                div class="kpi-mid" { div class="kpi-val mono" { (fmt_int(u.play_count)) " plays" } }
                div class="kpi-foot mono" {
                    span { (detail.unique_titles_watched) " unique titles" }
                    span { (format!("{:.0}% avg completion", u.avg_completion_pct)) }
                }
            }
            div class="kpi-card" {
                div class="kpi-top" { span class="kpi-label" { "Stream Efficiency" } }
                div class="kpi-mid" {
                    div class="kpi-val mono" { (u.transcode_pct.map_or_else(|| "Not recorded".to_string(), |p| format!("{:.0}% Direct", 100.0 - p))) }
                }
                div class="kpi-foot mono" {
                    span { (u.transcode_pct.map_or_else(|| "Estimated plays only".to_string(), |p| format!("{p:.1}% transcoded"))) }
                    span { (format!("{:.1} GB est. data", detail.total_data_gb)) }
                }
            }
            div class="kpi-card" {
                div class="kpi-top" { span class="kpi-label" { "Circadian Peak" } }
                div class="kpi-mid" { div class="kpi-val mono" { (format!("{:02}:00 local", u.peak_hour)) } }
                div class="kpi-foot mono" {
                    span { "Paused: " (fmt_duration_short(detail.total_paused_secs)) }
                    span { (u.top_client) }
                }
            }
        }

        // 24-Hour (00:00 -> 24:00) Multi-Day Swimlane / Gantt Playback Timeline!
        section data-widget="timeline" class="panel" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Playback timeline" }
                    div class="panel-sub" { "Exact chronological start→end playback blocks across the 24-hour clock (" (crate::ui::layout::zone_label(zone)) "). Heavier border = Transcode" }
                }
                div class="chart-legend-inline mono" {
                    span { span class="swatch-dot" style=(format!("background:{}", crate::charts::themed(MediaType::Episode.color()))) {} "Episode" }
                    span { span class="swatch-dot" style=(format!("background:{}", crate::charts::themed(MediaType::Movie.color()))) {} "Movie" }
                    span { span class="swatch-dot" style=(format!("background:{}", crate::charts::themed(MediaType::Audio.color()))) {} "Audio" }
                    span style="color:var(--rose);" { "□ Transcode" }
                    span style="color:var(--amber);" { "□ Direct Stream" }
                    div class="range-group" style="margin-left:6px;" {
                        @for depth in [18usize, 35, 60] {
                            a class=(if detail.swimlane_days.len() == depth { "range-btn active" } else { "range-btn" })
                              href=(format!("/users/{}?range={}&days={depth}", url_enc(&detail.user.user_id), detail.range.code())) {
                                (depth) "D"
                            }
                        }
                    }
                }
            }
            div class="panel-body" {
                (render_user_swimlane_timeline(&detail.swimlane_days, &detail.user.user_id))
            }
        }

        (session_strip(detail, zone))
        (preferences_panel(&detail.preferences))
        (ip_history(detail, zone))
        // User's Daily Stacked Media Volume + Stream Decisions Donut
        section data-widget="activity" data-name="Activity and stream decisions" class="grid-main-side" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { (if detail.activity_by_month {"Monthly activity"} else {"Daily activity"}) }
                    span class="panel-sub mono" { (detail.range.label().to_uppercase()) }
                }
                div class="panel-body" {
                    (render_stacked_media_timeline(
                        &detail.daily_stacks,
                        215,
                        ChartScope {
                            user_id: Some(&detail.user.user_id),
                            search: None,
                        },
                    ))
                }
            }
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Stream Decisions & Provenance" }

                }
                div class="panel-body" style="display:flex; flex-direction:column; gap:14px;" {
                    (render_donut_chart(
                        &detail.play_methods,
                        &u.transcode_pct.map_or_else(|| "—".to_string(), |p| format!("{:.0}%", 100.0 - p)),
                        "NON-TRANSCODE"
                    ))
                    @if detail.sources.len() > 1 {
                        div style="border-top:1px solid var(--border); padding-top:10px;" {
                            div class="mono" style="font-size:12px; color:var(--text-dim); margin-bottom:5px;" { "CROSS-PLATFORM HISTORY MIX" }
                            (render_horizontal_bars(&detail.sources))
                        }
                    } @else {
                        div style="border-top:1px solid var(--border); padding-top:10px;" {
                            (render_horizontal_bars(&detail.media_types))
                        }
                    }
                }
            }
        }

        // User's Personal 365-Day Calendar Heatmap
        section data-widget="calendar" class="panel" {
            div class="panel-head" {
                h2 class="panel-title" { "Personal 365-Day Viewing Calendar" }
                span class="panel-sub mono" {
                    "CURRENT STREAK: " (detail.current_streak_days) "D · LONGEST STREAK: " (detail.longest_streak_days) "D"
                }
            }
            div class="panel-body" {
                (render_calendar_heatmap(
                    &detail.calendar_days,
                    ChartScope {
                        user_id: Some(&detail.user.user_id),
                        search: None,
                    },
                ))
            }
        }

        // User's 24h Radial Circadian Clock + 7x24 Weekday Habit Matrix
        section data-widget="patterns" class="panel" {
            div class="panel-head" {
                h2 class="panel-title" { "Viewing patterns" }
                span class="panel-sub mono" { "WHEN " (detail.user.display_name().to_uppercase()) " WATCHES MEDIA" }
            }
            div class="panel-body" {
                div class="grid-side-main" {
                    div style="display:grid; place-items:center;" {
                        (render_polar_clock_24h(&detail.hourly_clock_secs))
                    }
                    div {
                        (render_weekday_hour_heatmap(&detail.weekday_hour_matrix))
                    }
                }
            }
        }

        // Binge Chains Detected (when >= 3 episodes of a series watched in a single day)
            section data-widget="marathons" data-name="Marathons" class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Marathons · 3+ episodes in a day" }

                }
                div class="panel-body" {
                    @if detail.binge_chains.is_empty() { p class="sub" { "No marathons in this period." } }
                    div class="binge-grid" {
                        @for b in &detail.binge_chains {
                            div class="binge-card" {
                                div style="display:flex; justify-content:space-between; align-items:center; margin-bottom:4px;" {
                                    strong style="color:var(--ink);" { (b.series_name) }
                                    span class="pill pill-violet" { (b.episode_count) " EPS" }
                                }
                                div class="mono" style="font-size:12px; color:var(--cyan); margin-bottom:3px;" {
                                    (b.date.format("%a %b %d, %Y")) " · " (fmt_duration_short(b.total_duration_secs))
                                }
                                div style="font-size:12px; color:var(--text-muted);" {
                                    (b.first_episode) " → " (b.last_episode)
                                }
                            }
                        }
                    }
                }
            }

        // User's Clients, Devices, Codecs, Completion Funnel & LAN/WAN Network Split
        section data-widget="devices" data-name="Clients, devices and codecs" class="grid-3" {
            div class="panel" {
                div class="panel-head" { h2 class="panel-title" { "Clients & Apps" } }
                div class="panel-body" { (render_horizontal_bars(&detail.clients)) }
            }
            div class="panel" {
                div class="panel-head" { h2 class="panel-title" { "Hardware Devices" } }
                div class="panel-body" { (render_horizontal_bars(&detail.devices)) }
            }
            div class="panel" {
                div class="panel-head" { h2 class="panel-title" { "Codecs Streamed" } }
                div class="panel-body" { (render_horizontal_bars(&detail.codecs)) }
            }
        }

        section data-widget="network" data-name="Completion and network" class="grid-2" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Session Completion Funnel" }

                }
                div class="panel-body" { (render_horizontal_bars(&detail.completion_funnel)) }
            }
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "LAN vs Remote WAN Endpoints" }
                }
                div class="panel-body" style="display:flex; flex-direction:column; gap:10px;" {
                    (render_horizontal_bars(&detail.network_split))
                }
            }
        }

        section data-widget="titles" data-name="Top series and movies" class="grid-2" {
            div class="panel" {
                div class="panel-head" { h2 class="panel-title" { "Top Binged Series" } }
                div class="panel-body-tight table-scroll" {
                    table class="data-table" {
                        thead { tr { th { "Series" } th { "Episodes" } th { "Completion" } th { "Total Time" } } }
                        tbody {
                            @for t in &detail.top_series {
                                tr {
                                    td {
                                        a class="row-link" href=(format!("/media?title={}&range={}", url_enc(&t.title), detail.range.code())) {
                                            (t.title)
                                        }
                                    }
                                    td class="mono" { (t.play_count) }
                                    td class="mono" { (format!("{:.0}%", t.avg_completion)) }
                                    td class="mono" style="color:var(--sky);" { (fmt_duration_short(t.total_duration_secs)) }
                                }
                            }
                        }
                    }
                }
            }
            div class="panel" {
                div class="panel-head" { h2 class="panel-title" { "Top Watched Movies" } }
                div class="panel-body-tight table-scroll" {
                    table class="data-table" {
                        thead { tr { th { "Movie" } th { "Plays" } th { "Completion" } th { "Total Time" } } }
                        tbody {
                            @for t in &detail.top_movies {
                                tr {
                                    td {
                                        a class="row-link" href=(format!("/media?title={}&range={}", url_enc(&t.title), detail.range.code())) {
                                            (t.title)
                                        }
                                    }
                                    td class="mono" { (t.play_count) }
                                    td class="mono" { (format!("{:.0}%", t.avg_completion)) }
                                    td class="mono" style="color:var(--violet);" { (fmt_duration_short(t.total_duration_secs)) }
                                }
                            }
                        }
                    }
                }
            }
        }
        }
        script { (PreEscaped(include_str!("overview.js"))) }
    }
}

/// Viewing preferences and the genre pie in one panel.
fn preferences_panel(data: &Preferences) -> Markup {
    let coverage = 100.0 * data.tagged_secs as f64 / data.total_secs.max(1) as f64;
    html! {
        section data-widget="preferences" data-name="Preferences and genre mix" class="panel" {
            div class="panel-head" {
                h2 class="panel-title" { "Viewing preferences" }
                span class="panel-sub" { (format!("{coverage:.1}% of watch time has genre tags")) }
            }
            div class="panel-body grid-2" {
                div {
                    h3 { "Genre mix" }
                    @if data.genres.is_empty() {
                        p class="sub" { "No genre tags for this viewer in this period." }
                    } @else {
                        (genre_donut(data, 8))
                        @if data.genres.len() > 8 {
                            details class="all-genres" {
                                summary { "All " (data.genres.len()) " genres" }
                                @for row in &data.genres { (share(row)) }
                            }
                        }
                    }
                }
                div {
                    h3 { "Media categories" }
                    @if data.categories.is_empty() { p class="sub" { "No playback in this period." } }
                    @for row in &data.categories { (share(row)) }
                }
            }
        }
    }
}

fn clock_range(start: DateTime<Utc>, end: DateTime<Utc>, zone: Tz) -> String {
    let (start, end) = (start.with_timezone(&zone), end.with_timezone(&zone));
    if start.date_naive() == end.date_naive() {
        format!(
            "{} – {}",
            start.format("%b %-d, %Y · %H:%M"),
            end.format("%H:%M")
        )
    } else {
        format!(
            "{} – {}",
            start.format("%b %-d, %Y · %H:%M"),
            end.format("%b %-d, %H:%M")
        )
    }
}

/// `Show · S01E02 · Episode`, or the title alone.
fn full_title(s: &PlaybackSession) -> String {
    match (&s.series_name, episode_code(s)) {
        (Some(show), Some(code)) => format!("{show} · {code} · {}", s.item_name),
        (Some(show), None) => format!("{show} · {}", s.item_name),
        _ => s.item_name.clone(),
    }
}

fn episode_code(s: &PlaybackSession) -> Option<String> {
    Some(format!("S{:02}E{:02}", s.season_number?, s.episode_number?))
}

fn network_pill(is_lan: bool) -> Markup {
    html! {
        span class=(if is_lan { "pill pill-emerald" } else { "pill pill-cyan" }) {
            (if is_lan { "Local" } else { "Remote" })
        }
    }
}

/// Addresses this viewer streamed from, and the times they had several streams running.
fn ip_history(detail: &UserDetailAnalytics, zone: Tz) -> Markup {
    let overlap = |c: &ConcurrentStreams| {
        html! {
            li class="overlap" {
                div class="overlap-head" {
                    b { (clock_range(c.started_at, c.ended_at, zone)) }
                    span class="pill pill-amber" { (c.peak) " at once" }
                    @if c.distinct_ips > 1 {
                        span class="pill pill-rose" { (c.distinct_ips) " different IPs" }
                    }
                }
                ul {
                    @for s in &c.streams {
                        li {
                            span { (full_title(s)) }
                            small {
                                (s.ip_address.as_deref().unwrap_or("IP not recorded")) " · " (s.device_name) " · "
                                (s.started_at.with_timezone(&zone).format("%H:%M")) "–" (s.ended_at.with_timezone(&zone).format("%H:%M"))
                            }
                        }
                    }
                }
            }
        }
    };
    html! {
        section data-widget="ips" class="panel" {
            div class="panel-head" {
                h2 class="panel-title" { "IP history" }
                span class="panel-sub" {
                    @let known = detail.ip_history.iter().filter(|r| r.ip_address.is_some()).count();
                    (known) (if known == 1 { " address" } else { " addresses" }) " · "
                    (if detail.concurrent_total == 0 { "No concurrent streams".to_string() }
                     else if detail.concurrent_total == 1 { "Concurrent streams once".to_string() }
                     else { format!("Concurrent streams {} times", detail.concurrent_total) })
                }
            }
            div class="panel-body-tight table-scroll ip-table" {
                table class="data-table" {
                    thead { tr {
                        th { "IP address" } th { "Concurrent" } th { "Last used" } th { "First used" } th { "Plays" }
                        th { "Watch time" } th { "Devices" }
                    } }
                    tbody {
                        @if detail.ip_history.is_empty() {
                            tr { td colspan="7" class="sub" { "No plays in this period." } }
                        }
                        @for r in &detail.ip_history {
                            tr {
                                td {
                                    @if let Some(ip) = &r.ip_address {
                                        span class="mono" { (ip) } " " (network_pill(r.is_lan))
                                    } @else {
                                        span class="sub" { "Not recorded" }
                                    }
                                }
                                td {
                                    @if r.concurrent_count > 0 {
                                        span class="pill pill-amber" { (r.concurrent_count) (if r.concurrent_count == 1 { " time" } else { " times" }) }
                                    } @else { "—" }
                                }
                                td { (r.last_seen.with_timezone(&zone).format("%b %-d, %Y %H:%M")) }
                                td { (r.first_seen.with_timezone(&zone).format("%b %-d, %Y %H:%M")) }
                                td { (fmt_int(r.play_count)) }
                                td { (fmt_duration_short(r.total_watch_secs)) }
                                td title=(r.devices.join(", ")) {
                                    (r.devices.iter().take(2).cloned().collect::<Vec<_>>().join(", "))
                                    @if r.devices.len() > 2 { " +" (r.devices.len() - 2) }
                                }
                            }
                        }
                    }
                }
            }
            @if !detail.concurrent_streams.is_empty() {
                div class="panel-body overlaps" {
                    h3 { "Concurrent streams" }
                    ul { @for c in detail.concurrent_streams.iter().take(5) { (overlap(c)) } }
                    @if detail.concurrent_streams.len() > 5 {
                        details {
                            summary { "Show " (detail.concurrent_streams.len() - 5) " more" }
                            ul { @for c in detail.concurrent_streams.iter().skip(5) { (overlap(c)) } }
                        }
                    }
                }
            }
        }
    }
}

/// Recent sessions as a row of poster cards, newest first.
fn session_strip(detail: &UserDetailAnalytics, zone: Tz) -> Markup {
    html! {
        section data-widget="sessions" class="panel" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Session history" }
                    div class="panel-sub" { "Newest first. Scroll sideways for earlier sessions." }
                }
                a class="btn btn-sm" href=(format!("/history?user_id={}", url_enc(&detail.user.user_id))) { "Full history →" }
            }
            @if detail.recent_sessions.is_empty() {
                div class="panel-body" { p class="sub" { "No sessions in this period." } }
            } @else {
                ol class="session-strip" tabindex="0" aria-label="Session history" {
                    @for s in &detail.recent_sessions { (session_card(s, detail.range, zone)) }
                }
            }
        }
    }
}

fn session_card(s: &PlaybackSession, range: TimeRange, zone: Tz) -> Markup {
    let title = s.series_name.as_deref().unwrap_or(&s.item_name);
    let kind = match s.media_type {
        MediaType::Movie => Some("movie"),
        MediaType::Episode => Some("series"),
        _ => None,
    };
    let (start, end) = (
        s.started_at.with_timezone(&zone),
        s.ended_at.with_timezone(&zone),
    );
    html! {
        li class="session" {
            div class="session-when" {
                b { (start.format("%a, %b %-d")) }
                small { (start.format("%H:%M")) "–" (end.format("%H:%M")) }
            }
            a href=(format!("/media?title={}&range={}", url_enc(title), range.code())) title=(full_title(s)) {
                (poster(kind, title))
                span class="session-bar" { span style=(format!("width:{:.0}%", s.percent_complete.clamp(0.0, 100.0))) {} }
                b class="session-title" { (title) }
            }
            small class="session-episode" {
                @if s.series_name.is_some() {
                    @if let Some(code) = episode_code(s) { (code) " · " }
                    (s.item_name)
                } @else { (s.media_type.label()) }
            }
            div class="session-watched" {
                (fmt_duration_short(s.duration_secs)) " · " (format!("{:.0}%", s.percent_complete))
            }
            div { span class=(play_method_pill(s.play_method)) { (s.play_method.label()) } }
            details {
                summary { "Details" }
                dl {
                    dt { "Date" } dd { (start.format("%Y-%m-%d")) }
                    dt { "Player" } dd { (s.client_name) " on " (s.device_name) }
                    @if let Some(ip) = &s.ip_address { dt { "IP" } dd { (ip) } }
                    @if s.paused_secs > 0 { dt { "Paused" } dd { (fmt_duration_short(s.paused_secs)) } }
                    @if s.resolution.is_some() || s.video_codec.is_some() || s.bitrate_kbps.is_some() {
                        dt { "Quality" }
                        dd {
                            @if let Some(r) = &s.resolution { (r) " " }
                            @if let Some(c) = &s.video_codec {
                                (c.to_uppercase())
                                @if let Some(t) = &s.target_video_codec { "→" (t.to_uppercase()) }
                                " "
                            }
                            @if let Some(br) = s.bitrate_kbps { (format!("{:.1} Mbps", br as f64 / 1000.0)) }
                        }
                    }
                    dt { "Source" } dd {
                        (s.source_badge())
                        @if s.raw_username != s.username { " (as " (s.raw_username) ")" }
                    }
                }
            }
        }
    }
}

fn origin_pill_cls(origin: &str, is_current: bool) -> &'static str {
    if is_current || origin == "ferrofin" || origin == "jellyfin" {
        "pill pill-cyan"
    } else if origin.contains("tautulli") || origin.contains("plex") {
        "pill pill-amber"
    } else if origin.contains("jellystat") {
        "pill pill-violet"
    } else {
        "pill pill-slate"
    }
}

fn origin_short_label(origin: &str, is_current: bool) -> &'static str {
    match origin {
        "ferrofin" => "FERROFIN",
        "jellyfin" => "JELLYFIN",
        "plex" => "PLEX",
        "tautulli_plex" | "tautulli" => "PLEX / TAUTULLI",
        "jellystat" => "JELLYSTAT",
        "demo" => "DEMO",
        _ if is_current => "CURRENT",
        _ => "LOCAL",
    }
}
