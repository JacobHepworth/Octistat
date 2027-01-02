<img src="src/ui/octistat.svg" alt="Octistat octopus with a rising bar chart" width="88" height="88">

# Octistat

**0.1.2**

Octistat is a self-hosted playback dashboard for Jellyfin, Ferrofin, and Plex. See who’s watching, what’s transcoding, and how viewing habits change over time. Bring in history from Jellystat, Tautulli, or Jellyfin Playback Reporting.

The Rust server ships as one executable with embedded styles, JavaScript, icons, and charts. It stores playback data in SQLite. No separate database server, frontend build, or CDN is required.

> **Alpha release.** Expect changes to the interface, API, and database schema. Keep a database snapshot before upgrading or importing large archives. Try the demo with a separate database before connecting a live server.

## Screenshots

These views use the built-in demo data.

![Overview with live streams, activity metrics, and daily watch time](docs/overview.png)

![Viewer timeline with watch-time stats and 24-hour playback blocks](docs/user-timeline.png)

## Quick start

### Docker Compose

Install Docker with Compose and run the following commands.

```sh
git clone https://github.com/JacobHepworth/Octistat.git
cd Octistat
docker compose up -d --build
```

Open [initial setup](http://localhost:8097/setup). Copy the one-time setup token from `docker compose logs octistat`, then sign in with a Jellyfin or Ferrofin administrator account, or create a local administrator for Plex and offline archives. Use a server address reachable from the container. Inside the container, `localhost` points to Octistat itself. For a server on the same computer, use its network address or `http://host.docker.internal:8096`.

Compose builds the image locally, publishes port `8097` on `127.0.0.1` only, and stores `/data/octistat.db` in the `octistat_data` volume. Set `OCTISTAT_PORT` to change the host port. Use `docker compose logs -f octistat` to follow startup and `docker compose down` to stop the service. Keep the named volume when upgrading.

### Local build

Use a current stable Rust toolchain with Cargo and a C compiler for bundled SQLite. Run these commands from the repository root.

```sh
cargo build --release --locked
cargo run --release --locked -- --bind 127.0.0.1:8097
```

Open [setup](http://127.0.0.1:8097/setup) and enter the one-time setup token printed in the server logs. The default local database is `octistat.db` in the working directory. Override it with `--db` or `OCTISTAT_DB`. The default bind address without an override is `0.0.0.0:8097`.

For a disposable demo, stop any instance using this port and run the following command without server credentials in the environment.

```sh
cargo run --locked -- --bind 127.0.0.1:8097 --db ":memory:" --seed-demo --no-auth
```

Open [Overview](http://127.0.0.1:8097/). This command disables sign-in for the local demo and discards the data on exit. Never expose a no-auth instance to other users.

## Connect Plex

1. On the setup page, open **Set up a local administrator instead** and create an account. Plex accounts can sign in once the server is connected, but cannot complete setup. Skip this step if you already have an administrator.
2. Find your server's `X-Plex-Token` with [Plex's instructions](https://support.plex.tv/articles/204059436-finding-an-authentication-token-x-plex-token/). Use the server owner's token.
3. Under **Settings → Server connections**, enter the server URL, such as `http://192.168.1.10:32400`, and the token. Choose **Plex** or leave **Auto-Detect** selected.

Octistat then records live Plex streams alongside your other servers, including progress, pauses, play method, codecs, bitrate, transcode speed, client, and address. It also syncs accounts, libraries, and genres.

**Sign In with Plex** then appears on the sign-in page. It opens plex.tv, and Octistat checks that the account owns the connected server or has access to it. The owner sees the whole server, and everyone else sees only their own timeline. Plex tokens used for signing in are never stored. Octistat must be able to reach plex.tv and the Plex server.

A few things work differently on Plex:

- **Stop** uses Plex's own terminate command, which requires Plex Pass on the account that owns the server. Plex has no on-screen message command, so that control is hidden.
- During a transcode, resolution and bitrate describe the stream being delivered. The original codec is still shown.
- Live recording starts when you connect. To add earlier Plex history, [import a Tautulli backup](#import-history). Do not import Tautulli sessions from after you connected, because Octistat records those separately and they would count twice.
- The token grants access to your server. Octistat stores it in its database, so treat snapshots as private.

## Explore the dashboard

| Page | What you can do |
| --- | --- |
| Overview | Expand a stream for playback details, switch between daily hours and session counts, and inspect peak load. |
| Users | Compare viewers and open a viewer’s data page for their timeline, sessions, IP history, habits, and preferences. |
| Libraries | Compare collections and open a title to review viewers, episode retention, and playback history. |
| Network | Review bandwidth, local and remote traffic, client devices, and transcode causes. |
| History | Search sessions, filter by viewer, media, method, or source, and expand a row for original account and device details. |
| Settings | Connect servers, configure viewer access, manage imports, match imported accounts, set up webhooks and API keys, and download SQLite snapshots. |

### Viewing preferences

On **Overview**, select **Customize** to choose from ten activity metrics, toggle stream details and sparklines, or hide sections, including **Genre mix by viewer**. Drag section cards to reorder them, or drop one on the side of another to show the two side by side on wide screens. **Show all** restores every field, **Compact** keeps the essentials, and **Reset to defaults** restores the original layout. Select **Save layout** to remember your choices in this browser across date ranges. People sharing a browser profile on the same site share this layout. Layout settings are saved in browser storage.

Choose a theme under **Settings → Appearance**. **Ink** is the default. **Abyss** is navy, **Kelp** is green, **Anemone** is plum and orchid, and **Shoreline** is light with a teal sidebar. **Color vision** changes the chart and status colors for protanopia, deuteranopia, tritanopia, or achromatopsia, and **High contrast** uses black or white backgrounds with stronger text, borders, and focus outlines. Both work with any theme. These choices are saved in this browser and also apply to the sign-in page. People who see only their own data have a Settings page with just these options.

**All** and **Last 12 Months** include the full selected history. When **All** covers more than 180 days, the activity chart groups watch time by month so earlier years stay visible. The Now playing panel refreshes as streams start, pause, or stop.

**Genre mix by viewer** shows the eight most active viewers by watch time. Select **All viewers** to see everyone on one page.

### User pages

Each user's page shows their playback timeline, recent sessions with posters, preferences, and viewing habits. Select **Customize** to hide, reorder, or pair its sections. The layout is saved on the server and applies to every user's page, including what viewers see when they sign in. Only administrators can change it.

**IP history** lists the addresses a user streamed from, with first and last use, devices, and how often several streams ran at once. Each of those times lists its streams and flags different IP addresses. Overlaps shorter than a minute and plays estimated from Plex watch history are not counted.

Overview and user pages rank genres and media categories by watch time in the selected period. Each user page also shows a genre pie chart. Each session contributes its full duration to one media category. Genres share that time equally. A 60-minute movie tagged Drama and Mystery contributes 30 minutes to each genre.

The denominator is **all watch time**. A coverage indicator shows how much has genre tags. Untagged sessions still contribute to media categories. Octistat reads tags supplied by playback and import metadata. During server metadata sync it also checks up to 50 watched items missing tags, including parent series when available. An archive without genre metadata may have only category statistics.

The same breakdown is available as `preferences` on `GET /api/v1/stats?range=30d` and `GET /api/v1/users/{id}?range=30d`. It includes `total_secs`, `tagged_secs`, and ranked `genres` and `categories` with seconds and percentages.

**Popular movies and TV** ranks titles by number of viewers, then plays, in the selected period. Posters come from your connected Jellyfin or Ferrofin servers through Octistat, so your browser never contacts the media server or sees its API key. Titles imported from Plex or Tautulli get a poster when a connected Jellyfin or Ferrofin library has the same title. Anything else shows its name instead.

Time ranges use rolling windows. Days follow the time zone under **Settings → Time zone** and can omit a partial day at the start of a window. Historical archives use their latest recorded activity as the reference when the last session is over 36 hours old.

## Import history

Choose **Settings → Import history**. Select or drop one or more files, review account matching, then run the import.

| Source | Formats |
| --- | --- |
| Jellystat | JSON, JSONL, SQLite BAC, PostgreSQL SQL dumps |
| Tautulli | SQLite database, CSV history, JSON exports |
| Plex | Library database, `com.plexapp.plugins.library.db`, for history Tautulli is missing |
| Jellyfin Playback Reporting | CSV or TSV, or pull from a connected server with the plugin installed |

For large files, use the CLI with the intended database path.

```sh
cargo run --release --locked -- --db octistat.db import backups/tautulli.db
cargo run --release --locked -- --db octistat.db import backups/jellystat.json --no-auto-match
```

### Filling gaps from Plex

Plex keeps its own watch history and daily watch totals, even for periods Tautulli missed. Import Tautulli first if you have it, then upload `com.plexapp.plugins.library.db` or a ZIP of it. The file is in Plex's `Plug-in Support/Databases` folder. Use a copy, preferably one of Plex's dated backups, and keep it private because it contains account details. Uploads can be up to 1 GiB.

- Octistat only fills stretches of 30 days or more with no recorded sessions for that Plex account.
- Plex records when a title was finished, not when it started. Start times are estimated from the title's length and scaled down to fit Plex's daily totals.
- Titles marked as watched in bulk, or on days without watch time, are skipped. Titles that were started but not finished are not included, and neither is music.
- Rebuilt plays show **Plex watch history (estimated)** as the client and always list Direct Play. Search History for `estimated` to review them. They are left out of each viewer's main client and transcode share.

The import log lists what was skipped and why.

### Overlong sessions

Tautulli sometimes leaves a session open for hours or months after playback ends. Imports shorten any session that runs more than an hour past its title's length to that length, and the import log says how many. If older imports contain such sessions, **Settings → Database** shows a repair button. Download a snapshot first, because the repair can't be undone. Sessions Octistat recorded itself are never changed.

Use **Settings → Match accounts** to review suggested links, drag or select an account and its destination, then save. Original usernames and IDs are retained. Reimporting the same sessions skips duplicates.

### Combining two accounts

If one person has two current accounts, such as Jellyfin and Plex, open **Settings → Match accounts** and drag one current user onto the other, then save. The account nests inside the one you keep, along with any imported accounts matched to it. Past and future plays from both appear under the account you keep, and signing in with either one shows the combined history. Select **×** on the nested account and save to undo it. Each account gets back its own plays and the imported accounts matched to it.

## Recording and configuration

### Headless recording

To start recording before anyone opens the dashboard, pass one URL and API key pair to the process or set them in the environment used by Docker Compose.

| Server | URL | API key |
| --- | --- | --- |
| Auto-detect | `OCTISTAT_SERVER_URL` | `OCTISTAT_API_KEY` |
| Ferrofin | `FERROFIN_URL` | `FERROFIN_API_KEY` |
| Jellyfin | `JELLYFIN_URL` | `JELLYFIN_API_KEY` |
| Plex | `PLEX_URL` | `PLEX_TOKEN` |

Use the server base URL, including any reverse proxy path. Set `OCTISTAT_SERVER_NAME` for a custom label and `OCTISTAT_POLL_INTERVAL` for a polling interval in seconds. The default is 5 seconds and the allowed range is 2–120. Choose your time zone under **Settings → Time zone**. It decides when days begin in charts and history filters and how times are shown, for everyone who signs in. Until you choose one, Octistat uses `TZ`, for example `America/Denver`, or UTC. Exports and the API keep timestamps in UTC.

Each boot updates and enables the matching URL, so an environment key replaces any key saved in the dashboard. Remove the bootstrap settings after the first boot if you want later dashboard changes to persist. Sign in at `/login` with a Jellyfin or Ferrofin administrator account. With only Plex connected, recording starts right away, and you create a local administrator at `/setup` with the token from the server logs. Keep API keys out of source control.

For interactive Jellyfin or Ferrofin setup, leaving the API key blank lets Octistat reuse or create a dedicated key. Servers without `/Auth/Keys` use the administrator's sign-in token. If that token expires, signing in again as a media server administrator refreshes the recording credentials.

### Checking capture

Unauthenticated `GET /api/v1/health` returns only `status` and `setup_required`. An administrator session or `X-Octistat-Key` receives process and database health separately from `recording`. A recorder is active when the supervisor heartbeat is at most 30 seconds old and at least one enabled server has polled successfully with no current error. A server awaiting its first poll counts only toward `enabled_servers`. Zero active streams can mean nobody is watching. Check `errored_servers` for partial outages and open **Settings** for details.

Octistat checkpoints live playback to SQLite on each poll, updates history during playback, and flushes checkpoints on Ctrl+C or SIGTERM. Keep the `/data` volume across container replacements.

## Backups and access

- Download a SQLite snapshot under **Settings → Database** for a complete backup. Treat snapshots, server keys, webhook URLs, user history, and exports as private.
- History CSV and JSON exports contain up to 5,000 sessions independent of page filters. JSON includes users and account links. Keep a database snapshot for recovery.
- Complete setup on a trusted network before making the dashboard reachable. Setup requires the one-time token from the server logs. Local administrator passwords must be at least 12 characters.
- Sign in at `/login`. Failed sign-in attempts are rate-limited. Jellyfin and Ferrofin administrators and the Plex server's owner see the whole server. Other accounts see only their own data page, history and exports. Under **Settings → User management** you can link a person's Jellyfin and Plex accounts and turn sign-in on or off for each one, so both, either, or neither works. Linked accounts open the same data, and turning a sign-in off ends its open sessions without changing any history. To move someone from Plex to Jellyfin, link their Jellyfin account and select **Make it their only sign-in**. **Limit sign-in to administrators** turns everyone else away and ends their sessions. Automation can use `X-Octistat-Key`.
- Put HTTPS in front of any public URL. Set `OCTISTAT_TRUST_PROXY=1` when a reverse proxy supplies `X-Forwarded-Proto` and `X-Forwarded-For`. It must also pass on `Host` or set `X-Forwarded-Host`, so that Plex can send people back to the right address. Set `OCTISTAT_SECURE_COOKIES=1` to always mark the session cookie `Secure`. Do not publish raw port `8097` to the internet, and never set `OCTISTAT_NO_AUTH` on a reachable instance.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
docker compose config --quiet
```

The server routes live in `src/web.rs`. Page templates and embedded assets are in `src/ui/`. Playback recording, data imports, and preference aggregation live in `src/sync.rs` (Plex support in `src/sync/plex.rs`), `src/importer.rs`, and `src/preferences.rs`. Integration tests use local mock servers and isolated databases.

## License

[MIT](LICENSE)
