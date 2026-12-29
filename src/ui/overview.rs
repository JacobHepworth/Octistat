use maud::{Markup, html};

use crate::charts::{
    fmt_duration_short, render_calendar_heatmap, render_concurrency_bandwidth_chart,
    render_donut_chart, render_horizontal_bars, render_polar_clock_24h, render_sparkline,
    render_weekday_hour_heatmap,
};
use crate::models::{ActiveStream, MediaType, OverviewAnalytics, PlayMethod};
use crate::ui::layout::{fmt_int, range_picker};

fn stream(s: &ActiveStream) -> Markup {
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
        details class="stream" {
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
            }
            div class="extra" {
                a class="row-link" href=(format!("/users/{}",url_enc(&s.user_id))) {(s.username)}
                " · " (s.item_name) " · " (fmt_duration_short(s.position_secs))
                @if pct.is_some() { " / " (fmt_duration_short(s.runtime_secs)) }
                " · " (s.server_kind) " · " (s.client_name) " · " (s.device_name)
                " · " (s.resolution) " · " (s.video_pipeline) " · " (s.audio_pipeline)
                @if let Some(speed)=s.transcode_speed { (format!(" · {speed:.1}× speed")) }
                @if s.server_id != "demo_ferrofin" {
                    div class="stream-actions" {
                        form method="post" action="/api/v1/streams/message" style="display:flex; gap:4px; flex:1;" {
                            input type="hidden" name="server_id" value=(s.server_id);
                            input type="hidden" name="session_id" value=(s.jellyfin_session_id);
                            input type="text" name="text" aria-label="Message" placeholder="Message on screen" required style="padding:3px 7px; font-size:12px; flex:1;";
                            button type="submit" class="btn btn-sm" { "Send" }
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

fn daily(data: &OverviewAnalytics) -> Markup {
    let days = &data.daily_stacks;
    let (Some(first), Some(last)) = (days.first(), days.last()) else {
        return html! {};
    };
    let hours = days.iter().map(|d| d.total_secs()).max().unwrap_or(0) as f64 / 3600.;
    let sessions = days.iter().map(|d| d.play_count).max().unwrap_or(0) as f64;
    let step = (hours / 3.).ceil().max(1.);
    let count_step = (sessions / 3.).ceil().max(1.);
    html! {
        figure {
            figcaption class="line" {
                div { b {"Daily activity"} p class="sub" {(first.date.format("%b %d, %Y")) " – " (last.date.format("%b %d, %Y")) " · UTC"} }
                div class="switch" role="group" aria-label="Daily measure" {
                    button type="button" aria-pressed="true" data-series="hours" {"Hours"}
                    button type="button" aria-pressed="false" data-series="sessions" {"Sessions"}
                }
            }
            div class="key" {
                span style="--color:var(--tv)" {"TV"}
                span style="--color:var(--film)" {"Movies"}
                span style="--color:var(--audio)" {"Audio"}
                @if days.iter().any(|d|d.other_secs>0) { span style="--color:#c3b4d6" {"Other"} }
            }
            div class="plot" aria-hidden="true" {
                @for i in 0..=3 {
                    div class="gridline" style=(format!("bottom:{}%",i as f64*100./3.)) {
                        span { em class="hours" {(i as f64*step) " h"} em class="sessions" {(i as f64*count_step)} }
                    }
                }
                div class="series" {
                    @for (idx,d) in days.iter().enumerate() {
                        div class="day" data-tip=(format!("{} · {} · {} sessions",d.date,fmt_duration_short(d.total_secs()),d.play_count)) {
                            @for (v,color) in [(d.episode_secs,"var(--tv)"),(d.movie_secs,"var(--film)"),(d.audio_secs,"var(--audio)"),(d.other_secs,"#c3b4d6")] {
                                @if v>0 { i class="hours" style=(format!("--color:{color};height:{}%",v as f64/(108.*step))) {} }
                            }
                            i class="sessions" style=(format!("--color:var(--accent);height:{}%",d.play_count as f64*100./(3.*count_step))) {}
                            @if idx%(days.len().div_ceil(6))==0 && idx+days.len().div_ceil(12)<days.len() {
                                span class=(if idx%(2*days.len().div_ceil(6))==0 {""} else {"minor"}) {(d.date.format("%b %d"))}
                            }
                        }
                    }
                }
            }
            details class="values" {
                summary {"Daily values"}
                div class="table-scroll" { table class="data-table" {
                    thead { tr { @for h in ["Date (UTC)","TV","Movies","Audio","Other","Total time","Sessions"] { th {(h)} } } }
                    tbody { @for d in days { tr { td {(d.date)} @for secs in [d.episode_secs,d.movie_secs,d.audio_secs,d.other_secs,d.total_secs()] {
                        td {(format!("{}:{:02}:{:02}",secs/3600,secs/60%60,secs%60))}
                    } td {(d.play_count)} } } }
                }}
            }
        }
    }
}

pub fn render_overview(
    data: &OverviewAnalytics,
    active_streams: &[ActiveStream],
    fresh: bool,
) -> Markup {
    let n = active_streams.len();
    if fresh && n == 0 {
        return html! {section class="panel panel-body" {
            h2 {"Start tracking playback"}
            p {"Connect Jellyfin or Ferrofin, import your history, or explore Octistat with sample data."}
            div class="actions" {
                a class="btn btn-primary" href="/import#connections" {"Connect a server"}
                a class="btn" href="/import#upload" {"Import history"}
                form method="post" action="/api/v1/demo/seed" { button class="btn" {"Try demo data"} }
            }
        }};
    }
    let total: f64 = active_streams.iter().map(|s| s.bitrate_mbps).sum();
    html! {
        section class="panel" {
            div class="line live-head" { h2 {"Now playing"}
                @if n>0 { span class="live" {(n) (if n==1 {" stream"} else {" streams"}) (format!(" · {total:.1} Mbps"))} }
                @else {span class="sub" {"No active streams"}}
            }
            @for s in active_streams.iter().take(4) {(stream(s))}
            @if n>4 {details {summary class="live-head" {"Show " (n-4) " more"} @for s in &active_streams[4..] {(stream(s))} }}
        }
        section {
            div class="line activity" { h2 {"Activity"} (range_picker(data.range,"/")) }
            div class="panel" {
                @if data.total_plays==0 {
                    div class="panel-body" {"No sessions in this period. " a class="row-link" href="/?range=all" {"Show all history"} }
                } @else {
                    dl {
                        @for (name,val,delta) in [
                            ("Watch time",format!("{:.1} h",data.total_watch_secs as f64/3600.),data.watch_delta_pct),
                            ("Sessions",fmt_int(data.total_plays),data.plays_delta_pct),
                            ("Viewers",data.active_users.to_string(),data.users_delta_pct)] {
                            div { dt {(name)} dd {(val)} @if let Some(p)=delta { small {(format!("{p:+.1}% vs prior {}",data.range.code()))} } }
                        }
                        div {dt {"Direct play"} dd {(format!("{:.1}%",data.direct_play_pct))} small {(data.transcode_count) " transcodes"}}
                    }
                    (daily(data))
                    div class="panel-body sub" {(format!("{:.1}% average completion · {:.1} GB estimated data",data.avg_completion_pct,data.est_total_data_gb))}
                }
            }
        }
        @if data.total_plays>0 {
            section class="panel" {
                div class="panel-head" {h2 {"Network load"} span class="sub" {"Peak streams · " (data.peak_concurrent_streams) "  /  Peak bandwidth · " (format!("{:.1} Mbps",data.peak_bandwidth_mbps))}}
                div class="panel-body" {
                    div class="chart-legend-inline" {span style="color:var(--cyan)" {"Streams"} span style="color:var(--rose)" {"Transcodes"} span style="color:var(--amber)" {"Dashed · Mbps"}}
                    (render_concurrency_bandwidth_chart(&data.concurrency_series,185))
                }
            }
        (crate::ui::layout::preferences(&data.preferences))
        section class="panel" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Viewers" }
                    div class="panel-sub" { "Select a viewer for their timeline and preferences." }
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
                            th { "Peak Hr" }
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
                                        div style=(format!("width:{:.1}%; background:{}", (u.episode_secs as f64 / tot) * 100.0, MediaType::Episode.color())) {}
                                        div style=(format!("width:{:.1}%; background:{}", (u.movie_secs as f64 / tot) * 100.0, MediaType::Movie.color())) {}
                                        div style=(format!("width:{:.1}%; background:{}", (u.audio_secs as f64 / tot) * 100.0, MediaType::Audio.color())) {}
                                    }
                                }
                                td class="mono" {
                                    span class=(if u.transcode_pct > 40.0 { "pill pill-rose" } else if u.transcode_pct > 15.0 { "pill pill-amber" } else { "pill pill-emerald" }) {
                                        (format!("{:.0}%", u.transcode_pct))
                                    }
                                }
                                td class="mono" { (format!("{:02}:00", u.peak_hour)) }
                                td style="color:var(--text-muted);" { (u.top_client) " · " (u.top_device) }
                                td { (render_sparkline(&u.sparkline_14d, "#74d6bd", 92, 24)) }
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
        section class="grid-2" {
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
        }        // Full-Width 365-Day Activity Calendar Heatmap
        section class="panel" {
            div class="panel-head" {
                h2 class="panel-title" { "Watch calendar" }
                span class="panel-sub mono" { "Last 365 days" }
            }
            div class="panel-body" {
                (render_calendar_heatmap(&data.calendar_days))
            }
        }

        // Temporal Habits + Stream Decisions Row
        section class="grid-main-side" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Viewing patterns" }
                    span class="panel-sub mono" { "By hour and weekday · UTC" }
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
        section class="grid-3" {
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
                    @if data.sources_breakdown.len() > 1 {
                        div style="border-top:1px solid var(--border); padding-top:10px;" {
                            div style="font-size:12px; color:var(--text-dim); margin-bottom:6px;" class="mono" { "TELEMETRY PROVENANCE" }
                            (render_horizontal_bars(&data.sources_breakdown))
                        }
                    }
                }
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
