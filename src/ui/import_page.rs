use chrono_tz::Tz;
use maud::{Markup, html};

use crate::auth::ApiTokenRecord;
use crate::models::{
    DatabaseHealth, IdentityPatchbayData, ImportReport, MediaServer, Person, SignInAccount,
    WebhookConfig,
};
use crate::ui::layout::{fmt_bytes, fmt_int, render_appearance, zone_label};
use crate::ui::users::{render_identity_patchbay, unassigned_account_count};

#[allow(clippy::too_many_arguments)]
pub fn render_import_and_settings_page(
    health: &DatabaseHealth,
    servers: &[MediaServer],
    imports: &[ImportReport],
    patchbay: &IdentityPatchbayData,
    people: &[Person],
    webhooks: &[WebhookConfig],
    api_tokens: &[ApiTokenRecord],
    allow_viewer_login: bool,
    overlong_sessions: usize,
    zone: Tz,
) -> Markup {
    html! {
        nav class="tabs" aria-label="Administration" {
            a href="#connections" {"Connections"}
            a href="#people" {"User management"}
            a href="#notifications" {"Notifications"}
            a href="#keys" {"API keys"}
            a href="#appearance" {"Appearance"}
            a href="#time-zone" {"Time zone"}
            a href="#database" {"Database"}
            a href="#upload" {"Import history"}
            a href="#match-accounts" {"Match accounts"}
            @if !imports.is_empty() { a href="#import-log" {"Import log"} }
        }
        // 1. Jellyfin, Ferrofin & Plex Server Connectors
        section class="panel" id="connections" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Server connections" }
                    div class="panel-sub" {
                        "Connect Jellyfin, Ferrofin or Plex servers for live session polling and user sync. Their accounts can also sign in here"
                    }
                }
                span class="pill pill-slate" { (servers.len()) " CONFIGURED" }
            }
            div class="panel-body" style="display:flex; flex-direction:column; gap:14px;" {
                form method="post" action="/api/v1/servers/upsert" class="form-grid" {
                    div class="field" {
                        label for="import_page-2" { "Display Name" }
                        input id="import_page-2" type="text" name="name" placeholder="e.g. Ferrofin Main" required;
                    }
                    div class="field" {
                        label for="import_page-3" { "Server URL" }
                        input id="import_page-3" type="url" name="url" placeholder="http://192.168.1.50:8096" required;
                    }
                    div class="field" {
                        label for="import_page-4" { "API key or Plex token" }
                        input id="import_page-4" type="password" name="api_key" placeholder="API key or X-Plex-Token" required;
                    }
                    div class="field" {
                        label for="import_page-5" { "Engine Type" }
                        select id="import_page-5" name="kind" {
                            option value="auto" { "Auto-Detect" }
                            option value="ferrofin" { "Ferrofin (Rust)" }
                            option value="jellyfin" { "Jellyfin" }
                            option value="plex" { "Plex" }
                        }
                    }
                    div class="field" {
                        label for="import_page-6" { "Poll Interval (secs)" }
                        input id="import_page-6" type="number" name="poll_interval_secs" value=(MediaServer::DEFAULT_POLL_SECS) min="2" max="120";
                    }
                    div class="field" {
                        label style="display:flex; align-items:center; gap:6px; padding-bottom:6px; cursor:pointer;" {
                            input type="checkbox" name="enabled" value="1" checked;
                            span { "Enable Live Polling" }
                        }
                    }
                    button type="submit" class="btn btn-primary" { "+ Save Server" }
                }

                @if !servers.is_empty() {
                    div class="table-scroll" {
                        table class="data-table" {
                            thead {
                                tr {
                                    th { "Name" }
                                    th { "Endpoint URL" }
                                    th { "Detected Engine" }
                                    th { "Poll" }
                                    th { "Status" }
                                    th { "Last successful poll" }
                                    th { "Actions" }
                                }
                            }
                            tbody {
                                @for srv in servers {
                                    tr {
                                        td { strong { (srv.name) } }
                                        td class="mono" { (srv.url) }
                                        td {
                                            span class="pill pill-cyan" {
                                                (srv.detected_product.as_deref().unwrap_or_else(|| srv.kind.label()))
                                                @if let Some(ref ver) = srv.detected_version {
                                                    " " (ver)
                                                }
                                            }
                                        }
                                        td class="mono" { (srv.poll_interval_secs) "s" }
                                        td {
                                            @if !srv.enabled {
                                                span class="pill pill-slate" { "PAUSED" }
                                            } @else if srv.last_error.is_some() {
                                                span class="pill pill-rose" { "ERROR" }
                                            } @else if srv.last_sync_at.is_some() {
                                                span class="pill pill-emerald" { "ACTIVE" }
                                            } @else {
                                                span class="pill pill-amber" { "WAITING FOR FIRST POLL" }
                                            }
                                            @if let Some(ref err) = srv.last_error {
                                                div class="server-error" {
                                                    strong {
                                                        (srv.consecutive_failures)
                                                        @if srv.consecutive_failures == 1 { " failed poll" } @else { " consecutive failed polls" }
                                                    }
                                                    div { (err) }
                                                }
                                            }
                                        }
                                        td class="mono" style="color:var(--text-dim);" {
                                            @if let Some(dt) = srv.last_sync_at {
                                                (dt.with_timezone(&zone).format("%Y-%m-%d %H:%M:%S"))
                                            } @else {
                                                "Never"
                                            }
                                        }
                                        td style="display:flex; gap:6px; flex-wrap:wrap;" {
                                            form method="post" action="/api/v1/servers/sync" {
                                                input type="hidden" name="server_id" value=(srv.id);
                                                button type="submit" class="btn btn-sm" { "Sync Now" }
                                            }
                                            @if !srv.is_plex() {
                                                form method="post" action="/api/v1/servers/pull-playback-reporting" {
                                                    input type="hidden" name="server_id" value=(srv.id);
                                                    button type="submit" class="btn btn-sm" title="Import history directly from the server's Playback Reporting plugin" {
                                                        "Pull Plugin History"
                                                    }
                                                }
                                            }
                                            form method="post" action="/api/v1/servers/toggle" {
                                                input type="hidden" name="server_id" value=(srv.id);
                                                button type="submit" class="btn btn-sm" {
                                                    @if srv.enabled { "Pause" } @else { "Enable" }
                                                }
                                            }
                                            form method="post" action="/api/v1/servers/delete" {
                                                input type="hidden" name="server_id" value=(srv.id);
                                                button type="submit" class="btn btn-danger btn-sm" { "Delete" }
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

        // 2. Webhooks & Programmatic API Tokens
        (render_people(people, allow_viewer_login, zone))

        section class="grid-2" id="notifications" {
            div class="panel" {
                div class="panel-head" {
                    div {
                        h2 class="panel-title" { "Notifications" }
                        div class="panel-sub" { "Trigger alerts on stream completion or transcode activity" }
                    }
                }
                div class="panel-body" style="display:flex; flex-direction:column; gap:12px;" {
                    form method="post" action="/api/v1/webhooks/add" class="form-grid" {
                        div class="field" {
                            label for="import_page-7" { "Label" }
                            input id="import_page-7" type="text" name="name" placeholder="Homelab Discord" required;
                        }
                        div class="field" {
                            label for="import_page-8" { "Format" }
                            select id="import_page-8" name="kind" {
                                option value="discord" { "Discord Embed" }
                                option value="slack" { "Slack Message" }
                                option value="json" { "Generic JSON" }
                            }
                        }
                        div class="field" {
                            label for="import_page-9" { "Webhook URL" }
                            input id="import_page-9" type="url" name="url" placeholder="https://discord.com/api/webhooks/..." required;
                        }
                        button type="submit" class="btn" { "+ Add Webhook" }
                    }

                    @if !webhooks.is_empty() {
                        div class="table-scroll" {
                            table class="data-table" {
                                thead { tr { th { "Name" } th { "Kind" } th { "Actions" } } }
                                tbody {
                                    @for wh in webhooks {
                                        tr {
                                            td { strong { (wh.name) } }
                                            td { span class="pill pill-violet" { (wh.kind.to_uppercase()) } }
                                            td style="display:flex; gap:6px;" {
                                                form method="post" action="/api/v1/webhooks/test" {
                                                    input type="hidden" name="id" value=(wh.id);
                                                    button type="submit" class="btn btn-sm" { "Send Test" }
                                                }
                                                form method="post" action="/api/v1/webhooks/delete" {
                                                    input type="hidden" name="id" value=(wh.id);
                                                    button type="submit" class="btn btn-danger btn-sm" { "Delete" }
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

            div class="panel" {
                div class="panel-head" {
                    div {
                        h2 class="panel-title" id="keys" { "API keys" }
                        div class="panel-sub" { "Use header X-Octistat-Key or Bearer token for REST API automation" }
                    }
                }
                div class="panel-body" style="display:flex; flex-direction:column; gap:12px;" {
                    form method="post" action="/api/v1/tokens/create" style="display:flex; gap:8px; align-items:end;" {
                        div class="field" style="flex:1;" {
                            label for="import_page-10" { "Key Label" }
                            input id="import_page-10" type="text" name="label" placeholder="Homepage Widget / Backup Script" required;
                        }
                        button type="submit" class="btn" { "+ Generate Key" }
                    }

                    @if !api_tokens.is_empty() {
                        div class="table-scroll" {
                            table class="data-table" {
                                thead { tr { th { "Label" } th { "Prefix" } th { "Last Used" } th { "" } } }
                                tbody {
                                    @for tk in api_tokens {
                                        tr {
                                            td { strong { (tk.label) } }
                                            td class="mono" { (tk.token_prefix) "…" }
                                            td class="mono" style="color:var(--text-dim); font-size:12px;" {
                                                (tk.last_used_at.as_deref().unwrap_or("Never"))
                                            }
                                            td {
                                                form method="post" action="/api/v1/tokens/delete" {
                                                    input type="hidden" name="id" value=(tk.id);
                                                    button type="submit" class="btn btn-danger btn-sm" { "Revoke" }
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

        (render_appearance())

        section class="panel" id="time-zone" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Time zone" }
                    div class="panel-sub" {
                        "Sets when days begin in charts and history, and how times are shown to everyone. Exports stay in UTC"
                    }
                }
                span class="pill pill-slate" { (zone_label(zone)) }
            }
            div class="panel-body" {
                form method="post" action="/api/v1/time-zone" class="form-grid" {
                    div class="field" {
                        label for="time-zone-name" { "Time zone" }
                        input id="time-zone-name" type="text" name="time_zone" value=(zone.name()) list="time-zones" required autocomplete="off" spellcheck="false" placeholder="America/Denver";
                        datalist id="time-zones" {
                            @for name in chrono_tz::TZ_VARIANTS.iter().map(|z| z.name()).filter(|n| n.contains('/') || *n == "UTC") {
                                option value=(name) {}
                            }
                        }
                    }
                    div style="display:flex; gap:8px; align-items:flex-end; flex-wrap:wrap;" {
                        button type="button" class="btn" id="time-zone-detect" hidden { "Use this browser's" }
                        button type="submit" class="btn btn-primary" { "Save time zone" }
                    }
                }
            }
        }

        // 3. Database Health & Maintenance
        section class="panel" id="database" {
            div class="panel-head" {
                h2 class="panel-title" { "Database" }
                span class="pill pill-emerald" { (health.wal_mode.to_uppercase()) " MODE" }
            }
            div class="panel-body" style="display:flex; flex-direction:column; gap:8px;" {
                div class="db-mini-row mono" {
                    span { "Database File" }
                    strong style="max-width:210px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap;" title=(health.db_path) {
                        (health.db_path)
                    }
                }
                div class="db-mini-row mono" {
                    span { "Storage Footprint" }
                    strong { (fmt_bytes(health.file_size_bytes)) }
                }
                div class="db-mini-row mono" {
                    span { "Playback Sessions" }
                    strong { (fmt_int(health.total_sessions)) }
                }
                div class="db-mini-row mono" {
                    span { "Canonical / Raw Users" }
                    strong { (health.active_canonical_users) " / " (health.total_users) }
                }
                div class="db-mini-row mono" {
                    span { "Active Identity Links" }
                    strong { (health.user_identity_links) }
                }
                div class="db-mini-row mono" {
                    span { "Libraries / Media Items" }
                    strong { (health.total_libraries) " / " (fmt_int(health.total_items)) }
                }
                div class="db-mini-row mono" {
                    span { "History Span" }
                    strong {
                        @if let (Some(e), Some(l)) = (health.earliest_session, health.latest_session) {
                            (e.with_timezone(&zone).format("%Y-%m-%d")) " → " (l.with_timezone(&zone).format("%Y-%m-%d"))
                        } @else {
                            "Empty"
                        }
                    }
                }

                div style="display:flex; flex-wrap:wrap; gap:8px; margin-top:8px; padding-top:10px; border-top:1px solid var(--border);" {
                    form method="post" action="/api/v1/db/optimize" {
                        button type="submit" class="btn btn-sm" { "Optimize database" }
                    }
                    a href="/api/v1/export/octistat.db" class="btn btn-sm" { "SQLite .db Snapshot" }
                    @if overlong_sessions > 0 {
                        form method="post" action="/api/v1/db/repair-sessions"
                            data-confirm=(format!("Shorten {overlong_sessions} imported sessions to their title's length? This can't be undone, so download a snapshot first.")) {
                            button type="submit" class="btn btn-sm" title="Imported sessions that run more than an hour past their title's length" {
                                "Repair " (overlong_sessions) " overlong sessions"
                            }
                        }
                    }
                    a href="/api/v1/export/history.json" class="btn btn-sm" { "Backup JSON" }
                    @if health.demo_sessions == 0 {
                        form method="post" action="/api/v1/demo/seed" {
                            button type="submit" class="btn btn-sm" { "Load demo data" }
                        }
                    } @else {
                        form method="post" action="/api/v1/demo/purge" {
                            button type="submit" class="btn btn-danger btn-sm" { "Remove demo data" }
                        }
                    }
                }
            }
        }

        // 4. Imports: upload, account matching and past jobs, each collapsible
        section class="panel" id="imports" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "Imports" }
                    div class="panel-sub" { "Bring in past history, match its accounts to current users, and review earlier imports." }
                }
            }
            details class="fold" id="upload" data-remember="import-upload" open[health.total_sessions == 0] {
                summary { "Import history" }
                div class="panel-body" {
                    p class="panel-sub" {
                        "Jellystat, Tautulli (Plex) and Playback Reporting. Duplicate sessions are skipped."
                    }
                    form id="import-upload-form" method="post" action="/api/v1/import/upload" enctype="multipart/form-data" style="display:flex; flex-direction:column; gap:12px;" {
                        label for="backup-file-input" id="import-dropzone" class="dropzone" style="cursor:pointer;" {

                            div style="font-weight:700; font-size:14px; color:var(--ink);" {
                                "Choose files or drop backups here"
                            }
                            div style="font-size:12px; color:var(--text-muted); max-width:560px;" {
                                "You can pick files from different folders one at a time or drop multiple at once. Supported: .json · .jsonl · pg_dump .sql · .bac · tautulli.db · Plex library .db · .db.zip · .csv · .tsv"
                            }
                            div id="selected-file-label" class="mono" style="font-size:12px; color:var(--emerald); margin-top:4px;" {
                                "No files queued yet"
                            }
                            input id="backup-file-input" type="file" name="file" multiple
                                  accept=".zip,.json,.jsonl,.ndjson,.bac,.db,.sqlite,.sqlite3,.sql,.csv,.tsv"
                                  style="display:none;";
                        }

                        div id="queued-files-list" class="queued-files-list" hidden {}

                        div class="form-grid" {
                            div class="field" {
                                label for="import_page-1" { "Server Namespace / ID Override (Optional)" }
                                input id="import_page-1" type="text" name="override_server_id" placeholder="Leave blank to preserve original ServerId";
                            }
                            div class="field" {
                                label style="display:flex; align-items:center; gap:7px; cursor:pointer; padding-bottom:6px;" {
                                    input type="checkbox" name="auto_match_users" value="1" checked;
                                    span { "Auto-match imported users to current users by username / email" }
                                }
                            }
                            div style="display:flex; justify-content:flex-end; gap:8px;" {
                                button type="button" id="add-more-files-btn" class="btn" { "+ Add File" }
                                button type="submit" id="import-submit-btn" class="btn btn-primary" disabled { "Import" }
                            }
                        }
                    }
                }
            }
            details class="fold" id="match-accounts" data-remember="import-match" {
                summary {
                    "Match accounts"
                    span class="pill pill-slate" { (unassigned_account_count(patchbay)) " UNASSIGNED" }
                }
                (render_identity_patchbay(patchbay, "/import"))
            }
            @if !imports.is_empty() {
                details class="fold" id="import-log" data-remember="import-log" {
                    summary {
                        "Import log"
                        span class="pill pill-slate" { (imports.len()) }
                    }
                    div class="panel-body-tight table-scroll" {
                        table class="data-table" {
                            thead {
                                tr {
                                    th title=(zone_label(zone)) { "Imported At" }
                                    th { "File" }
                                    th { "Detected Format" }
                                    th { "Sessions Imported" }
                                    th { "Duplicates Skipped" }
                                    th { "Users (Auto-Matched)" }
                                    th { "Libraries / Items" }
                                    th { "Duration" }
                                }
                            }
                            tbody {
                                @for job in imports {
                                    tr {
                                        td class="mono" style="color:var(--text-muted);" {
                                            (job.imported_at.with_timezone(&zone).format("%Y-%m-%d %H:%M:%S"))
                                        }
                                        td class="mono" {
                                            strong { (job.filename) }
                                            @if !job.warnings.is_empty() {
                                                details {
                                                    summary { "Notes" }
                                                    @for note in &job.warnings { div { (note) } }
                                                }
                                            }
                                        }
                                        td { span class="pill pill-cyan" { (job.detected_format) } }
                                        td class="mono" style="color:var(--emerald);" { strong { "+" (fmt_int(job.sessions_imported as i64)) } }
                                        td class="mono" style="color:var(--text-dim);" { (fmt_int(job.sessions_skipped_duplicate as i64)) }
                                        td class="mono" {
                                            (job.users_imported) " (" (job.users_auto_matched) " matched)"
                                        }
                                        td class="mono" { (job.libraries_imported) " / " (job.items_imported) }
                                        td class="mono" { (job.duration_ms) " ms" }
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

/// Who can sign in, and with which accounts.
fn render_people(people: &[Person], allow_viewer_login: bool, zone: Tz) -> Markup {
    // Accounts not linked yet can be added to somebody else.
    let free: Vec<&SignInAccount> = people.iter().filter_map(Person::only_account).collect();
    html! {
        section class="panel" id="people" {
            div class="panel-head" {
                div {
                    h2 class="panel-title" { "User management" }
                    div class="panel-sub" {
                        "Link a person's Jellyfin and Plex accounts, and choose which of them can sign in. Every account that can opens the same data"
                    }
                }
                form method="post" action="/api/v1/auth/toggle-viewer-login" {
                    button type="submit" class="btn btn-sm" {
                        @if allow_viewer_login { "Limit sign-in to administrators" } @else { "Let everyone sign in" }
                    }
                }
            }
            @if !allow_viewer_login {
                p class="panel-body sub" { "Only administrators can sign in right now, whatever is set below." }
            }
            @if people.is_empty() {
                p class="panel-body sub" { "People appear here after a server syncs its users." }
            }
            @for person in people { (render_person(person, &free, zone)) }
        }
    }
}

fn render_person(person: &Person, free: &[&SignInAccount], zone: Tz) -> Markup {
    html! {
        details class="fold person" data-remember=(format!("person-{}", person.user_id)) {
            summary {
                (person.name)
                @for a in &person.accounts {
                    span class="pill" {
                        (a.service()) (if a.sign_in_allowed { " sign-in on" } else { " sign-in off" })
                    }
                }
                @if person.accounts.is_empty() { span class="pill" { "No sign-in" } }
            }
            div class="panel-body" {
                @for a in &person.accounts {
                    div class="account" {
                        div {
                            b { (a.service()) ": " (a.username) }
                            @if a.is_admin { " " span class="pill" { "Administrator" } }
                            small {
                                @if let Some(server) = &a.server_name { (server) " · " }
                                (fmt_int(a.plays)) (if a.plays == 1 { " play" } else { " plays" })
                                @if let Some(seen) = a.last_seen_at {
                                    " · Last active " (seen.with_timezone(&zone).format("%b %-d, %Y"))
                                }
                            }
                        }
                        div class="actions" {
                            form method="post" action="/api/v1/users/sign-in" {
                                input type="hidden" name="user_id" value=(a.user_id);
                                input type="hidden" name="allowed" value=(if a.sign_in_allowed { "0" } else { "1" });
                                button type="submit" class="btn btn-sm" aria-label=(format!("{} for {} {}", if a.sign_in_allowed { "Turn off sign-in" } else { "Turn on sign-in" }, a.service(), a.username)) {
                                    (if a.sign_in_allowed { "Turn off sign-in" } else { "Turn on sign-in" })
                                }
                            }
                            @if a.user_id != person.user_id {
                                form method="post" action="/api/v1/users/unlink"
                                    data-confirm=(format!("Unlink {} {}? Its plays go back to a separate profile.", a.service(), a.username)) {
                                    input type="hidden" name="source_user_id" value=(a.user_id);
                                    button type="submit" class="btn btn-sm" aria-label=(format!("Unlink {} {}", a.service(), a.username)) { "Unlink" }
                                }
                            }
                        }
                    }
                }
                @if person.imported_accounts > 0 {
                    p class="sub" {
                        "Includes history from " (person.imported_accounts) " more "
                        (if person.imported_accounts == 1 { "profile" } else { "profiles" }) ", managed under "
                        a href="#match-accounts" { "Match accounts" } "."
                    }
                }
                @let field = format!("link-{}", person.user_id);
                @if free.iter().any(|a| a.user_id != person.user_id) {
                    form method="post" action="/api/v1/users/add-account" class="account-link" {
                        input type="hidden" name="person_id" value=(person.user_id);
                        div class="field" {
                            label for=(field) { "Link another account" }
                            select id=(field) name="account_id" required {
                                option value="" { "Choose an account" }
                                @for plex in [false, true] {
                                    @let choices: Vec<_> = free.iter().filter(|a| a.is_plex == plex && a.user_id != person.user_id).collect();
                                    @if !choices.is_empty() {
                                        optgroup label=(choices[0].service()) {
                                            @for a in choices {
                                                option value=(a.user_id) {
                                                    (a.username)
                                                    @if let Some(server) = &a.server_name { " (" (server) ")" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        @if !person.accounts.is_empty() {
                            label class="look-check" {
                                input type="checkbox" name="only" value="1";
                                "Make it their only sign-in"
                            }
                        }
                        button type="submit" class="btn btn-primary" { "Link account" }
                    }
                }
            }
        }
    }
}
