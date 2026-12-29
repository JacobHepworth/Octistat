# Octistat interface reskin

**Pre-alpha design reference** · [Open the responsive Overview study](overview-study.html)

This document records the original proposal. The alpha includes a revised icon and viewing preferences.

An operator opening Octistat should immediately see whether recording needs attention, who is watching, and which streams are transcoding. A second glance should explain usage over time. Keep the dark theme, octopus mark, and depth of the analytics. Use hierarchy, alignment, and readable text to make the data easier to compare.

Start with **Overview and History**. Together they exercise the navigation, live states, charts, filters, tables, and most common controls. Review these two pages at laptop and phone widths before rolling the design out.

**First milestone** — On a laptop, find the viewer whose session is transcoding, read its bitrate, and locate the same user in History without scrolling sideways. On a phone, confirm recording status and see who is watching without opening the menu.

## What the demo revealed

| Observation | Decision |
| --- | --- |
| At 1280 × 720, the fifth metric sits alone on a second row. The first chart barely starts before the fold. | Put four metrics in one shared strip. Place peak streams and peak bandwidth together above the concurrency chart. |
| At 390 × 844, the first metric starts around 703 px down. Navigation, database details, demo actions, and sign-out all precede the content. | Collapse navigation behind a labeled Menu control. Move maintenance into Imports & servers. Show the first stream or summary within 200 px of the top in the normal state. |
| The demo shows both “119 hrs” and “118h” in the same tile, and “80% DIRECT” next to “79.7%”. | Format each quantity once. Use one decimal for hours and percentages, and hours and minutes for individual sessions. Keep the underlying values unchanged. |
| At 1440 px, History cuts off the Origin column and Users partially hides the timeline action. The account merger precedes the directory. | Lead with the title or user link. Keep common comparisons visible and put additional fields in expandable row details. Make matching a dedicated task. |
| Muted text on the standard panel measures about 3.97:1. A 10 px SVG label shrinks further as its chart narrows. | Raise secondary contrast and measure labels at their rendered size. Give the main trend its own full-width row. |

## The first screen

1. **Header** — Keep the Octistat mark and use short destinations in the existing order. Use Overview, Users, Libraries, Network, History, and Imports & servers. Show a compact server status with a link to connections. Show a persistent alert with the failing server, error, and recovery link when recording fails. Keep demo and inactive states explicit.
2. **Now playing** — Show stream count and combined Mbps. Align title, viewer and device, playback method, bitrate, and progress in rows. Keep “Paused” and “Transcode” visible in text. Expand a row for pipelines, speed, elapsed time, and permitted Message and Stop actions. Name the target in the stop confirmation. When idle, use one quiet line. When busy, show the first few rows and an explicit way to see all streams.
3. **Activity** — Put the range selector here so its scope excludes live streams. Show watch time, sessions, viewers, and direct play in four columns, then two on phones. Use neutral signed comparisons with the previous period. Omit unavailable comparisons. Keep transcode count beside direct play. Drop the four decorative sparklines from this strip.
4. **Daily activity** — Default to stacked watch hours by media type. Offer sessions as an alternate view with its own axis. Show the plotted dates and UTC. Keep an accessible table of exact values. Follow with network load, viewer and title rankings, then the calendar, habits, and technical breakdowns. Keep secondary reports reachable through named sections.

For a new installation, replace the empty charts with **Connect a server**, **Import history**, and a quieter **Try demo data**. For an empty date range, offer a wider range. A lack of sessions must never look like a healthy 100% direct-play rate.

## Visual specification

| Element | Proposed standard |
| --- | --- |
| Surfaces | Graphite canvas `#131517`, panels `#1B1E21`, separators `#34393E`. Use a single boundary per group, 8 px corners, flat fills, and no glowing indicators. |
| Text | Primary `#F0F2F3`, secondary `#A7AFB7`. The proposed secondary pair measures 7.54:1 on the panel. Use a system sans serif with tabular figures. Reserve monospace for identifiers, addresses, and code. |
| Hierarchy | 24/32 px page title, 16/24 section heading, 14/20 body and forms, 13/20 table text, 12/16 metadata, 26/32 metrics. Use sentence case and weights 400, 500, and 600. |
| Color and icons | Use sea green `#74D6BD` for selected or interactive elements. Keep warning and failure colors for actionable conditions. Use a consistent set of 16–18 px outline SVG icons and a single-color octopus. Remove emoji, ornamental badges, and the technology tagline. |
| Layout | 208 px desktop navigation, 24–32 px page gutters, 16–20 px panel padding, 8 px control gaps. Move to a compact header below 900 px. Use 16 px phone gutters, 44 px touch targets and a visible focus ring. Let content width determine chart and table layout. |
| Charts | Assign stable colors to TV, movies, audio, and other. Label every series present. Use one lightness scale for heatmaps. Give each axis units. Use patterns or labels alongside color for playback methods. Prefer fewer ticks over smaller text. |

## Screen-by-screen rollout

| Area | Main change | Preserve |
| --- | --- | --- |
| History | One heading and result count. Keep search visible and put secondary filters in a labeled disclosure on narrow screens. Lead rows with title, viewer, UTC start, method, and progress. | All ten fields, links, filters, pagination, CSV and JSON. Label exports as unfiltered, up to 5,000 sessions. JSON also includes users and links. |
| Users and individual timelines | Directory first. Offer “Match accounts” with the pending count. Lead individual pages with the user and timeline. Keep dates and hours legible while scrolling the timeline locally. | Suggestions, select or drag, undo, reset and save. Support keyboard selection. Keep 18/35/60-day depth independent of the analytics range. Keep the personal view scoped to its viewer. |
| Libraries and title details | Use the same ranked table for movies and series. Show a title once, followed by viewing trend and episode retention where applicable. | Encoded title links, range, library statistics, viewer breakdowns and recent sessions. |
| Network | Lead with local and remote traffic, bitrate and transcode causes. Follow with codec and endpoint detail. Use plain labels such as “Local vs remote” and “Transcodes by client”. | Units, completion data, endpoint audit and drill-downs. Use neutral styling for normal transcoding. |
| Imports & servers | Group Connections, Import history, Match accounts, Notifications, API keys, and Database using section links on the existing page. Make server errors easy to find. Separate removal and purge from routine actions. | Both `/import` and `/settings`, file queue, import log, server sync, backups, and the same matching workflow as Users. Distinguish pending edits from immediately applied actions. |
| Setup and sign-in | Use one column, clear field labels and inline errors. Lead with server sign-in, keep local access visible, and disclose optional settings. | Existing admin setup, viewer eligibility, server selection, local fallback, and autocomplete. |

## Implementation sequence

1. **Record the baseline.** Use an isolated demo database and an empty one. Capture the two pilot pages at 390, 768, 1280, and 1440 px. Include a failed recorder, long titles, a paused session, many streams, and a personal account. Demo streams omit admin controls, so exercise those separately with a mock server.
2. **Build the shared styling and shell.** Extract `DASHBOARD_CSS` from `src/ui/layout.rs` into a local stylesheet embedded with `include_str!`. Keep the existing Rust, Maud, inline SVG, and single-binary delivery. Add shared Maud helpers for page headers, status, metrics, fields, and table details. Replace repeated inline styling as each page migrates. Shorten titles in `src/web.rs` and update dynamic button labels in `PROGRESSIVE_JS` too.
3. **Deliver the pilot.** Apply the first-screen design in `src/ui/overview.rs`, the table pattern in `src/ui/history.rs`, and responsive chart layout in `src/charts.rs`. Review colors supplied by `src/models.rs` and `src/db/queries.rs` at the rendering boundary. Preserve API responses and calculations. Keep the existing form actions, names, query strings, and script hooks.
4. **Extend the approved patterns.** Migrate `users.rs`, `libraries.rs`, `media.rs`, and `telemetry.rs` under `src/ui/`. Then migrate `import_page.rs` and `auth_pages.rs`. Reuse the account matcher in both locations. Remove obsolete style rules once their last consumer has moved.
5. **Verify and release.** Update the assertions in `tests/integration_tests.rs` that depend on long headings to check durable landmarks, form actions, and behavior. Keep error and permission coverage. Run `cargo test`, compare the same fixtures and widths, and verify offline operation without external fonts, CDNs, or a frontend build step.

**Data detail to preserve.** The demo’s rolling 30-day summary has 197 sessions. Its 30 UTC calendar dates contain 192. The rolling window includes part of an additional date. The Overview daily chart also caps the 365-day selection at 180 days and plots 60 days for All. Show the actual chart dates separately from the summary period, including for imported archives. Any change to these calculations is a separate product decision.

## What the study verifies

The linked study covers the top of Overview with fixed demo data. The menu, stream details, Hours/Sessions switch and daily table work locally. Destinations and range choices illustrate placement only. I checked the study from 320 to 1440 px across seven widths. At 390 px, the first stream begins at 170 px. At 1280 px, the four metrics occupy one row. The application still needs the following checks after implementation.

## Release checks

- [ ] On the 1280 × 720 demo, all four summary values share one row and the daily trend is visible. At 390 × 844, the first stream or summary begins within 200 px in the normal state.
- [ ] At 320, 390, 768, 1280, and 1440 px and 200% zoom, the page has no horizontal overflow. Only inherently wide data regions scroll locally. Full titles, controls, and row details remain reachable.
- [ ] Normal text meets 4.5:1 contrast and essential control boundaries and chart marks meet 3:1 against adjacent backgrounds. Check actual hover, selected, focus, warning, and error states. No information requires color or hover alone.
- [ ] Keyboard and touch users can navigate, inspect chart values, filter, expand streams, queue files, match accounts, and cancel risky actions. Labels are associated with inputs, headings are semantic, and alerts are announced.
- [ ] Compare counts, units, scope, links, exports, and permissions with the baseline. Check empty, idle, populated, failed, and recovered states. A viewer sees no admin actions or connection details.
