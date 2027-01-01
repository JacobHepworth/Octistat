use chrono_tz::Tz;
use maud::{Markup, html};

use crate::charts::fmt_duration_short;
use crate::db::queries::HistoryFilter;
use crate::models::{PlaybackSession, TrackedUser};
use crate::ui::layout::{fmt_int, zone_label};
use crate::ui::overview::url_enc;

pub fn render_history_page(
    sessions: &[PlaybackSession],
    total_matching: i64,
    users: &[TrackedUser],
    filter: &HistoryFilter,
    is_admin_view: bool,
    zone: Tz,
) -> Markup {
    let cur_user = filter.user_id.as_deref().unwrap_or("all");
    let cur_mt = filter.media_type.as_deref().unwrap_or("all");
    let cur_pm = filter.play_method.as_deref().unwrap_or("all");
    let cur_src = filter.source.as_deref().unwrap_or("all");
    let cur_q = filter.search.as_deref().unwrap_or("");
    let cur_date = filter
        .date
        .map(|date| date.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let cur_month = filter
        .month
        .filter(|_| filter.date.is_none())
        .map(|month| month.format("%Y-%m").to_string())
        .unwrap_or_default();

    let page_size = filter.limit.max(1);
    let cur_page = (filter.offset / page_size) + 1;
    let total_pages = (total_matching.max(1) as usize).div_ceil(page_size);
    let cur_range = filter.range.map(|range| range.code()).unwrap_or("all");

    let build_page_url = |new_offset: usize| -> String {
        let mut href = format!(
            "/history?user_id={}&media_type={}&play_method={}&source={}&q={}&range={}&offset={}&limit={}",
            url_enc(cur_user),
            url_enc(cur_mt),
            url_enc(cur_pm),
            url_enc(cur_src),
            url_enc(cur_q),
            cur_range,
            new_offset,
            page_size
        );
        if !cur_date.is_empty() {
            href.push_str("&date=");
            href.push_str(&cur_date);
        } else if !cur_month.is_empty() {
            href.push_str("&month=");
            href.push_str(&cur_month);
        }
        href
    };

    let period_label = if let Some(date) = filter.date {
        format!(
            "Sessions that started on {} ({}).",
            date.format("%Y-%m-%d"),
            zone_label(zone)
        )
    } else if let Some(month) = filter.month.filter(|_| filter.date.is_none()) {
        format!(
            "Sessions that started in {} ({}).",
            month.format("%B %Y"),
            zone_label(zone)
        )
    } else if !is_admin_view {
        "Your own playback. Exports include up to 5,000 unfiltered sessions.".to_string()
    } else {
        "Exports include up to 5,000 unfiltered sessions. JSON includes users and account links."
            .to_string()
    };

    html! {
        section class="panel" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { (fmt_int(total_matching)) " matching sessions" }
                    div class="panel-sub" { (period_label) }
                }
                div style="display:flex; gap:8px;" {
                    a class="btn btn-sm" href="/api/v1/export/history.csv" { "Export CSV" }
                    a class="btn btn-sm" href="/api/v1/export/history.json" { "Export JSON" }
                }
            }
            div class="panel-body" {
                form method="get" action="/history" class="history-filters" {
                    input type="hidden" name="range" value=(cur_range);
                    @if !cur_month.is_empty() {
                        input type="hidden" name="month" value=(cur_month);
                    }
                    div class="field" {
                        label for="history-1" { (if is_admin_view { "Search title, device or user" } else { "Search title or device" }) }
                        input id="history-1" type="text" name="q" value=(cur_q) placeholder="e.g. Severance, Apple TV, HEVC...";
                    }
                    div class="field" {
                        label for="history-date" { "Day (" (zone_label(zone)) ")" }
                        input id="history-date" type="date" name="date" value=(cur_date);
                    }
                    details open[(cur_user,cur_mt,cur_pm,cur_src)!=("all","all","all","all") || !cur_date.is_empty() || !cur_month.is_empty()] {
                        summary {(if is_admin_view {"Filter by viewer, media, method or source"} else {"Filter by media, method or source"})}
                        div class="form-grid" {
                            @if is_admin_view {
                                div class="field" {
                                    label for="history-2" { "User" }
                                    select id="history-2" name="user_id" {
                                        option value="all" selected[cur_user == "all"] { "All Users" }
                                        @for u in users {
                                            option value=(u.user_id) selected[cur_user == u.user_id] {
                                                (u.display_name())
                                            }
                                        }
                                    }
                                }
                            }
                            div class="field" {
                                label for="history-3" { "Media Type" }
                                select id="history-3" name="media_type" {
                                    option value="all" selected[cur_mt == "all"] { "All Media Types" }
                                    option value="Episode" selected[cur_mt == "Episode"] { "TV Episodes" }
                                    option value="Movie" selected[cur_mt == "Movie"] { "Movies" }
                                    option value="Audio" selected[cur_mt == "Audio"] { "Music / Audio" }
                                }
                            }
                            div class="field" {
                                label for="history-4" { "Stream Decision" }
                                select id="history-4" name="play_method" {
                                    option value="all" selected[cur_pm == "all"] { "All Stream Methods" }
                                    option value="DirectPlay" selected[cur_pm == "DirectPlay"] { "Direct Play" }
                                    option value="DirectStream" selected[cur_pm == "DirectStream"] { "Direct Stream" }
                                    option value="Transcode" selected[cur_pm == "Transcode"] { "Transcode" }
                                }
                            }
                            div class="field" {
                                label for="history-5" { "Telemetry Origin" }
                                select id="history-5" name="source" {
                                    option value="all" selected[cur_src == "all"] { "All Sources" }
                                    option value="live_ferrofin" selected[cur_src == "live_ferrofin"] { "Ferrofin Live" }
                                    option value="live_jellyfin" selected[cur_src == "live_jellyfin"] { "Jellyfin Live" }
                                    option value="live_plex" selected[cur_src == "live_plex"] { "Plex Live" }
                                    option value="jellystat" selected[cur_src == "jellystat"] { "Jellystat Import" }
                                    option value="tautulli" selected[cur_src == "tautulli"] { "Tautulli / Plex Import" }
                                    option value="plex_history" selected[cur_src == "plex_history"] { "Plex History (Estimated)" }
                                }
                            }
                        }
                    }
                    div style="display:flex; gap:6px;" {
                        button type="submit" class="btn btn-primary" { "Apply" }
                        a href="/history" class="btn" { "Reset" }
                    }
                }
            }

            div class="panel-body-tight table-scroll" {
                table class="data-table history" {
                    thead {tr { @for col in ["Title","Viewer","Started","Playback","Progress"] { th title=[(col == "Started").then(|| zone_label(zone))] {(col)} } }}
                    tbody {
                        @if sessions.is_empty() {tr {td colspan="5" {"No matching sessions. " a class="row-link" href="/history" {"Clear filters"}}}}
                        @for s in sessions {
                            @let title=s.series_name.as_deref().unwrap_or(&s.item_name);
                            tr {
                                td {
                                    a class="row-link" href=(format!("/media?title={}",url_enc(title))) {
                                        @if let Some(show)=&s.series_name {
                                            (show)
                                            @if let (Some(sn),Some(en))=(s.season_number,s.episode_number) {(format!(" S{sn:02}E{en:02}"))}
                                            " · "
                                        }
                                        (s.item_name)
                                    }
                                    details {
                                        summary {(s.media_type.as_str()) " details"}
                                        div {(s.client_name) " · " (s.device_name)}
                                        div {
                                            @if let Some(codec)=s.video_codec.as_ref().or(s.audio_codec.as_ref()) {(codec.to_uppercase())}
                                            @if let Some(target)=&s.target_video_codec {" → " (target.to_uppercase())}
                                            @if let Some(res)=&s.resolution {" " (res)}
                                        }
                                        div {"Source · " (s.source_badge())}
                                        @if s.raw_username!=s.username {div {"Original user · " (s.raw_username)}}
                                    }
                                }
                                td {a class="row-link" href=(format!("/users/{}",url_enc(&s.user_id))) {(s.username)}}
                                td {(s.started_at.with_timezone(&zone).format("%Y-%m-%d %H:%M"))}
                                td {(s.play_method.label())}
                                td {(fmt_duration_short(s.duration_secs)) " · " (format!("{:.0}%",s.percent_complete))}
                            }
                        }
                    }
                }
            }

            div class="panel-head" style="border-top:1px solid var(--border); border-bottom:none;" {
                span class="mono" style="font-size:12px; color:var(--text-dim);" {
                    "Page " (cur_page) " of " (total_pages)
                }
                div style="display:flex; gap:8px;" {
                    @if filter.offset >= page_size {
                        a class="btn btn-sm" href=(build_page_url(filter.offset - page_size)) { "← Newer" }
                    }
                    @if (filter.offset + page_size) < (total_matching as usize) {
                        a class="btn btn-sm" href=(build_page_url(filter.offset + page_size)) { "Older →" }
                    }
                }
            }
        }
    }
}
