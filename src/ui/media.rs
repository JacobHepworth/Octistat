use chrono_tz::Tz;
use maud::{Markup, html};

use crate::charts::{
    ChartScope, fmt_duration_short, fmt_hours_decimal, render_donut_chart, render_horizontal_bars,
    render_stacked_media_timeline,
};
use crate::models::MediaTitleDossier;
use crate::ui::layout::fmt_int;
use crate::ui::overview::{media_type_pill, play_method_pill, url_enc};

pub fn render_media_dossier_page(d: &MediaTitleDossier, zone: Tz) -> Markup {
    html! {
        section class="panel" {
            div class="panel-body" style="display:flex; justify-content:space-between; align-items:center; gap:12px; flex-wrap:wrap;" {
                div style="display:flex; align-items:center; gap:10px; flex-wrap:wrap;" {
                    a href=(format!("/libraries?range={}", d.range.code())) class="btn btn-sm" { "← Libraries" }

                    span class=(media_type_pill(d.media_type)) { (d.media_type.label()) }
                }
                span class="mono" style="font-size:12px; color:var(--text-dim);" {
                    "TITLE TELEMETRY DOSSIER · " (d.range.label().to_uppercase())
                }
            }
        }

        section class="kpi-grid" {
            div class="kpi-card" {
                div class="kpi-top" { span class="kpi-label" { "Total Watch Time" } }
                div class="kpi-mid" { div class="kpi-val mono" { (fmt_hours_decimal(d.total_watch_secs)) } }
                div class="kpi-foot mono" {
                    span { (fmt_duration_short(d.total_watch_secs)) }
                    span { (format!("{:.1} GB streamed", d.est_data_gb)) }
                }
            }
            div class="kpi-card" {
                div class="kpi-top" { span class="kpi-label" { "Total Plays" } }
                div class="kpi-mid" { div class="kpi-val mono" { (fmt_int(d.total_plays)) } }
                div class="kpi-foot mono" {
                    span { (d.unique_viewers) " unique viewers" }
                    span { "Sessions" }
                }
            }
            div class="kpi-card" {
                div class="kpi-top" { span class="kpi-label" { "Avg Completion" } }
                div class="kpi-mid" { div class="kpi-val mono" { (format!("{:.1}%", d.avg_completion_pct)) } }
                div class="kpi-foot mono" {
                    span { "Viewer retention" }
                    span { (format!("{} episodes tracked", d.episodes.len())) }
                }
            }
            div class="kpi-card" {
                div class="kpi-top" { span class="kpi-label" { "Direct Play Ratio" } }
                div class="kpi-mid" { div class="kpi-val mono" { (format!("{:.1}%", d.direct_play_pct)) } }
                div class="kpi-foot mono" {
                    span { "Codec compatibility" }
                    span { "Direct efficiency" }
                }
            }
        }

        section class="grid-main-side" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { (if d.activity_by_month {"Monthly activity"} else {"Daily activity"}) }
                    span class="panel-sub mono" { (d.range.label().to_uppercase()) }
                }
                div class="panel-body" {
                    (render_stacked_media_timeline(
                        &d.daily_stacks,
                        215,
                        ChartScope {
                            user_id: None,
                            search: Some(&d.title),
                        },
                    ))
                }
            }
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Stream Decisions" }

                }
                div class="panel-body" {
                    (render_donut_chart(
                        &d.play_methods,
                        &format!("{:.0}%", d.direct_play_pct),
                        "DIRECT PLAY"
                    ))
                }
            }
        }

        @if !d.episodes.is_empty() {
            section class="panel" {
                div class="panel-head" {
                    div {
                        h2 class="panel-title" { "Episode retention (" (d.episodes.len()) " episodes)" }
                        div class="panel-sub" { "Tracks viewer retention, completion rates, and transcode ratios across seasons and episodes" }
                    }
                }
                div class="panel-body-tight table-scroll" {
                    @let max_ep_plays = d.episodes.iter().map(|e| e.play_count).max().unwrap_or(1).max(1) as f64;
                    table class="data-table" {
                        thead {
                            tr {
                                th { "Episode" }
                                th { "Title" }
                                th { "Plays" }
                                th { "Demand Bar" }
                                th { "Unique Viewers" }
                                th { "Watch Time" }
                                th { "Avg Completion" }
                                th { "Transcode %" }
                            }
                        }
                        tbody {
                            @for ep in &d.episodes {
                                @let bar_w = ((ep.play_count as f64 / max_ep_plays) * 100.0).clamp(4.0, 100.0);
                                tr {
                                    td class="mono" style="color:var(--cyan); font-weight:700;" { (ep.episode_code) }
                                    td { strong { (ep.title) } }
                                    td class="mono" { (ep.play_count) }
                                    td style="min-width:120px;" {
                                        div class="hbar-track" {
                                            div class="hbar-fill" style=(format!("width:{bar_w:.1}%; background:var(--tv)")) {}
                                        }
                                    }
                                    td class="mono" { (ep.unique_users) }
                                    td class="mono" { (fmt_duration_short(ep.total_watch_secs)) }
                                    td class="mono" { (format!("{:.0}%", ep.avg_completion_pct)) }
                                    td class="mono" {
                                        span class=(if ep.transcode_pct > 35.0 { "pill pill-rose" } else { "pill pill-slate" }) {
                                            (format!("{:.0}%", ep.transcode_pct))
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        section class="grid-3" {
            div class="panel" {
                div class="panel-head" { h2 class="panel-title" { "Top Viewers of This Title" } }
                div class="panel-body" { (render_horizontal_bars(&d.viewers)) }
            }
            div class="panel" {
                div class="panel-head" { h2 class="panel-title" { "Client Applications" } }
                div class="panel-body" { (render_horizontal_bars(&d.clients)) }
            }
            div class="panel" {
                div class="panel-head" { h2 class="panel-title" { "Resolutions & Codecs" } }
                div class="panel-body" style="display:flex; flex-direction:column; gap:12px;" {
                    (render_horizontal_bars(&d.resolutions))
                    (render_horizontal_bars(&d.codecs))
                }
            }
        }

        section class="panel" {
            div class="panel-head" {
                h2 class="panel-title" { "Recent Watch Sessions for " (d.title) }
            }
            div class="panel-body-tight table-scroll" {
                table class="data-table" {
                    thead {
                        tr {
                            th { "Started" }
                            th { "User" }
                            th { "Item" }
                            th { "Method" }
                            th { "Client / Device" }
                            th { "Watched" }
                            th { "Completion" }
                        }
                    }
                    tbody {
                        @for s in &d.recent_sessions {
                            tr {
                                td class="mono" style="color:var(--text-muted);" { (s.started_at.with_timezone(&zone).format("%Y-%m-%d %H:%M")) }
                                td {
                                    a class="row-link" href=(format!("/users/{}", url_enc(&s.user_id))) {
                                        (s.username)
                                    }
                                }
                                td {
                                    @if let (Some(sn), Some(en)) = (s.season_number, s.episode_number) {
                                        span class="mono" style="color:var(--cyan); margin-right:6px;" { (format!("S{sn:02}E{en:02}")) }
                                    }
                                    (s.item_name)
                                }
                                td { span class=(play_method_pill(s.play_method)) { (s.play_method.label()) } }
                                td style="color:var(--text-muted);" { (s.client_name) " · " (s.device_name) }
                                td class="mono" { (fmt_duration_short(s.duration_secs)) }
                                td class="mono" { (format!("{:.0}%", s.percent_complete)) }
                            }
                        }
                    }
                }
            }
        }
    }
}
