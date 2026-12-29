use maud::{Markup, html};

use crate::charts::{fmt_duration_short, render_horizontal_bars};
use crate::models::{BreakdownBucket, LibraryAnalyticsRow, TimeRange, TopTitleStat};
use crate::ui::layout::{fmt_bytes, fmt_int};
use crate::ui::overview::url_enc;

pub fn render_libraries_page(
    libraries: &[LibraryAnalyticsRow],
    top_movies: &[TopTitleStat],
    top_series: &[TopTitleStat],
    range: TimeRange,
) -> Markup {
    let palette = [
        "#74d6bd", "#86a6df", "#e6bf83", "#e6bf83", "#74d6bd", "#fc9999",
    ];
    let lib_bars: Vec<BreakdownBucket> = libraries
        .iter()
        .enumerate()
        .map(|(i, l)| BreakdownBucket {
            label: l.library.name.clone(),
            count: l.total_plays,
            duration_secs: l.total_watch_secs,
            color: palette[i % palette.len()].to_string(),
        })
        .collect();

    html! {
        section class="grid-main-side" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Libraries" }
                    span class="panel-sub mono" { (libraries.len()) " LIBRARIES TRACKED" }
                }
                div class="panel-body-tight table-scroll" {
                    table class="data-table" {
                        thead {
                            tr {
                                th { "Library" }
                                th { "Type" }
                                th { "Catalog Items" }
                                th { "Disk Size" }
                                th { "Plays" }
                                th { "Watch Time" }
                                th { "Viewers" }
                                th { "Direct Play" }
                            }
                        }
                        tbody {
                            @for row in libraries {
                                tr {
                                    td { strong { (row.library.name) } }
                                    td { span class="pill pill-slate" { (row.library.collection_type.to_uppercase()) } }
                                    td class="mono" { (fmt_int(row.tracked_items)) }
                                    td class="mono" style="color:var(--text-muted);" {
                                        @if row.library.total_size_bytes > 0 {
                                            (fmt_bytes(row.library.total_size_bytes as u64))
                                        } @else {
                                            "—"
                                        }
                                    }
                                    td class="mono" { (fmt_int(row.total_plays)) }
                                    td class="mono" style="color:var(--cyan);" { strong { (fmt_duration_short(row.total_watch_secs)) } }
                                    td class="mono" { (row.unique_viewers) }
                                    td class="mono" {
                                        span class=(if row.direct_play_pct >= 75.0 { "pill pill-cyan" } else { "pill pill-amber" }) {
                                            (format!("{:.0}%", row.direct_play_pct))
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Watch time by library" }

                }
                div class="panel-body" {
                    (render_horizontal_bars(&lib_bars))
                }
            }
        }

        section class="grid-2" {
            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Top series" }

                }
                div class="panel-body-tight table-scroll" {
                    table class="data-table" {
                        thead {
                            tr {
                                th { "#" }
                                th { "Series Title" }
                                th { "Episodes Played" }
                                th { "Viewers" }
                                th { "Avg Completion" }
                                th { "Watch Time" }
                            }
                        }
                        tbody {
                            @for (i, t) in top_series.iter().enumerate() {
                                tr {
                                    td class="mono" style="color:var(--text-dim);" { (i + 1) }
                                    td {
                                        a class="row-link" href=(format!("/media?title={}&range={}", url_enc(&t.title), range.code())) {
                                            (t.title)
                                        }
                                    }
                                    td class="mono" { (fmt_int(t.play_count)) }
                                    td class="mono" { (t.unique_users) }
                                    td class="mono" { (format!("{:.0}%", t.avg_completion)) }
                                    td class="mono" style="color:var(--sky);" { strong { (fmt_duration_short(t.total_duration_secs)) } }
                                }
                            }
                        }
                    }
                }
            }

            div class="panel" {
                div class="panel-head" {
                    h2 class="panel-title" { "Top movies" }

                }
                div class="panel-body-tight table-scroll" {
                    table class="data-table" {
                        thead {
                            tr {
                                th { "#" }
                                th { "Movie Title" }
                                th { "Plays" }
                                th { "Viewers" }
                                th { "Avg Completion" }
                                th { "Watch Time" }
                            }
                        }
                        tbody {
                            @for (i, t) in top_movies.iter().enumerate() {
                                tr {
                                    td class="mono" style="color:var(--text-dim);" { (i + 1) }
                                    td {
                                        a class="row-link" href=(format!("/media?title={}&range={}", url_enc(&t.title), range.code())) {
                                            (t.title)
                                        }
                                        @if let Some(ref res) = t.subtitle {
                                            span class="pill pill-slate" style="margin-left:6px;" { (res) }
                                        }
                                    }
                                    td class="mono" { (fmt_int(t.play_count)) }
                                    td class="mono" { (t.unique_users) }
                                    td class="mono" { (format!("{:.0}%", t.avg_completion)) }
                                    td class="mono" style="color:var(--violet);" { strong { (fmt_duration_short(t.total_duration_secs)) } }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
