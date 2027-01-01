use chrono_tz::Tz;
use maud::{Markup, html};

use crate::charts::{
    fmt_duration_short, fmt_hours_decimal, render_donut_chart, render_horizontal_bars,
};
use crate::models::{NetworkAndTranscodeAnalytics, TranscodeCulpritRow};
use crate::ui::layout::fmt_int;

pub fn render_telemetry_observatory(data: &NetworkAndTranscodeAnalytics, zone: Tz) -> Markup {
    let lan_share = if data.total_plays > 0 {
        (data.lan_plays as f64 / data.total_plays as f64) * 100.0
    } else {
        100.0
    };

    html! {
        // KPI Strip: LAN vs WAN, Bandwidth & Transcode Split
        section class="kpi-grid" {
            div class="kpi-card" {
                div class="kpi-top" {
                    span class="kpi-label" { "Local traffic" }
                    span class="pill pill-emerald" { "RFC1918 / LOCAL" }
                }
                div class="kpi-mid" {
                    div class="kpi-val mono" { (fmt_hours_decimal(data.lan_watch_secs)) }
                }
                div class="kpi-foot mono" {
                    span { (fmt_int(data.lan_plays)) " plays" }
                    span { (format!("{:.1} GB · {:.0}% TC", data.lan_data_gb, data.lan_transcode_pct)) }
                }
            }

            div class="kpi-card" {
                div class="kpi-top" {
                    span class="kpi-label" { "Remote traffic" }
                    span class="pill pill-cyan" { "EXTERNAL WAN" }
                }
                div class="kpi-mid" {
                    div class="kpi-val mono" { (fmt_hours_decimal(data.wan_watch_secs)) }
                }
                div class="kpi-foot mono" {
                    span { (fmt_int(data.wan_plays)) " plays" }
                    span { (format!("{:.1} GB · {:.0}% TC", data.wan_data_gb, data.wan_transcode_pct)) }
                }
            }

            div class="kpi-card" {
                div class="kpi-top" {
                    span class="kpi-label" { "Estimated data" }
                    span class="pill pill-violet" { "THROUGHPUT" }
                }
                div class="kpi-mid" {
                    div class="kpi-val mono" { (format!("{:.1} GB", data.lan_data_gb + data.wan_data_gb)) }
                }
                div class="kpi-foot mono" {
                    span { (format!("LAN {:.0}% / WAN {:.0}%", lan_share, 100.0 - lan_share)) }
                    span { (data.endpoints.len()) " distinct IPs" }
                }
            }
        }

        // Row 1: LAN vs WAN Donut + Bitrate Tier Histogram + Session Completion Funnel
        section class="grid-3" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Local vs remote" }

                }
                div class="panel-body" {
                    (render_donut_chart(
                        &data.network_split,
                        &format!("{lan_share:.0}%"),
                        "LOCAL LAN"
                    ))
                }
            }

            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Bitrate distribution" }

                }
                div class="panel-body" {
                    (render_horizontal_bars(&data.bitrate_tiers))
                }
            }

            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Session completion" }

                }
                div class="panel-body" {
                    (render_horizontal_bars(&data.completion_funnel))
                }
            }
        }

        // Row 2: Transcode Bottleneck Attribution Matrices (Client vs Codec vs User)
        section class="grid-3" {
            (render_culprit_table("Transcode Bottlenecks by Client", "CLIENT APP", &data.client_transcode_matrix))
            (render_culprit_table("Transcode Bottlenecks by Codec", "SOURCE CODEC", &data.codec_transcode_matrix))
            (render_culprit_table("Transcode Load by User", "VIEWER", &data.user_transcode_matrix))
        }

        // Row 3: Container Formats & Audio Codecs
        section class="grid-2" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Container Formats" }

                }
                div class="panel-body" { (render_horizontal_bars(&data.container_mix)) }
            }
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Audio Stream Codecs" }

                }
                div class="panel-body" { (render_horizontal_bars(&data.audio_codecs)) }
            }
        }

        // Row 4: Network Endpoint & IP Audit Ledger
        section class="panel" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Network endpoints (" (data.endpoints.len()) ")" }
                    div class="panel-sub" { "Tracks LAN and Remote WAN streaming endpoints, associated users, bandwidth volume, and transcode ratios" }
                }
            }
            div class="panel-body-tight table-scroll" {
                table class="data-table" {
                    thead {
                        tr {
                            th { "IP Endpoint" }
                            th { "Zone" }
                            th { "Users Seen" }
                            th { "Primary Device" }
                            th { "Plays" }
                            th { "Watch Time" }
                            th { "Est. Data" }
                            th { "Transcode %" }
                            th title=(crate::ui::layout::zone_label(zone)) { "Last Seen" }
                        }
                    }
                    tbody {
                        @for ep in &data.endpoints {
                            tr {
                                td class="mono" { strong { (ep.ip_address) } }
                                td {
                                    @if ep.is_lan {
                                        span class="pill pill-emerald" { "LAN" }
                                    } @else {
                                        span class="pill pill-cyan" { "WAN" }
                                    }
                                }
                                td { (ep.users.join(", ")) }
                                td style="color:var(--text-muted);" { (ep.primary_device) }
                                td class="mono" { (ep.play_count) }
                                td class="mono" { (fmt_duration_short(ep.total_watch_secs)) }
                                td class="mono" { (format!("{:.2} GB", ep.est_data_gb)) }
                                td class="mono" {
                                    span class=(if ep.transcode_pct > 40.0 { "pill pill-rose" } else if ep.transcode_pct > 15.0 { "pill pill-amber" } else { "pill pill-slate" }) {
                                        (format!("{:.0}%", ep.transcode_pct))
                                    }
                                }
                                td class="mono" style="color:var(--text-dim);" {
                                    (ep.last_seen.with_timezone(&zone).format("%Y-%m-%d %H:%M"))
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn render_culprit_table(title: &str, col_header: &str, rows: &[TranscodeCulpritRow]) -> Markup {
    html! {
        div class="panel" {
            div class="panel-head" {
                h2 class="panel-title" { (title) }
            }
            div class="panel-body-tight table-scroll" {
                table class="data-table" {
                    thead {
                        tr {
                            th { (col_header) }
                            th { "TC / Total" }
                            th { "TC Rate" }
                            th { "Time" }
                        }
                    }
                    tbody {
                        @for r in rows {
                            tr {
                                td { strong { (r.label) } }
                                td class="mono" {
                                    span style="color:var(--rose);" { (r.transcode_plays) }
                                    " / "
                                    (r.total_plays)
                                }
                                td class="mono" {
                                    span class=(if r.transcode_pct > 40.0 { "pill pill-rose" } else if r.transcode_pct > 15.0 { "pill pill-amber" } else { "pill pill-emerald" }) {
                                        (format!("{:.0}%", r.transcode_pct))
                                    }
                                }
                                td class="mono" style="color:var(--text-muted);" {
                                    (fmt_duration_short(r.total_watch_secs))
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
