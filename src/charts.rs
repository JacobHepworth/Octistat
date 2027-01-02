use std::f64::consts::PI;
use std::fmt::Write as _;

use chrono::{Datelike, NaiveDate};
use maud::{Markup, PreEscaped, html};

use crate::models::{
    BreakdownBucket, ConcurrencyPoint, DailyMediaStack, MediaType, PlayMethod, UserSwimlaneDay,
};
use crate::ui::overview::url_enc;

pub fn fmt_duration_short(secs: i64) -> String {
    let s = secs.max(0);
    let hours = s / 3600;
    let mins = (s % 3600) / 60;
    if hours >= 100 {
        format!("{hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else if mins > 0 {
        format!("{mins}m")
    } else {
        format!("{s}s")
    }
}

pub fn fmt_hours_decimal(secs: i64) -> String {
    let h = secs.max(0) as f64 / 3600.0;
    format!("{h:.1} h")
}

/// Optional History filters applied when a chart datapoint is opened.
#[derive(Clone, Copy, Default)]
pub struct ChartScope<'a> {
    pub user_id: Option<&'a str>,
    pub search: Option<&'a str>,
}

/// History URL for one day, or for the month when `monthly` is true.
pub fn history_period_href(date: NaiveDate, monthly: bool, scope: ChartScope<'_>) -> String {
    let mut href = if monthly {
        format!("/history?range=all&month={}", date.format("%Y-%m"))
    } else {
        format!("/history?range=all&date={}", date.format("%Y-%m-%d"))
    };
    if let Some(uid) = scope.user_id.filter(|id| !id.is_empty()) {
        href.push_str("&user_id=");
        href.push_str(&url_enc(uid));
    }
    if let Some(q) = scope.search.filter(|q| !q.is_empty()) {
        href.push_str("&q=");
        href.push_str(&url_enc(q));
    }
    href
}

pub fn media_title_href(title: &str) -> String {
    format!("/media?title={}", url_enc(title))
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for c in raw.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// The CSS color for a stored chart color, so charts follow the selected theme.
/// Stored colors stay as hex because the API returns them.
pub fn themed(color: &str) -> String {
    let name = match color {
        "#74d6bd" => "--tv",
        "#86a6df" => "--film",
        "#e6bf83" => "--audio",
        "#c3b4d6" => "--live",
        "#fc9999" => "--rose",
        "#94a3b8" => "--other",
        // Color vision settings replace these one by one.
        _ => {
            let name = color.trim_start_matches('#');
            return format!("var(--c-{name},color-mix(in srgb,{color},#000 var(--deepen)))");
        }
    };
    format!("var({name})")
}

/// 1. Compact SVG Sparkline (area + stroke + endpoint dot)
pub fn render_sparkline(values: &[f64], width: u32, height: u32) -> Markup {
    let w = width as f64;
    let h = height as f64;
    let pad = 3.0;

    if values.is_empty() {
        return html! {
            svg class="sparkline" viewBox=(format!("0 0 {width} {height}")) width=(width) height=(height) {}
        };
    }

    let max_v = values.iter().copied().fold(0.0f64, f64::max).max(0.001);
    let n = values.len();
    let step = if n > 1 {
        (w - pad * 2.0) / ((n - 1) as f64)
    } else {
        0.0
    };

    let mut line_pts = String::new();
    let mut last_x = pad;
    let mut last_y = h - pad;

    for (i, v) in values.iter().enumerate() {
        let x = pad + (i as f64) * step;
        let norm = (v / max_v).clamp(0.0, 1.0);
        let y = (h - pad) - norm * (h - pad * 2.0);
        if i == 0 {
            let _ = write!(line_pts, "M {x:.1} {y:.1}");
        } else {
            let _ = write!(line_pts, " L {x:.1} {y:.1}");
        }
        last_x = x;
        last_y = y;
    }

    let area_pts = format!(
        "{line_pts} L {last_x:.1} {:.1} L {pad:.1} {:.1} Z",
        h - 1.0,
        h - 1.0
    );

    let svg = format!(
        r##"<svg class="sparkline" viewBox="0 0 {width} {height}" width="{width}" height="{height}" preserveAspectRatio="none">
            <defs>
                <linearGradient id="sparkGrad" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stop-color="var(--accent)" stop-opacity="0.34"/>
                    <stop offset="100%" stop-color="var(--accent)" stop-opacity="0.0"/>
                </linearGradient>
            </defs>
            <path d="{area_pts}" fill="url(#sparkGrad)"/>
            <path d="{line_pts}" fill="none" stroke="var(--accent)" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>
            <circle cx="{last_x:.1}" cy="{last_y:.1}" r="2.4" fill="var(--accent)"/>
        </svg>"##
    );
    PreEscaped(svg)
}

/// 2. Stacked Daily Media Watch-Time Chart + Play Count Trend Line
pub fn render_stacked_media_timeline(
    days: &[DailyMediaStack],
    height: u32,
    scope: ChartScope<'_>,
) -> Markup {
    let w = 860.0f64;
    let h = height as f64;
    let pad_l = 46.0;
    let pad_r = 18.0;
    let pad_t = 16.0;
    let pad_b = 28.0;
    let plot_w = w - pad_l - pad_r;
    let plot_h = h - pad_t - pad_b;

    if days.is_empty() {
        return html! { div class="empty-chart" { "No playback activity in selected window" } };
    }

    let max_secs = days
        .iter()
        .map(|d| d.total_secs())
        .max()
        .unwrap_or(3600)
        .max(1800) as f64;
    let max_hours = (max_secs / 3600.0).ceil().max(1.0);
    let scale_secs = max_hours * 3600.0;

    let max_plays = days.iter().map(|d| d.play_count).max().unwrap_or(1).max(1) as f64;

    let mut svg = String::with_capacity(16_384);
    let _ = write!(
        svg,
        r##"<svg class="chart-svg" viewBox="0 0 {w:.0} {h:.0}">"##
    );

    // Horizontal Y-axis gridlines (4 divisions)
    for tick in 0..=4 {
        let frac = tick as f64 / 4.0;
        let y = pad_t + plot_h * (1.0 - frac);
        let hr_val = max_hours * frac;
        let label = if max_hours >= 8.0 {
            format!("{hr_val:.0}h")
        } else {
            format!("{hr_val:.1}h")
        };
        let _ = write!(
            svg,
            r##"<line x1="{pad_l:.1}" y1="{y:.1}" x2="{:.1}" y2="{y:.1}" stroke="rgba(148,163,184,0.11)" stroke-dasharray="3 3"/>
                <text x="{:.1}" y="{:.1}" fill="var(--sub)" font-size="10.5" font-family="var(--font-mono)" text-anchor="end">{label}</text>"##,
            w - pad_r,
            pad_l - 7.0,
            y + 3.5
        );
    }

    let n = days.len();
    let slot_w = plot_w / (n as f64);
    let bar_w = (slot_w * 0.72).clamp(2.5, 22.0);
    let label_every = (n / 8).max(1);

    let mut play_line = String::new();
    let monthly = days.iter().all(|day| day.date.day() == 1) && days.len() > 1;

    for (idx, d) in days.iter().enumerate() {
        let cx = pad_l + (idx as f64 + 0.5) * slot_w;
        let bx = cx - bar_w / 2.0;

        let segments = [
            (d.episode_secs, MediaType::Episode.color()),
            (d.movie_secs, MediaType::Movie.color()),
            (d.audio_secs, MediaType::Audio.color()),
            (d.other_secs, MediaType::LiveTv.color()),
        ];

        let mut cur_bottom = pad_t + plot_h;
        for (secs, col) in segments {
            if secs <= 0 {
                continue;
            }
            let seg_h = ((secs as f64 / scale_secs) * plot_h).max(1.2);
            let y = cur_bottom - seg_h;
            let _ = write!(
                svg,
                r##"<rect class="seg" x="{bx:.2}" y="{y:.2}" width="{bar_w:.2}" height="{seg_h:.2}" rx="1.5" fill="{}" opacity="0.92"/>"##,
                themed(col)
            );
            cur_bottom = y;
        }

        // Play count overlay point
        let py = pad_t + plot_h * (1.0 - (d.play_count as f64 / max_plays) * 0.88);
        if idx == 0 {
            let _ = write!(play_line, "M {cx:.2} {py:.2}");
        } else {
            let _ = write!(play_line, " L {cx:.2} {py:.2}");
        }

        // Invisible full-height hover column with data-tip attribute
        let stamp = if monthly {
            d.date.format("%b %Y").to_string()
        } else {
            d.date.format("%a %b %d, %Y").to_string()
        };
        let tip = xml_escape(&format!(
            "{} · Total {} ({} plays) | TV: {} · Movies: {} · Audio: {}",
            stamp,
            fmt_duration_short(d.total_secs()),
            d.play_count,
            fmt_duration_short(d.episode_secs),
            fmt_duration_short(d.movie_secs),
            fmt_duration_short(d.audio_secs)
        ));
        let hx = pad_l + (idx as f64) * slot_w;
        let href = xml_escape(&history_period_href(d.date, monthly, scope));
        let _ = write!(
            svg,
            r##"<a href="{href}" data-tip="{tip}" aria-label="{tip}"><rect class="hover-col" x="{hx:.2}" y="{pad_t:.1}" width="{slot_w:.2}" height="{plot_h:.1}" fill="transparent"><title>{tip}</title></rect></a>"##
        );

        if idx % label_every == 0 || idx == n - 1 {
            let dlbl = if monthly {
                d.date.format("%b %Y")
            } else {
                d.date.format("%b %d")
            };
            let _ = write!(
                svg,
                r##"<text x="{cx:.1}" y="{:.1}" fill="var(--sub)" font-size="10" font-family="var(--font-mono)" text-anchor="middle">{dlbl}</text>"##,
                h - 7.0
            );
        }
    }

    // Overlay crisp play-count trend line
    if !play_line.is_empty() {
        let _ = write!(
            svg,
            r##"<path d="{play_line}" fill="none" stroke="var(--ink)" stroke-opacity="0.55" stroke-width="1.4" stroke-dasharray="3 2" pointer-events="none"/>"##
        );
    }

    svg.push_str("</svg>");
    PreEscaped(svg)
}

pub fn genre_breakdown(shares: &[crate::preferences::Share], limit: usize) -> Vec<BreakdownBucket> {
    const COLORS: &[&str] = &[
        "#74d6bd", "#86a6df", "#e6bf83", "#c3b4d6", "#fc9999", "#7dd3fc", "#f0abfc", "#bef264",
    ];
    let mut rows: Vec<BreakdownBucket> = shares
        .iter()
        .take(limit)
        .enumerate()
        .map(|(idx, share)| BreakdownBucket {
            label: share.label.clone(),
            count: 0,
            duration_secs: share.seconds.round() as i64,
            color: COLORS[idx % COLORS.len()].to_string(),
        })
        .collect();
    let other_secs: f64 = shares.iter().skip(limit).map(|share| share.seconds).sum();
    if other_secs > 0.0 {
        rows.push(BreakdownBucket {
            label: "Other".to_string(),
            count: 0,
            duration_secs: other_secs.round() as i64,
            color: "#94a3b8".to_string(),
        });
    }
    rows
}

/// 3. Concurrent Streams & Bandwidth Telemetry Area Chart
pub fn render_concurrency_bandwidth_chart(points: &[ConcurrencyPoint], height: u32) -> Markup {
    let w = 620.0f64;
    let h = height as f64;
    let pad_l = 38.0;
    let pad_r = 44.0;
    let pad_t = 16.0;
    let pad_b = 26.0;
    let plot_w = w - pad_l - pad_r;
    let plot_h = h - pad_t - pad_b;

    if points.is_empty() {
        return html! { div class="empty-chart" { "No concurrency intervals recorded" } };
    }

    let max_streams = points
        .iter()
        .map(|p| p.total_streams)
        .max()
        .unwrap_or(1)
        .max(2) as f64;
    let max_mbps = points.iter().map(|p| p.total_mbps).fold(10.0f64, f64::max);

    let mut svg = String::with_capacity(12_000);
    let _ = write!(
        svg,
        r##"<svg class="chart-svg" viewBox="0 0 {w:.0} {h:.0}">
            <defs>
                <linearGradient id="concGrad" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stop-color="var(--accent)" stop-opacity="0.35"/>
                    <stop offset="100%" stop-color="var(--accent)" stop-opacity="0.02"/>
                </linearGradient>
                <linearGradient id="tcGrad" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stop-color="var(--rose)" stop-opacity="0.40"/>
                    <stop offset="100%" stop-color="var(--rose)" stop-opacity="0.02"/>
                </linearGradient>
            </defs>"##
    );

    for t in 0..=3 {
        let frac = t as f64 / 3.0;
        let y = pad_t + plot_h * (1.0 - frac);
        let s_val = (max_streams * frac).round() as i64;
        let m_val = max_mbps * frac;
        let _ = write!(
            svg,
            r##"<line x1="{pad_l:.1}" y1="{y:.1}" x2="{:.1}" y2="{y:.1}" stroke="rgba(148,163,184,0.10)" stroke-dasharray="3 3"/>
                <text x="{:.1}" y="{:.1}" fill="var(--accent)" font-size="10" font-family="var(--font-mono)" text-anchor="end">{s_val}</text>
                <text x="{:.1}" y="{:.1}" fill="var(--amber)" font-size="10" font-family="var(--font-mono)" text-anchor="start">{m_val:.0}M</text>"##,
            w - pad_r,
            pad_l - 6.0,
            y + 3.5,
            w - pad_r + 6.0,
            y + 3.5
        );
    }

    let n = points.len();
    let step = if n > 1 {
        plot_w / ((n - 1) as f64)
    } else {
        plot_w
    };
    let base_y = pad_t + plot_h;

    let mut total_line = String::new();
    let mut tc_line = String::new();
    let mut mbps_line = String::new();

    for (i, p) in points.iter().enumerate() {
        let x = pad_l + (i as f64) * step;
        let y_tot = base_y - (p.total_streams as f64 / max_streams) * plot_h;
        let y_tc = base_y - (p.transcode_streams as f64 / max_streams) * plot_h;
        let y_mb = base_y - (p.total_mbps / max_mbps).clamp(0.0, 1.0) * plot_h;

        let cmd = if i == 0 { "M" } else { "L" };
        let _ = write!(total_line, " {cmd} {x:.2} {y_tot:.2}");
        let _ = write!(tc_line, " {cmd} {x:.2} {y_tc:.2}");
        let _ = write!(mbps_line, " {cmd} {x:.2} {y_mb:.2}");
    }

    let last_x = pad_l + ((n.saturating_sub(1)) as f64) * step;
    let total_area = format!("{total_line} L {last_x:.2} {base_y:.2} L {pad_l:.2} {base_y:.2} Z");
    let tc_area = format!("{tc_line} L {last_x:.2} {base_y:.2} L {pad_l:.2} {base_y:.2} Z");

    let _ = write!(
        svg,
        r##"<path d="{total_area}" fill="url(#concGrad)"/>
            <path d="{total_line}" fill="none" stroke="var(--accent)" stroke-width="2"/>
            <path d="{tc_area}" fill="url(#tcGrad)"/>
            <path d="{tc_line}" fill="none" stroke="var(--rose)" stroke-width="1.5"/>
            <path d="{mbps_line}" fill="none" stroke="var(--amber)" stroke-width="1.5" stroke-dasharray="4 2"/>"##
    );

    let col_w = plot_w / (n as f64);
    let lbl_every = (n / 6).max(1);
    for (i, p) in points.iter().enumerate() {
        let cx = pad_l + (i as f64) * step;
        let hx = pad_l + (i as f64) * col_w;
        let tip = xml_escape(&format!(
            "{} · Peak {} concurrent streams ({} transcoding) · {:.1} Mbps peak throughput",
            p.label, p.total_streams, p.transcode_streams, p.total_mbps
        ));
        let href = xml_escape(&history_period_href(p.date, false, ChartScope::default()));
        let _ = write!(
            svg,
            r##"<a href="{href}" data-tip="{tip}" aria-label="{tip}"><rect class="hover-col" x="{hx:.2}" y="{pad_t:.1}" width="{col_w:.2}" height="{plot_h:.1}" fill="transparent"><title>{tip}</title></rect></a>"##
        );
        if i % lbl_every == 0 || i == n - 1 {
            let lbl = xml_escape(&p.label);
            let _ = write!(
                svg,
                r##"<text x="{cx:.1}" y="{:.1}" fill="var(--sub)" font-size="9.5" font-family="var(--font-mono)" text-anchor="middle">{lbl}</text>"##,
                h - 6.0
            );
        }
    }

    svg.push_str("</svg>");
    PreEscaped(svg)
}

/// 4. 7×24 Hour-of-Day × Day-of-Week Activity Heatmap Matrix
pub fn render_weekday_hour_heatmap(matrix: &[[i64; 24]; 7]) -> Markup {
    let weekdays = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let max_cell = matrix
        .iter()
        .flat_map(|r| r.iter())
        .copied()
        .max()
        .unwrap_or(0)
        .max(1) as f64;

    let cell_w = 21.0;
    let cell_h = 18.0;
    let gap = 3.0;
    let pad_l = 36.0;
    let pad_t = 20.0;
    let w = pad_l + 24.0 * (cell_w + gap) + 6.0;
    let h = pad_t + 7.0 * (cell_h + gap) + 6.0;

    let mut svg = String::with_capacity(18_000);
    let _ = write!(
        svg,
        r##"<svg class="chart-svg heatmap-svg" viewBox="0 0 {w:.0} {h:.0}">"##
    );

    for hr in (0..24).step_by(2) {
        let x = pad_l + (hr as f64) * (cell_w + gap) + cell_w / 2.0;
        let _ = write!(
            svg,
            r##"<text x="{x:.1}" y="13" fill="var(--sub)" font-size="9.5" font-family="var(--font-mono)" text-anchor="middle">{hr:02}h</text>"##
        );
    }

    for (wd, row) in matrix.iter().enumerate() {
        let y = pad_t + (wd as f64) * (cell_h + gap);
        let _ = write!(
            svg,
            r##"<text x="{:.1}" y="{:.1}" fill="var(--sub)" font-size="10" font-family="var(--font-mono)" text-anchor="end">{}</text>"##,
            pad_l - 7.0,
            y + cell_h * 0.72,
            weekdays[wd]
        );

        for (hr, &secs) in row.iter().enumerate() {
            let x = pad_l + (hr as f64) * (cell_w + gap);
            let intensity = (secs as f64 / max_cell).clamp(0.0, 1.0);
            let fill = heat_color(intensity);
            let tip = xml_escape(&format!(
                "{} {:02}:00–{:02}:59 · {} watched",
                weekdays[wd],
                hr,
                hr,
                fmt_duration_short(secs)
            ));
            let _ = write!(
                svg,
                r##"<rect class="heat-cell" x="{x:.1}" y="{y:.1}" width="{cell_w:.1}" height="{cell_h:.1}" rx="3.2" fill="{fill}" data-tip="{tip}"><title>{tip}</title></rect>"##
            );
        }
    }

    svg.push_str("</svg>");
    PreEscaped(svg)
}

/// 5. 365-Day Daily Watch Intensity Calendar Heatmap (Global & Per-User)
pub fn render_calendar_heatmap(days: &[(NaiveDate, i64)], scope: ChartScope<'_>) -> Markup {
    if days.is_empty() {
        return html! { div class="empty-chart" { "No calendar data" } };
    }

    let max_secs = days.iter().map(|(_, s)| *s).max().unwrap_or(0).max(1800) as f64;

    let cell = 12.0f64;
    let gap = 2.8f64;
    let step = cell + gap;
    let pad_l = 28.0;
    let pad_t = 18.0;

    // Align first day to its Monday-0 weekday row
    let first_wd = days[0].0.weekday().num_days_from_monday() as usize;
    let total_slots = first_wd + days.len();
    let num_weeks = total_slots.div_ceil(7);

    let w = pad_l + (num_weeks as f64) * step + 8.0;
    let h = pad_t + 7.0 * step + 6.0;

    let mut svg = String::with_capacity(28_000);
    let _ = write!(
        svg,
        r##"<svg class="chart-svg calendar-svg" viewBox="0 0 {w:.0} {h:.0}">"##
    );

    for (wd, lbl) in [(0, "Mon"), (2, "Wed"), (4, "Fri"), (6, "Sun")] {
        let y = pad_t + (wd as f64) * step + cell * 0.8;
        let _ = write!(
            svg,
            r##"<text x="{:.1}" y="{y:.1}" fill="var(--sub)" font-size="9" font-family="var(--font-mono)" text-anchor="end">{lbl}</text>"##,
            pad_l - 5.0
        );
    }

    let mut last_month = 0u32;
    for (idx, (date, secs)) in days.iter().enumerate() {
        let slot = first_wd + idx;
        let col = slot / 7;
        let row = slot % 7;
        let x = pad_l + (col as f64) * step;
        let y = pad_t + (row as f64) * step;

        if date.month() != last_month && col < num_weeks.saturating_sub(2) {
            last_month = date.month();
            let mlbl = date.format("%b");
            let _ = write!(
                svg,
                r##"<text x="{x:.1}" y="12" fill="var(--sub)" font-size="9.5" font-family="var(--font-mono)">{mlbl}</text>"##
            );
        }

        let norm = (*secs as f64 / max_secs).clamp(0.0, 1.0);
        let fill = heat_color(norm);
        let tip = xml_escape(&format!(
            "{} · {}",
            date.format("%a %b %d, %Y"),
            if *secs > 0 {
                format!("{} watched", fmt_duration_short(*secs))
            } else {
                "No playback".to_string()
            }
        ));
        let href = xml_escape(&history_period_href(*date, false, scope));
        let _ = write!(
            svg,
            r##"<a href="{href}" data-tip="{tip}" aria-label="{tip}"><rect class="heat-cell" x="{x:.1}" y="{y:.1}" width="{cell:.1}" height="{cell:.1}" rx="2.4" fill="{fill}"><title>{tip}</title></rect></a>"##
        );
    }

    svg.push_str("</svg>");
    PreEscaped(svg)
}

/// 6. Multi-Segment Vector Donut Chart + Tabular Legend
pub fn render_donut_chart(
    buckets: &[BreakdownBucket],
    center_value: &str,
    center_sub: &str,
) -> Markup {
    let total_secs: i64 = buckets.iter().map(|b| b.duration_secs.max(b.count)).sum();
    let total_plays: i64 = buckets.iter().map(|b| b.count).sum();
    let duration_total: i64 = buckets.iter().map(|b| b.duration_secs).sum();

    let size = 156.0f64;
    let cx = size / 2.0;
    let cy = size / 2.0;
    let r = 58.0f64;
    let circumference = 2.0 * PI * r;

    let mut ring_svg = String::with_capacity(2048);
    let _ = write!(
        ring_svg,
        r##"<svg class="donut-svg" viewBox="0 0 {size:.0} {size:.0}" width="156" height="156">
            <circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="none" stroke="rgba(148,163,184,0.12)" stroke-width="16"/>"##
    );

    if total_secs > 0 {
        let mut offset = 0.0f64;
        for b in buckets {
            let weight = b.duration_secs.max(b.count) as f64;
            if weight <= 0.0 {
                continue;
            }
            let seg_len = (weight / total_secs as f64) * circumference;
            let tip = xml_escape(&format!(
                "{}: {} plays · {}",
                b.label,
                b.count,
                fmt_duration_short(b.duration_secs)
            ));
            let _ = write!(
                ring_svg,
                r##"<circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="none" stroke="{}" stroke-width="16"
                    stroke-dasharray="{:.2} {:.2}" stroke-dashoffset="{:.2}"
                    transform="rotate(-90 {cx:.1} {cy:.1})" data-tip="{tip}">
                    <title>{tip}</title>
                </circle>"##,
                themed(&b.color),
                (seg_len - 1.5).max(0.5),
                circumference,
                -offset
            );
            offset += seg_len;
        }
    }

    let cv = xml_escape(center_value);
    let cs = xml_escape(center_sub);
    let _ = write!(
        ring_svg,
        r##"<text x="{cx:.1}" y="{:.1}" fill="var(--ink)" font-size="18" font-weight="700" font-family="var(--font-mono)" text-anchor="middle">{cv}</text>
            <text x="{cx:.1}" y="{:.1}" fill="var(--sub)" font-size="9.5" font-family="var(--font-mono)" text-anchor="middle">{cs}</text>
        </svg>"##,
        cy + 1.0,
        cy + 16.0
    );

    html! {
        div class="donut-layout" {
            div class="donut-figure" { (PreEscaped(ring_svg)) }
            div class="donut-legend" {
                @for b in buckets {
                    @let pct = if total_plays > 0 {
                        (b.count as f64 / total_plays as f64) * 100.0
                    } else if duration_total > 0 {
                        (b.duration_secs as f64 / duration_total as f64) * 100.0
                    } else {
                        0.0
                    };
                    div class="legend-row" {
                        span class="legend-swatch" style=(format!("background:{}", themed(&b.color))) {}
                        span class="legend-label" { (b.label) }
                        span class="legend-meta mono" {
                            @if b.count > 0 { (b.count) " · " }
                            (fmt_duration_short(b.duration_secs))
                        }
                        span class="legend-pct mono" { (format!("{pct:.0}%")) }
                    }
                }
            }
        }
    }
}

/// 7. 24-Hour Radial Circadian Viewing Clock (Polar Histogram)
pub fn render_polar_clock_24h(hourly_secs: &[i64; 24]) -> Markup {
    let size = 210.0f64;
    let cx = size / 2.0;
    let cy = size / 2.0;
    let inner_r = 24.0;
    let max_r = 82.0;
    let max_val = hourly_secs.iter().copied().max().unwrap_or(0).max(1) as f64;

    let mut svg = String::with_capacity(8192);
    let _ = write!(
        svg,
        r##"<svg class="polar-svg" viewBox="0 0 {size:.0} {size:.0}" width="210" height="210">"##
    );

    // Reference concentric rings
    for ring in [0.33, 0.66, 1.0] {
        let r = inner_r + (max_r - inner_r) * ring;
        let _ = write!(
            svg,
            r##"<circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="none" stroke="rgba(148,163,184,0.12)" stroke-dasharray="2 2"/>"##
        );
    }

    // 24 radial wedges (00:00 at top -90 deg)
    let sector_deg = 360.0 / 24.0;
    for (hr, &secs) in hourly_secs.iter().enumerate() {
        let norm = (secs as f64 / max_val).sqrt().clamp(0.06, 1.0);
        let r_out = inner_r + (max_r - inner_r) * if secs == 0 { 0.05 } else { norm };
        let a0 = ((hr as f64) * sector_deg - 90.0 + 1.2).to_radians();
        let a1 = (((hr + 1) as f64) * sector_deg - 90.0 - 1.2).to_radians();

        let x0_in = cx + inner_r * a0.cos();
        let y0_in = cy + inner_r * a0.sin();
        let x0_out = cx + r_out * a0.cos();
        let y0_out = cy + r_out * a0.sin();
        let x1_out = cx + r_out * a1.cos();
        let y1_out = cy + r_out * a1.sin();
        let x1_in = cx + inner_r * a1.cos();
        let y1_in = cy + inner_r * a1.sin();

        let fill = if secs == 0 {
            "rgba(148,163,184,0.10)"
        } else {
            heat_color((secs as f64 / max_val).clamp(0.15, 1.0))
        };
        let tip = xml_escape(&format!(
            "{hr:02}:00–{hr:02}:59 · {} watched",
            fmt_duration_short(secs)
        ));
        let _ = write!(
            svg,
            r##"<path d="M {x0_in:.2} {y0_in:.2} L {x0_out:.2} {y0_out:.2} A {r_out:.2} {r_out:.2} 0 0 1 {x1_out:.2} {y1_out:.2} L {x1_in:.2} {y1_in:.2} A {inner_r:.2} {inner_r:.2} 0 0 0 {x0_in:.2} {y0_in:.2} Z"
                fill="{fill}" data-tip="{tip}"><title>{tip}</title></path>"##
        );
    }

    // Compass hour markers: 00h, 06h, 12h, 18h
    for (hr, lbl, dx, dy) in [
        (0, "00h", 0.0, -92.0),
        (6, "06h", 94.0, 3.5),
        (12, "12h", 0.0, 98.0),
        (18, "18h", -94.0, 3.5),
    ] {
        let _ = hr;
        let _ = write!(
            svg,
            r##"<text x="{:.1}" y="{:.1}" fill="var(--sub)" font-size="9.5" font-family="var(--font-mono)" text-anchor="middle">{lbl}</text>"##,
            cx + dx,
            cy + dy
        );
    }

    let peak_hr = hourly_secs
        .iter()
        .enumerate()
        .max_by_key(|(_, v)| *v)
        .map(|(h, _)| h)
        .unwrap_or(20);
    let _ = write!(
        svg,
        r##"<circle cx="{cx:.1}" cy="{cy:.1}" r="21" fill="var(--well)" stroke="rgba(148,163,184,0.18)"/>
            <text x="{cx:.1}" y="{:.1}" fill="var(--ink)" font-size="11" font-weight="700" font-family="var(--font-mono)" text-anchor="middle">{peak_hr:02}:00</text>
            <text x="{cx:.1}" y="{:.1}" fill="var(--sub)" font-size="7.5" font-family="var(--font-mono)" text-anchor="middle">PEAK</text>
        </svg>"##,
        cy + 0.5,
        cy + 10.5
    );

    PreEscaped(svg)
}

/// 8. Horizontal Proportional Telemetry Bars (Codecs, Resolutions, Clients, Devices, Sources)
pub fn render_horizontal_bars(buckets: &[BreakdownBucket]) -> Markup {
    if buckets.is_empty() {
        return html! { div class="empty-mini" { "No telemetry yet" } };
    }
    let max_w = buckets
        .iter()
        .map(|b| b.duration_secs.max(b.count))
        .max()
        .unwrap_or(1)
        .max(1) as f64;
    let total_count: i64 = buckets.iter().map(|b| b.count).sum::<i64>().max(1);

    html! {
        div class="hbar-list" {
            @for b in buckets {
                @let weight = b.duration_secs.max(b.count) as f64;
                @let width_pct = ((weight / max_w) * 100.0).clamp(3.0, 100.0);
                @let share_pct = (b.count as f64 / total_count as f64) * 100.0;
                div class="hbar-item" {
                    div class="hbar-head" {
                        span class="hbar-label" { (b.label) }
                        span class="hbar-stats mono" {
                            (b.count) " plays · " (fmt_duration_short(b.duration_secs)) " · "
                            strong { (format!("{share_pct:.0}%")) }
                        }
                    }
                    div class="hbar-track" {
                        div class="hbar-fill" style=(format!("width:{width_pct:.1}%; background:{}", themed(&b.color))) {}
                    }
                }
            }
        }
    }
}

/// 9. Per-User 24-Hour (`00:00` → `24:00`) Multi-Day Swimlane / Gantt Playback Timeline!
pub fn render_user_swimlane_timeline(days: &[UserSwimlaneDay], user_id: &str) -> Markup {
    if days.is_empty() {
        return html! { div class="empty-chart" { "No sessions recorded for swimlane timeline" } };
    }

    let pad_l = 108.0f64;
    let pad_r = 68.0f64;
    let pad_t = 24.0f64;
    let row_h = 26.0f64;
    let row_gap = 5.0f64;
    let w = 920.0f64;
    let plot_w = w - pad_l - pad_r;
    let h = pad_t + (days.len() as f64) * (row_h + row_gap) + 12.0;

    let mut svg = String::with_capacity(28_000);
    let _ = write!(
        svg,
        r##"<svg class="chart-svg swimlane-svg" viewBox="0 0 {w:.0} {h:.0}">"##
    );

    // 24-hour vertical gridlines every 3 hours (00:00, 03:00, ..., 24:00)
    for hr in (0..=24).step_by(3) {
        let x = pad_l + (hr as f64 / 24.0) * plot_w;
        let _ = write!(
            svg,
            r##"<line x1="{x:.1}" y1="{:.1}" x2="{x:.1}" y2="{:.1}" stroke="rgba(148,163,184,0.13)" stroke-dasharray="2 3"/>
                <text x="{x:.1}" y="15" fill="var(--sub)" font-size="10" font-family="var(--font-mono)" text-anchor="middle">{hr:02}:00</text>"##,
            pad_t - 4.0,
            h - 6.0
        );
    }

    for (r_idx, day) in days.iter().enumerate() {
        let y = pad_t + (r_idx as f64) * (row_h + row_gap);
        let date_lbl = day.date.format("%a %b %d");
        let is_weekend = matches!(
            day.date.weekday(),
            chrono::Weekday::Sat | chrono::Weekday::Sun
        );
        let label_color = if is_weekend {
            "var(--ink)"
        } else {
            "var(--sub)"
        };
        let day_href = xml_escape(&history_period_href(
            day.date,
            false,
            ChartScope {
                user_id: Some(user_id),
                search: None,
            },
        ));
        let day_tip = xml_escape(&format!(
            "{} · {} watched",
            day.date.format("%a %b %d, %Y"),
            fmt_duration_short(day.total_watch_secs)
        ));

        // Swimlane track background
        let _ = write!(
            svg,
            r##"<rect x="{pad_l:.1}" y="{y:.1}" width="{plot_w:.1}" height="{row_h:.1}" rx="4" fill="var(--well)" stroke="rgba(148,163,184,0.07)"/>
                <a href="{day_href}" data-tip="{day_tip}" aria-label="{day_tip}"><text x="{:.1}" y="{:.1}" fill="{label_color}" font-size="10.5" font-family="var(--font-mono)" text-anchor="end">{date_lbl}</text></a>"##,
            pad_l - 10.0,
            y + row_h * 0.65
        );

        for seg in &day.segments {
            let x0 = pad_l + (seg.start_minute_of_day / 1440.0) * plot_w;
            let x1 = pad_l + (seg.end_minute_of_day / 1440.0) * plot_w;
            let bw = (x1 - x0).max(4.5);
            let fill = themed(seg.media_type.color());
            let on_fill = if seg.media_type == MediaType::Movie {
                "var(--on-film,var(--on-series))"
            } else {
                "var(--on-series)"
            };
            let transcode = if seg.play_method == PlayMethod::Transcode {
                "transcode"
            } else {
                ""
            };
            let stroke = if seg.play_method == PlayMethod::Transcode {
                "var(--rose)"
            } else if seg.play_method == PlayMethod::DirectStream {
                "var(--amber)"
            } else {
                "rgba(255,255,255,0.22)"
            };
            let stroke_w = if seg.play_method == PlayMethod::Transcode {
                "1.6"
            } else {
                "0.8"
            };

            let full_name = if let Some(ref sub) = seg.subtitle {
                format!("{sub} — {}", seg.title)
            } else {
                seg.title.clone()
            };
            let tip = xml_escape(&format!(
                "{}–{} · {} ({}) | {} · {} · {} on {} · {:.0}% watched · [{}]",
                seg.started_label,
                seg.ended_label,
                full_name,
                fmt_duration_short(seg.duration_secs),
                seg.play_method.label(),
                seg.codec_summary,
                seg.client_name,
                seg.device_name,
                seg.percent_complete,
                seg.source_badge
            ));

            let by = y + 3.0;
            let bh = row_h - 6.0;
            let title_href = xml_escape(&media_title_href(&seg.media_title));
            let _ = write!(
                svg,
                r##"<a class="swim-block" href="{title_href}" data-tip="{tip}" aria-label="{tip}">
                    <rect class="{transcode}" x="{x0:.2}" y="{by:.2}" width="{bw:.2}" height="{bh:.2}" rx="3.2" fill="{fill}" fill-opacity="0.86" stroke="{stroke}" stroke-width="{stroke_w}"/>
                    <title>{tip}</title>"##
            );

            // Render inline clipped title if block is wide enough
            if bw >= 44.0 {
                let max_chars = ((bw - 10.0) / 5.8) as usize;
                let short_lbl: String = seg
                    .subtitle
                    .as_deref()
                    .unwrap_or(&seg.title)
                    .chars()
                    .take(max_chars.max(4))
                    .collect();
                let esc_lbl = xml_escape(&short_lbl);
                let _ = write!(
                    svg,
                    r##"<text x="{:.2}" y="{:.2}" fill="{on_fill}" font-size="9.5" font-weight="600" font-family="var(--font-sans)" pointer-events="none">{esc_lbl}</text>"##,
                    x0 + 5.0,
                    y + row_h * 0.65
                );
            }
            svg.push_str("</a>");
        }

        // Right-hand daily total duration pill
        let tot_lbl = if day.total_watch_secs > 0 {
            fmt_duration_short(day.total_watch_secs)
        } else {
            "—".to_string()
        };
        let tot_col = if day.total_watch_secs > 0 {
            "var(--ink)"
        } else {
            "var(--border-strong)"
        };
        let _ = write!(
            svg,
            r##"<text x="{:.1}" y="{:.1}" fill="{tot_col}" font-size="10" font-family="var(--font-mono)" text-anchor="start">{tot_lbl}</text>"##,
            w - pad_r + 10.0,
            y + row_h * 0.65
        );
    }

    svg.push_str("</svg>");
    PreEscaped(svg)
}

fn heat_color(norm: f64) -> &'static str {
    if norm <= 0.001 {
        "var(--heat-0)"
    } else if norm < 0.25 {
        "var(--heat-1)"
    } else if norm < 0.52 {
        "var(--heat-2)"
    } else if norm < 0.78 {
        "var(--heat-3)"
    } else {
        "var(--heat-4)"
    }
}
