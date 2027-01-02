use chrono_tz::Tz;
use maud::{DOCTYPE, Markup, PreEscaped, html};

use crate::models::{DatabaseHealth, MediaServer, TimeRange};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    Overview,
    Users,
    Libraries,
    Telemetry,
    History,
    Import,
}

pub struct PageShell<'a> {
    pub title: &'a str,
    pub active_tab: NavTab,
    pub range: TimeRange,
    pub range_base_path: &'a str,
    pub show_range_picker: bool,
    pub health: &'a DatabaseHealth,
    /// Connection details are only shown on administrator pages.
    pub servers: Option<&'a [MediaServer]>,
    pub recorder_alive: bool,
    pub flash: Option<&'a str>,
}

pub static OCTOPUS_FAVICON_URI: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "data:image/svg+xml,{}",
        crate::ui::overview::url_enc(include_str!("octistat.svg"))
    )
});

pub fn render_octopus_icon(size: u32) -> Markup {
    html! { img src=(OCTOPUS_FAVICON_URI.as_str()) alt="" width=(size) height=(size); }
}

/// Color vision settings, matched by `data-vision` in the stylesheet.
const VISIONS: [(&str, &str); 5] = [
    ("", "Standard colors"),
    ("protan", "Protanopia or protanomaly (red)"),
    ("deutan", "Deuteranopia or deuteranomaly (green)"),
    ("tritan", "Tritanopia or tritanomaly (blue)"),
    ("mono", "Achromatopsia (no color)"),
];

/// Theme names as stored in the browser and matched by `data-theme` in the stylesheet.
/// The empty name is the default.
const THEMES: [(&str, &str); 5] = [
    ("", "Ink"),
    ("abyss", "Abyss"),
    ("kelp", "Kelp"),
    ("anemone", "Anemone"),
    ("shoreline", "Shoreline (light)"),
];

/// The Appearance settings. Each browser keeps its own, so viewers can change them too.
pub fn render_appearance() -> Markup {
    html! {
        section class="panel" id="appearance" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Appearance" }
                    div class="panel-sub" { "Applies right away and is saved in this browser only, including for the sign-in page" }
                }
            }
            div class="panel-body look" {
                div class="form-grid" {
                    div class="field" {
                        label for="look-theme" { "Theme" }
                        select id="look-theme" data-look="theme" autocomplete="off" disabled {
                            @for (value, label) in THEMES { option value=(value) { (label) } }
                        }
                    }
                    div class="field" {
                        label for="look-vision" { "Color vision" }
                        select id="look-vision" data-look="vision" autocomplete="off" disabled {
                            @for (value, label) in VISIONS { option value=(value) { (label) } }
                        }
                    }
                }
                label class="look-check" {
                    input type="checkbox" data-look="contrast" value="high" autocomplete="off" disabled;
                    "High contrast"
                }
                div {
                    div class="look-bar" aria-hidden="true" {
                        @for (color, _) in SAMPLES { span style=(format!("background:var({color})")) {} }
                    }
                    div class="key" {
                        @for (color, label) in SAMPLES { span style=(format!("--color:var({color})")) { (label) } }
                    }
                }
            }
        }
    }
}

const SAMPLES: [(&str, &str); 5] = [
    ("--tv", "TV, direct play"),
    ("--film", "Movies"),
    ("--audio", "Audio, direct stream"),
    ("--live", "Live TV"),
    ("--rose", "Transcode"),
];

/// The stylesheet, after a script that applies the saved appearance before the first paint.
pub(crate) fn theme_head() -> Markup {
    html! {
        script { (PreEscaped("try{for(const k of ['theme','vision','contrast']){const v=localStorage.getItem('octistat.'+k);if(v)document.documentElement.dataset[k]=v}}catch{}")) }
        style { (PreEscaped(DASHBOARD_CSS)) }
    }
}

pub fn range_picker(range: TimeRange, path: &str) -> Markup {
    let sep = if path.contains('?') { "&" } else { "?" };
    html! { nav class="range-group" aria-label="Activity period" {
        @for r in [TimeRange::Days7,TimeRange::Days30,TimeRange::Days90,TimeRange::Days365,TimeRange::All] {
            a class="range-btn" aria-current=[(range==r).then_some("true")]
              href=(format!("{path}{sep}range={}",r.code())) { (if r == TimeRange::All {"All"} else {r.code()}) }
        }
    }}
}

pub fn render_shell(shell: &PageShell<'_>, body: Markup) -> Markup {
    let servers = shell.servers.unwrap_or_default();
    let failures: Vec<_> = servers
        .iter()
        .filter(|s| s.enabled)
        .filter_map(|s| s.last_error.as_deref().map(|error| (&s.name, error)))
        .collect();
    let server_badge = if !failures.is_empty() {
        ("Recording error".to_owned(), "pill-rose")
    } else if shell.recorder_alive
        && let Some(srv) = servers
            .iter()
            .find(|s| s.enabled && s.last_sync_at.is_some())
    {
        let prod = srv
            .detected_product
            .as_deref()
            .unwrap_or_else(|| srv.kind.label());
        (format!("{prod} · {}", srv.name), "pill-cyan")
    } else if shell.health.demo_sessions > 0 {
        ("Demo data".to_string(), "pill-amber")
    } else {
        ("Recording inactive".to_string(), "pill-amber")
    };

    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (shell.title) " — Octistat" }
                link rel="icon" type="image/svg+xml" href=(OCTOPUS_FAVICON_URI.as_str());
                (theme_head())
            }
            body {
                div class="app-grid" {
                    aside class="sidebar" {
                        div class="brand" {
                            a class="brand-home" href="/" aria-label="Octistat home" {
                                (render_octopus_icon(38)) "Octistat" small class="alpha" {"Alpha"}
                            }
                            button class="menu" aria-expanded="false" aria-controls="navigation" { "Menu" }
                        }
                        div id="navigation" {
                            @if shell.servers.is_some() {
                                nav class="nav-list" {
                                    @for (tab,path,label,icon) in [
                                        (NavTab::Overview, "/", "Overview", r#"<path d="M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z"/>"#),
                                        (NavTab::Users, "/users", "Users", r#"<circle cx="9" cy="8" r="4"/><path d="M2 20v-1a5 5 0 0 1 5-5h4a5 5 0 0 1 5 5v1M16 5a3 3 0 0 1 0 6m2 4q4 0 4 5"/>"#),
                                        (NavTab::Libraries, "/libraries", "Libraries", r#"<path d="M4 4v16M8 6v14M12 4v16M16 5l5 15"/>"#),
                                        (NavTab::Telemetry, "/telemetry", "Network", r#"<path d="M2 12h5l3-9 4 18 3-9h5"/>"#),
                                        (NavTab::History, "/history", "History", r#"<path d="M3 4v6h6M4 9a9 9 0 1 1 0 7M12 7v5l3 2"/>"#),
                                        (NavTab::Import, "/import", "Settings", r#"<rect x="3" y="3" width="18" height="7" rx="2"/><rect x="3" y="14" width="18" height="7" rx="2"/><path d="M7 6.5h1m-1 11h1"/>"#),
                                    ] {
                                        @let href = if matches!(tab,NavTab::History|NavTab::Import) {path.to_owned()} else {format!("{path}?range={}",shell.range.code())};
                                        a class="nav-item" href=(href) aria-current=[(tab==shell.active_tab).then_some("page")] {
                                            svg aria-hidden="true" viewBox="0 0 24 24" { (PreEscaped(icon)) }
                                            (label)
                                        }
                                    }
                                }
                            } @else {
                                nav class="nav-list" {
                                    a class="nav-item" href="/" aria-current=[(shell.active_tab==NavTab::Users).then_some("page")] { "My data" }
                                    a class="nav-item" href="/history" aria-current=[(shell.active_tab==NavTab::History).then_some("page")] { "My history" }
                                    a class="nav-item" href="/settings" aria-current=[(shell.active_tab==NavTab::Import).then_some("page")] { "Settings" }
                                }
                            }
                            form method="post" action="/logout" { button class="btn btn-ghost-sm" { "Sign out" } }
                        }
                        footer { "Octistat • " (env!("CARGO_PKG_VERSION")) }
                    }

                    main class="main-pane" {
                        header class="topbar" {
                            div class="topbar-titles" {
                                h1 { (shell.title) }
                            }
                            div class="topbar-controls" {
                                @if shell.servers.is_some() {
                                    a href="/import#connections" class=(format!("status {}", server_badge.1)) { (server_badge.0) }
                                }
                                @if shell.show_range_picker && shell.active_tab==NavTab::Overview {
                                    button id="customize" class="btn" aria-haspopup="dialog" hidden { "Customize" }
                                }
                                @if shell.show_range_picker { (range_picker(shell.range,shell.range_base_path)) }
                            }
                        }

                        @if !failures.is_empty() {
                            div class="flash-banner recording-warning" role="alert" {
                                @for (name, error) in failures {
                                    div { strong { (name) } " — " (error) }
                                }
                                a href="/import#connections" { "Check server connections" }
                            }
                        }

                        @if let Some(msg) = shell.flash {
                            @if !msg.trim().is_empty() {
                                div class="flash-banner" role="status" {
                                    span { (msg) }
                                }
                            }
                        }

                        div class="content-wrap" {
                            (body)
                        }
                    }
                }

                div id="hud-tooltip" class="hud-tooltip" hidden {}
                script { (PreEscaped(PROGRESSIVE_JS)) }
                @if shell.active_tab==NavTab::Overview && shell.show_range_picker {
                    script { (PreEscaped(include_str!("overview.js"))) }
                }
            }
        }
    }
}

/// A time zone as shown on pages, such as `America/New York`.
pub fn zone_label(zone: Tz) -> String {
    zone.name().replace('_', " ")
}

pub fn fmt_int(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 {
        out.push('-');
    }
    out.chars().rev().collect()
}

pub fn fmt_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "in-mem".to_string();
    }
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.1} TB", b / TB)
    } else if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.0} KB", (b / KB).max(1.0))
    }
}

const DASHBOARD_CSS: &str = include_str!("dashboard.css");
const PROGRESSIVE_JS: &str = include_str!("dashboard.js");
pub fn preferences(data: &crate::preferences::Preferences) -> Markup {
    let coverage = 100. * data.tagged_secs as f64 / data.total_secs.max(1) as f64;
    html! {
        section class="panel" id="preferences" {
            div class="panel-head" {
                h2 {"Viewing preferences"}
                span class="sub" {(format!("{coverage:.1}% of watch time has genre tags"))}
            }
            div class="panel-body grid-2" {
                @for (heading,rows) in [("Genres",&data.genres),("Media categories",&data.categories)] {
                    div {
                        h3 {(heading)}
                        @if rows.is_empty() {p class="sub" {
                            (if data.total_secs==0 {"No playback in this period."} else {"No genre tags available. Tags are read from server and import metadata."})
                        }}
                        @for row in rows.iter().take(6) { (share(row)) }
                        @if rows.len()>6 {
                            details {summary {"View " (rows.len()-6) " more"}
                                @for row in rows.iter().skip(6) { (share(row)) }
                            }
                        }
                    }
                }
            }
            div class="panel-body sub" {
                "Shares use all watch time in this period. Time is divided equally across a title’s genres."
                @if data.total_secs>data.tagged_secs {
                    " Untagged time · " (crate::charts::fmt_duration_short(data.total_secs-data.tagged_secs))
                }
            }
        }
    }
}

pub(crate) fn share(row: &crate::preferences::Share) -> Markup {
    html! {div class="share" {
        div class="line" {
            span {(row.label)}
            span {small {(crate::charts::fmt_duration_short(row.seconds.round() as i64))} "  " (format!("{:.1}%",row.percent))}
        }
        div class="hbar-track" {div class="hbar-fill" style=(format!("background:var(--accent);width:{}%",row.percent.min(100.))) {} }
    }}
}
