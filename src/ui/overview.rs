use chrono_tz::Tz;
use maud::{Markup, html};

use crate::charts::{
    ChartScope, fmt_duration_short, genre_breakdown, history_period_href, render_calendar_heatmap,
    render_concurrency_bandwidth_chart, render_donut_chart, render_horizontal_bars,
    render_polar_clock_24h, render_sparkline, render_weekday_hour_heatmap,
};
use crate::models::{
    ActiveStream, MediaType, OverviewAnalytics, PlayMethod, TimeRange, TopTitleStat, UserGenreMix,
    is_plex_product,
};
use crate::ui::layout::{fmt_bytes, fmt_int, zone_label};
use crate::ui::users::transcode_pill;

fn stream(s: &ActiveStream, zone: Tz) -> Markup {
    let pct = (s.runtime_secs > 0)
        .then(|| (100.0 * s.position_secs as f64 / s.runtime_secs as f64).clamp(0., 100.));
    let icon = match s.media_type {
        MediaType::Movie => {
            r#"<rect x="2" y="4" width="20" height="16" rx="2"/><path d="M7 4v16M17 4v16M2 9h5m10 0h5M2 15h5m10 0h5"/>"#
        }
        MediaType::Audio => {
            r#"<path d="M9 17V6l12-3v12M9 10l12-3"/><ellipse cx="6" cy="18" rx="3" ry="2.5"/><ellipse cx="18" cy="16" rx="3" ry="2.5"/>"#
        }
        _ => r#"<rect x="2" y="4" width="20" height="14" rx="2"/><path d="M8 21h8"/>"#,
    };
    html! {
        details class="stream" data-session=(s.session_key) {
            summary {
                span class="name" {
                    svg aria-hidden="true" viewBox="0 0 24 24" { (maud::PreEscaped(icon)) }
                    span { (if s.media_type==MediaType::Audio {&s.item_name} else {s.series_name.as_deref().unwrap_or(&s.item_name)})
                        small { @if s.media_type==MediaType::Audio { (s.series_name.as_deref().unwrap_or(&s.client_name)) } @else { @if let Some(ep)=&s.episode_label {(ep) " "} @if s.series_name.is_some(){(s.item_name)} } }
                    }
                }
                span class="viewer" { (s.username) small {(s.device_name)} }
                span class="method" { (s.play_method.label()) small {(s.resolution)} }
                span class="speed" { (format!("{:.1} Mbps",s.bitrate_mbps)) }
                span class="bar" {
                    @if s.is_paused { "Paused" }
                    @else if let Some(p)=pct { progress aria-label="Playback" value=(p) max="100" {} (format!("{p:.0}%")) }
                    @else { "Playing" }
                }
                svg class="arrow" aria-hidden="true" viewBox="0 0 24 24" { path d="m6 9 6 6 6-6" {} }
                span class="stream-info" {
                    span data-field="client" {(s.server_kind) " · " (s.client_name)}
                    span data-field="video" {(s.video_pipeline)}
                    span data-field="audio" {(s.audio_pipeline)}
                    @if let Some(speed)=s.transcode_speed {span data-field="video" {(format!("{speed:.1}× speed"))}}
                    span data-field="times" {
                        (fmt_duration_short(s.position_secs))
                        @if pct.is_some() {" / " (fmt_duration_short(s.runtime_secs))}
                        @if s.paused_secs>0 {" · " (fmt_duration_short(s.paused_secs)) " paused"}
                    }
                }
            }
            div class="extra" {
                a class="row-link" href=(format!("/users/{}",url_enc(&s.user_id))) {(s.username)}
                " · " (s.item_name) " · " (s.started_at.with_timezone(&zone).format("%H:%M")) " · " (fmt_duration_short(s.position_secs))
                @if pct.is_some() { " / " (fmt_duration_short(s.runtime_secs)) }
                " · " (s.server_kind) " · " (s.client_name) " · " (s.device_name)
                " · " (s.resolution) " · " (s.video_pipeline) " · " (s.audio_pipeline)
                @if let Some(speed)=s.transcode_speed { (format!(" · {speed:.1}× speed")) }
                " · Active " (fmt_duration_short(s.active_watch_secs)) " · Paused " (fmt_duration_short(s.paused_secs))
                @if s.server_id != "demo_ferrofin" {
                    div class="stream-actions" {
                        @if !is_plex_product(&s.server_kind) {
                            form method="post" action="/api/v1/streams/message" style="display:flex; gap:4px; flex:1;" {
                                input type="hidden" name="server_id" value=(s.server_id);
                                input type="hidden" name="session_id" value=(s.jellyfin_session_id);
                                input type="text" name="text" aria-label="Message" placeholder=(if s.messages_unsupported {"This player may not show messages"} else {"Message on screen"}) required style="padding:3px 7px; font-size:12px; flex:1;";
                                button type="submit" class="btn btn-sm" { "Send" }
                            }
                        }
                        form method="post" action="/api/v1/streams/stop" data-confirm=(format!("Stop {} for {}?", s.item_name,s.username)) {
                            input type="hidden" name="server_id" value=(s.server_id);
                            input type="hidden" name="session_id" value=(s.jellyfin_session_id);
                            button type="submit" class="btn btn-danger btn-sm" { "Stop" }
                        }
                    }
                }

            }
        }
    }
}

fn daily(data: &OverviewAnalytics, zone: Tz) -> Markup {
    let days = &data.daily_stacks;
    let (Some(first), Some(last)) = (days.first(), days.last()) else {
        return html! {};
    };
    let hours = days.iter().map(|d| d.total_secs()).max().unwrap_or(0) as f64 / 3600.;
    let sessions = days.iter().map(|d| d.play_count).max().unwrap_or(0) as f64;
    let step = (hours / 3.).ceil().max(1.);
    let count_step = (sessions / 3.).ceil().max(1.);
    let monthly = data.activity_by_month;
    let stamp = |date: chrono::NaiveDate| {
        if monthly {
            date.format("%b %Y").to_string()
        } else {
            date.format("%b %d, %Y").to_string()
        }
    };
    html! {
        figure {
            figcaption class="line" {
                div { b {(if monthly {"Monthly activity"} else {"Daily activity"})} p class="sub" {(stamp(first.date)) " – " (stamp(last.date)) " · " (zone_label(zone))} }
                div class="switch" role="group" aria-label="Daily measure" {
                    button type="button" aria-pressed="true" data-series="hours" {"Hours"}
                    button type="button" aria-pressed="false" data-series="sessions" {"Sessions"}
                }
            }
            div class="key" {
                span style="--color:var(--tv)" {"TV"}
                span style="--color:var(--film)" {"Movies"}
                span style="--color:var(--audio)" {"Audio"}
                @if days.iter().any(|d|d.other_secs>0) { span style="--color:var(--live)" {"Other"} }
            }
            div class="plot" {
                @for i in 0..=3 {
                    div class="gridline" style=(format!("bottom:{}%",i as f64*100./3.)) {
                        span { em class="hours" {(i as f64*step) " h"} em class="sessions" {(i as f64*count_step)} }
                    }
                }
                div class="series" {
                    @for (idx,d) in days.iter().enumerate() {
                        @let tip = format!("{} · {} · {} sessions",d.date,fmt_duration_short(d.total_secs()),d.play_count);
                        a class="day" href=(history_period_href(d.date, monthly, ChartScope::default())) data-tip=(tip) aria-label=(tip) {
                            @for (v,color) in [(d.episode_secs,"var(--tv)"),(d.movie_secs,"var(--film)"),(d.audio_secs,"var(--audio)"),(d.other_secs,"var(--live)")] {
                                @if v>0 { i class="hours" style=(format!("--color:{color};height:{}%",v as f64/(108.*step))) {} }
                            }
                            i class="sessions" style=(format!("--color:var(--accent);height:{}%",d.play_count as f64*100./(3.*count_step))) {}
                            @if idx%(days.len().div_ceil(6))==0 && idx+days.len().div_ceil(12)<days.len() {
                                span class=(if idx%(2*days.len().div_ceil(6))==0 {""} else {"minor"}) {(if monthly { d.date.format("%b %Y") } else { d.date.format("%b %d") })}
                            }
                        }
                    }
                }
            }
            details class="values" {
                summary {"Daily values"}
                div class="table-scroll" { table class="data-table" {
                    thead { tr { @for h in [if monthly {"Month"} else {"Date"},"TV","Movies","Audio","Other","Total time","Sessions"] { th {(h)} } } }
                    tbody { @for d in days { tr { td { a class="row-link" href=(history_period_href(d.date, monthly, ChartScope::default())) {(if monthly { d.date.format("%Y-%m").to_string() } else { d.date.to_string() })} } @for secs in [d.episode_secs,d.movie_secs,d.audio_secs,d.other_secs,d.total_secs()] {
                        td {(format!("{}:{:02}:{:02}",secs/3600,secs/60%60,secs%60))}
                    } td {(d.play_count)} } } }
                }}
            }
        }
    }
}

pub fn render_live_panel(active_streams: &[ActiveStream], zone: Tz) -> Markup {
    let n = active_streams.len();
    let total: f64 = active_streams.iter().map(|s| s.bitrate_mbps).sum();
    html! {
        section data-widget="live" class="panel" {
            div class="line live-head" { h2 {"Now playing"}
                @if n>0 { span class="live" {(n) (if n==1 {" stream"} else {" streams"}) (format!(" · {total:.1} Mbps"))} }
                @else {span class="sub" {"No active streams"}}
            }
            @for s in active_streams {(stream(s, zone))}
        }
    }
}

fn render_user_genre_pies(data: &OverviewAnalytics) -> Markup {
    html! {
        section data-widget="user-genres" data-name="Genre mix by viewer" class="panel" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Genre mix by viewer" }
                    div class="panel-sub" { "Watch time share by genre for the most active viewers in this period." }
                }
                a class="btn btn-sm" href=(format!("/genres?range={}", data.range.code())) { "All viewers" }
            }
            div class="panel-body genre-pies" { (genre_pies(&data.user_genres, data.range)) }
        }
    }
}

/// Every viewer's genre mix (`/genres`).
pub fn render_genres_page(mixes: &[UserGenreMix], range: TimeRange) -> Markup {
    html! {
        section class="panel" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { (mixes.len()) (if mixes.len() == 1 { " viewer" } else { " viewers" }) }
                    div class="panel-sub" { "Watch time share by genre, most active viewers first." }
                }
                a class="btn btn-sm" href=(format!("/?range={}", range.code())) { "← Overview" }
            }
            div class="panel-body genre-pies" { (genre_pies(mixes, range)) }
        }
    }
}

fn genre_pies(mixes: &[UserGenreMix], range: TimeRange) -> Markup {
    html! {
        @if mixes.is_empty() {
            p class="sub" { "No viewer genre data in this period." }
        }
        @for (i, mix) in mixes.iter().enumerate() {
            article class="genre-pie" {
                h3 {
                    span class="sub" { (i + 1) ". " }
                    a class="row-link" href=(format!("/users/{}?range={}", url_enc(&mix.user_id), range.code())) { (mix.username) }
                }
                p class="sub" {
                    (fmt_duration_short(mix.preferences.total_secs)) " watched · "
                    (fmt_int(mix.play_count)) (if mix.play_count == 1 { " play" } else { " plays" })
                }
                @if mix.preferences.genres.is_empty() {
                    p class="sub" { "No genre tags for this viewer." }
                } @else {
                    (genre_donut(&mix.preferences, 6))
                }
            }
        }
    }
}

pub(crate) fn genre_donut(preferences: &crate::preferences::Preferences, limit: usize) -> Markup {
    let tagged = 100.0 * preferences.tagged_secs as f64 / preferences.total_secs.max(1) as f64;
    render_donut_chart(
        &genre_breakdown(&preferences.genres, limit),
        &format!("{tagged:.0}%"),
        "TAGGED",
    )
}

/// The image, or the title when there is no poster to load.
pub(crate) fn poster(kind: Option<&str>, title: &str) -> Markup {
    html! {
        // The title shows through until the poster loads, or if there is none.
        span class="poster" {
            span aria-hidden="true" { (title) }
            @if let Some(kind) = kind {
                img src=(format!("/api/v1/poster?kind={kind}&title={}", url_enc(title)))
                    alt="" loading="lazy" decoding="async" onerror="this.remove()";
            }
        }
    }
}

fn poster_row(heading: &str, kind: &str, titles: &[TopTitleStat], range: TimeRange) -> Markup {
    html! {
        div class="panel" {
            div class="panel-head" { h2 class="panel-title" { (heading) } }
            div class="panel-body" {
                @if titles.is_empty() {
                    p class="sub" { "Nothing watched in this period." }
                } @else {
                    ol class="posters" {
                        @for t in titles {
                            li {
                                a href=(format!("/media?title={}&range={}", url_enc(&t.title), range.code())) {
                                    (poster(Some(kind), &t.title))
                                    b title=(t.title) { (t.title) }
                                }
                                small {
                                    (t.unique_users) (if t.unique_users == 1 { " viewer" } else { " viewers" })
                                    " · " (fmt_int(t.play_count)) (if t.play_count == 1 { " play" } else { " plays" })
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn render_popular(data: &OverviewAnalytics) -> Markup {
    html! {
        section data-widget="popular" data-name="Popular movies and TV" class="popular" {
            (poster_row("Popular movies", "movie", &data.popular_movies, data.range))
            (poster_row("Popular TV", "series", &data.popular_series, data.range))
        }
    }
}

/// The layout editor driven by `overview.js`. The user page has only sections to arrange.
pub(crate) fn layout_dialog(user_page: bool) -> Markup {
    html! {
        dialog id="home-settings" aria-labelledby="settings-title" {
            form method="dialog" {
                div class="panel-head" {
                    h2 id="settings-title" {(if user_page {"Customize user pages"} else {"Customize overview"})}
                    button type="button" class="btn" id="close-settings" {"Cancel"}
                }
                div class="settings-body" {
                    p class="sub" {
                        (if user_page {
                            "Choose what to show and drag sections into place. This layout applies to every user’s page, for everyone who signs in."
                        } else {
                            "Choose what to show and drag sections into place. Saved in this browser."
                        })
                    }
                    div class="actions" {
                        button type="button" class="btn" id="show-all" {"Show all"}
                        button type="button" class="btn" id="compact" {"Compact"}
                        button type="button" class="btn" id="defaults" {"Reset to defaults"}
                    }
                    @if !user_page {
                        h3 {"Summary metrics"}
                        div id="metric-options" class="options" {}
                        h3 {"Stream details and trends"}
                        div id="field-options" class="options" {}
                    }
                    h3 {"Sections"}
                    p class="sub" id="section-help" {"Drag a card onto the side of another to put them side by side, or between rows for full width. With the keyboard, use the arrow keys on a card’s handle. Pairs stack on narrow screens."}
                    div id="section-options" {}
                    p class="sub" id="section-status" role="status" {}
                }
                div class="panel-head" {
                    small role="alert" id="settings-error" {}
                    button class="btn btn-primary" {"Save layout"}
                }
            }
        }
    }
}

pub fn render_overview(
    data: &OverviewAnalytics,
    active_streams: &[ActiveStream],
    health: &crate::models::DatabaseHealth,
    zone: Tz,
) -> Markup {
    let n = active_streams.len();
    if health.total_sessions == 0 && n == 0 {
        return html! {section class="panel panel-body" {
            h2 {"Start tracking playback"}
            p {"Connect Jellyfin, Ferrofin or Plex, import your history, or explore Octistat with sample data."}
            div class="actions" {
                a class="btn btn-primary" href="/import#connections" {"Connect a server"}
                a class="btn" href="/import#upload" {"Import history"}
                form method="post" action="/api/v1/demo/seed" { button class="btn" {"Try demo data"} }
            }
        }};
    }
    html! {
        (layout_dialog(false))
        p id="settings-status" role="status" hidden {}
        @if data.total_plays==0 {
            div class="panel panel-body" {"No sessions in this period. " a class="row-link" href="/?range=all" {"Show all history"} }
        }
        div id="home-panels" {
        (render_live_panel(active_streams, zone))
        section data-widget="summary" class="panel" {
            div class="line summary-head" {
                h2 {"Activity"}
                span class="sub" {(data.range.label())}
            }
            dl class="metrics" {
                @for (id,name,val,delta,trend) in [
                    ("watch","Watch time",format!("{:.1} h",data.total_watch_secs as f64/3600.),data.watch_delta_pct,Some(&data.watch_sparkline)),
                    ("sessions","Sessions",fmt_int(data.total_plays),data.plays_delta_pct,Some(&data.plays_sparkline)),
                    ("viewers","Viewers",data.active_users.to_string(),data.users_delta_pct,Some(&data.users_sparkline)),
                    ("direct","Direct play",format!("{:.1}%",data.direct_play_pct),None,Some(&data.direct_sparkline)),
                    ("peak","Peak streams",data.peak_concurrent_streams.to_string(),None,None),
                    ("bandwidth","Peak bandwidth",format!("{:.1} Mbps",data.peak_bandwidth_mbps),None,None),
                    ("completion","Avg. completion",format!("{:.1}%",data.avg_completion_pct),None,None),
                    ("traffic","Estimated data",format!("{:.1} GB",data.est_total_data_gb),None,None),
                    ("average","Avg. session",fmt_duration_short(data.total_watch_secs/data.total_plays.max(1)),None,None),
                    ("transcodes","Transcodes",fmt_int(data.transcode_count),None,None)
                ] {
                    div data-metric=(id) {
                        dt {(name)}
                        dd {
                            @if data.total_plays==0 && matches!(id,"average"|"direct"|"completion") {"—"} @else {(val)}
                            @if let Some(values)=trend && data.total_plays>0 {
                                @let days=values.len().min(data.range.days().unwrap_or(14) as usize);
                                span data-field="trends" title=(format!("Last {days} days")) {
                                    (render_sparkline(&values[values.len()-days..], 58,22))
                                }
                            }
                        }
                        @if let Some(p)=delta { small {(format!("{p:+.1}% vs prior {}",data.range.code()))} }
                        @if id=="direct" { small {(data.transcode_count) " transcodes"} }
                    }
                }
            }
        }
        section data-widget="daily" data-name="Daily chart" class="panel" {(daily(data, zone))}
        (render_popular(data))
        section data-widget="network" class="panel" {
                div class="panel-head" {h2 {"Network load"} span class="sub" {"Peak streams · " (data.peak_concurrent_streams) "  /  Peak bandwidth · " (format!("{:.1} Mbps",data.peak_bandwidth_mbps))}}
                div class="panel-body" {
                    div class="chart-legend-inline" {span style="color:var(--cyan)" {"Streams"} span style="color:var(--rose)" {"Transcodes"} span style="color:var(--amber)" {"Dashed · Mbps"}}
                    (render_concurrency_bandwidth_chart(&data.concurrency_series,185))
                }
            }
        div data-widget="preferences" {(crate::ui::layout::preferences(&data.preferences))}
        (render_user_genre_pies(data))
        section data-widget="viewers" class="panel" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Viewers" }
                    div class="panel-sub" { "Select a viewer for their data and preferences." }
                }
                a href=(format!("/users?range={}", data.range.code())) class="btn btn-sm" { "All users" }
            }
            div class="panel-body-tight table-scroll" {
                table class="data-table" {
                    thead {
                        tr {
                            th { "User" }
                            th { "Watch Time" }
                            th { "Plays" }
                            th { "Media Split" }
                            th { "Transcode %" }
                            th title=(zone_label(zone)) { "Peak Hr" }
                            th { "Primary Client / Device" }
                            th { "14-Day Trend" }
                            th { "Last Watched" }
                        }
                    }
                    tbody {
                        @for u in &data.top_users {
                            @let tot = (u.movie_secs + u.episode_secs + u.audio_secs).max(1) as f64;
                            tr {
                                td {
                                    a class="row-link" href=(format!("/users/{}?range={}", url_enc(&u.user_id), data.range.code())) {
                                        (u.username)
                                    }
                                    @if !u.linked_aliases.is_empty() {
                                        span class="pill pill-cyan" style="margin-left:6px;" title=(format!("Unified with: {}", u.linked_aliases.join(", "))) {
                                            "+" (u.linked_aliases.len()) " linked"
                                        }
                                    }
                                }
                                td class="mono" { strong { (fmt_duration_short(u.total_watch_secs)) } }
                                td class="mono" { (u.play_count) }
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
                                td { (render_sparkline(&u.sparkline_14d, 92, 24)) }
                                td style="color:var(--text-muted); max-width:210px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap;" {
                                    (u.last_watched_title.as_deref().unwrap_or("—"))
                                }
                            }
                        }
                    }
                }
            }
        }

        // Top Series & Top Movies Side-by-Side
        section data-widget="titles" data-name="Top series and movies" class="grid-2" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Most Watched TV Series" }

                }
                div class="panel-body-tight table-scroll" {
                    table class="data-table" {
                        thead {
                            tr {
                                th { "#" }
                                th { "Series" }
                                th { "Episodes" }
                                th { "Viewers" }
                                th { "Watch Time" }
                            }
                        }
                        tbody {
                            @for (idx, t) in data.top_series.iter().enumerate() {
                                tr {
                                    td class="mono" style="color:var(--text-dim);" { (idx + 1) }
                                    td {
                                        a class="row-link" href=(format!("/media?title={}&range={}", url_enc(&t.title), data.range.code())) {
                                            (t.title)
                                        }
                                    }
                                    td class="mono" { (t.play_count) }
                                    td class="mono" { (t.unique_users) }
                                    td class="mono" style="color:var(--sky);" { (fmt_duration_short(t.total_duration_secs)) }
                                }
                            }
                        }
                    }
                }
            }

            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Most Watched Movies" }

                }
                div class="panel-body-tight table-scroll" {
                    table class="data-table" {
                        thead {
                            tr {
                                th { "#" }
                                th { "Movie" }
                                th { "Plays" }
                                th { "Avg Completion" }
                                th { "Watch Time" }
                            }
                        }
                        tbody {
                            @for (idx, t) in data.top_movies.iter().enumerate() {
                                tr {
                                    td class="mono" style="color:var(--text-dim);" { (idx + 1) }
                                    td {
                                        a class="row-link" href=(format!("/media?title={}&range={}", url_enc(&t.title), data.range.code())) {
                                            (t.title)
                                        }
                                        @if let Some(ref res) = t.subtitle {
                                            span class="pill pill-slate" style="margin-left:6px;" { (res) }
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
        section data-widget="calendar" class="panel" {
            div class="panel-head" {
                h2 class="panel-title" { "Watch calendar" }
                span class="panel-sub mono" { "Last 365 days" }
            }
            div class="panel-body" {
                (render_calendar_heatmap(&data.calendar_days, ChartScope::default()))
            }
        }

        // Temporal Habits + Stream Decisions Row
        section data-widget="habits" data-name="Viewing patterns and methods" class="grid-main-side" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Viewing patterns" }
                    span class="panel-sub mono" { "By hour and weekday · " (zone_label(zone)) }
                }
                div class="panel-body" {
                    div class="grid-side-main" {
                        div style="display:grid; place-items:center;" {
                            (render_polar_clock_24h(&data.hourly_clock_secs))
                        }
                        div {
                            (render_weekday_hour_heatmap(&data.weekday_hour_matrix))
                        }
                    }
                }
            }

            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Playback methods" }

                }
                div class="panel-body" style="display:flex; flex-direction:column; gap:16px;" {
                    (render_donut_chart(
                        &data.play_methods,
                        &format!("{:.0}%", data.direct_play_pct),
                        "DIRECT PLAY"
                    ))
                    div style="border-top:1px solid var(--border); padding-top:12px;" {
                        (render_horizontal_bars(&data.media_types))
                    }
                }
            }
        }

        // Technical Telemetry Breakdowns (4 columns in 2x2 or 3-col)
        section data-widget="technical" data-name="Clients, codecs and sources" class="grid-3" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Client Applications" }

                }
                div class="panel-body" { (render_horizontal_bars(&data.clients)) }
            }
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Source Codecs & Containers" }

                }
                div class="panel-body" { (render_horizontal_bars(&data.video_codecs)) }
            }
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Resolutions & Telemetry Origin" }

                }
                div class="panel-body" style="display:flex; flex-direction:column; gap:14px;" {
                    (render_horizontal_bars(&data.resolutions))
                    @if !data.sources_breakdown.is_empty() {
                        div style="border-top:1px solid var(--border); padding-top:10px;" {
                            div style="font-size:12px; color:var(--text-dim); margin-bottom:6px;" class="mono" { "Sources" }
                            (render_horizontal_bars(&data.sources_breakdown))
                        }
                    }
                }
            }
        }
        section data-widget="recent" class="panel" {
            div class="panel-head" { h2 {"Recent sessions"} a class="row-link" href="/history" {"Open history"} }
            div class="table-scroll" {
                table class="data-table" {
                    thead { tr { @for title in ["Started","User","Title","Client","Device","Playback","Resolution","Watched","Progress","Source"] {th title=[(title == "Started").then(|| zone_label(zone))] {(title)}} } }
                    tbody {
                        @for session in &data.recent_sessions {
                            tr {
                                td {(session.started_at.with_timezone(&zone).format("%b %d %H:%M"))}
                                td { a class="row-link" href=(format!("/users/{}?range={}",url_enc(&session.user_id),data.range.code())) {(session.username)} }
                                td {
                                    @let name=session.series_name.as_deref().unwrap_or(&session.item_name);
                                    a class="row-link" href=(format!("/media?title={}&range={}",url_enc(name),data.range.code())) {
                                        (name) @if session.series_name.is_some() {" · " (session.item_name)}
                                    }
                                }
                                td {(session.client_name)} td {(session.device_name)} td {(session.play_method.label())}
                                td {(session.resolution.as_deref().unwrap_or("—"))}
                                td {(fmt_duration_short(session.duration_secs))} td {(format!("{:.0}%",session.percent_complete))}
                                td {(session.source_badge())}
                            }
                        }
                    }
                }
            }
        }
        section data-widget="database" class="panel" {
            div class="panel-head" {h2 {"Database"} a class="row-link" href="/import#database" {"Manage database"}}
            div class="panel-body actions" {
                span {(fmt_int(health.total_sessions)) " total sessions"}
                span {(health.active_canonical_users) " users"}
                span {(health.user_identity_links) " linked accounts"}
                span {(health.unmatched_imported_users) " unmatched"}
                span {(health.total_libraries) " libraries"}
                span {(fmt_bytes(health.file_size_bytes)) " · SQLite " (health.wal_mode)}
            }
        }
        }
    }
}

pub fn play_method_pill(pm: PlayMethod) -> &'static str {
    match pm {
        PlayMethod::DirectPlay => "pill pill-cyan",
        PlayMethod::DirectStream => "pill pill-amber",
        PlayMethod::Transcode => "pill pill-rose",
    }
}

pub fn media_type_pill(mt: MediaType) -> &'static str {
    match mt {
        MediaType::Movie => "pill pill-violet",
        MediaType::Episode => "pill pill-cyan",
        MediaType::Audio => "pill pill-emerald",
        MediaType::LiveTv | MediaType::Other => "pill pill-amber",
    }
}

pub fn url_enc(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
