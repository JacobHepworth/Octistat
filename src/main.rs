use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tracing::{info, warn};

use octistat::{
    db::{Database, parse_time_zone},
    demo::seed_demo_data,
    importer::{ImportOptions, import_file},
    models::{MediaServer, ServerKind},
    security::{CookieSecureMode, env_flag, generate_setup_token},
    sync::TelemetryEngine,
    web::{AppState, build_router},
};

#[derive(Debug, Parser)]
#[command(
    name = "octistat",
    version,
    about = "Octistat — 100% Rust self-contained analytics, user timelines, and Jellystat/Tautulli migration dashboard for Jellyfin, Ferrofin & Plex"
)]
struct Cli {
    /// Path to Octistat's self-managed SQLite WAL database file
    #[arg(
        long,
        env = "OCTISTAT_DB",
        default_value = "octistat.db",
        global = true
    )]
    db: PathBuf,

    #[command(subcommand)]
    command: Option<Commands>,

    /// Bind address when running the web server directly
    #[arg(long, env = "OCTISTAT_BIND", default_value = "0.0.0.0:8097")]
    bind: String,

    /// Seed realistic multi-user demo telemetry on startup if database is empty
    #[arg(long)]
    seed_demo: bool,

    /// Disable the authentication & first-run setup gate (trusted local debug only)
    #[arg(long, env = "OCTISTAT_NO_AUTH")]
    no_auth: bool,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the Octistat web dashboard and background telemetry engine
    Serve {
        #[arg(long, default_value = "0.0.0.0:8097")]
        bind: String,
        #[arg(long)]
        seed_demo: bool,
        #[arg(long)]
        no_auth: bool,
    },
    /// Import a Jellystat (.json, .jsonl, .bac, .sql) or Tautulli / Plex (tautulli.db, .csv, .json, Plex library .db) backup from CLI
    Import {
        /// Path to backup/export file
        file: PathBuf,
        /// Optional server ID override
        #[arg(long)]
        server_id: Option<String>,
        /// Disable automatic username/email identity matching
        #[arg(long)]
        no_auto_match: bool,
    },
    /// Seed demo telemetry into the database
    SeedDemo,
    /// Purge demo telemetry from the database while keeping real and imported records
    PurgeDemo,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "octistat=info,tower_http=info".into()),
        )
        .init();

    let cli = Cli::parse();
    let db = Database::open(&cli.db)?;

    match cli.command {
        Some(Commands::Import {
            file,
            server_id,
            no_auto_match,
        }) => {
            let report = import_file(
                &db,
                &file,
                &ImportOptions {
                    override_server_id: server_id,
                    auto_match_users: !no_auto_match,
                },
            )?;
            info!(
                "Imported '{}' [{}]: +{} sessions ({} duplicates skipped), {} users ({} auto-matched), {} libraries, {} items in {}ms",
                report.filename,
                report.detected_format,
                report.sessions_imported,
                report.sessions_skipped_duplicate,
                report.users_imported,
                report.users_auto_matched,
                report.libraries_imported,
                report.items_imported,
                report.duration_ms
            );
            Ok(())
        }
        Some(Commands::SeedDemo) => {
            let n = seed_demo_data(&db, None)?;
            info!("Seeded {n} demo telemetry sessions into {:?}", cli.db);
            Ok(())
        }
        Some(Commands::PurgeDemo) => {
            let n = db.purge_demo_data()?;
            info!("Purged {n} demo telemetry sessions from {:?}", cli.db);
            Ok(())
        }
        Some(Commands::Serve {
            bind,
            seed_demo,
            no_auth,
        }) => run_server(db, &bind, seed_demo, !no_auth).await,
        None => run_server(db, &cli.bind, cli.seed_demo, !cli.no_auth).await,
    }
}

fn bootstrap_server(db: &Database, lookup: impl Fn(&str) -> Option<String>) -> Result<()> {
    let read = |name: &str| {
        lookup(name)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let url = read("OCTISTAT_SERVER_URL")
        .map(|url| (url, ServerKind::Auto))
        .or_else(|| read("FERROFIN_URL").map(|url| (url, ServerKind::Ferrofin)))
        .or_else(|| read("JELLYFIN_URL").map(|url| (url, ServerKind::Jellyfin)))
        .or_else(|| read("PLEX_URL").map(|url| (url, ServerKind::Plex)));
    let Some((url, kind)) = url else {
        return Ok(());
    };
    // Never send credentials for one named product to the other product's URL.
    let key = read("OCTISTAT_API_KEY").or_else(|| match kind {
        ServerKind::Ferrofin => read("FERROFIN_API_KEY"),
        ServerKind::Jellyfin => read("JELLYFIN_API_KEY"),
        ServerKind::Plex => read("PLEX_TOKEN"),
        ServerKind::Auto => read("FERROFIN_API_KEY")
            .or_else(|| read("JELLYFIN_API_KEY"))
            .or_else(|| read("PLEX_TOKEN")),
    });
    let Some(key) = key else {
        warn!("Skipping server bootstrap because no matching API key was supplied");
        return Ok(());
    };
    let mut server = db.server_by_url(&url)?.unwrap_or_else(|| {
        let name = match kind {
            ServerKind::Auto => "Media Server",
            other => other.label(),
        };
        MediaServer::new(name.to_owned(), &url, String::new(), kind)
    });
    if let Some(name) = read("OCTISTAT_SERVER_NAME") {
        server.name = name;
    }
    server.api_key = key;
    server.enabled = true;
    server.poll_interval_secs = read("OCTISTAT_POLL_INTERVAL")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(MediaServer::DEFAULT_POLL_SECS)
        .clamp(2, 120);
    db.upsert_server(&server)?;
    info!(
        "Enabled '{}' from environment with a {}s poll interval",
        server.name, server.poll_interval_secs
    );
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        signal(SignalKind::terminate())
            .expect("Failed to listen for SIGTERM")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        result = tokio::signal::ctrl_c() => result.expect("Failed to listen for Ctrl+C"),
        _ = terminate => {}
    }
}

async fn run_server(db: Database, bind: &str, seed_demo: bool, require_auth: bool) -> Result<()> {
    if let Some(name) = std::env::var("TZ").ok().filter(|s| !s.trim().is_empty()) {
        match parse_time_zone(&name) {
            Some(zone) => db.set_default_time_zone(zone)?,
            None => {
                warn!("Ignoring TZ because '{name}' is not a time zone name like America/Denver")
            }
        }
    }
    bootstrap_server(&db, |name| std::env::var(name).ok())?;
    let engine = TelemetryEngine::new(db.clone());

    if seed_demo && db.health()?.total_sessions == 0 {
        let n = seed_demo_data(&db, Some(&engine))?;
        info!("Seeded {n} demo playback sessions");
    }

    let setup_needed = require_auth && !db.has_admin_account()?;

    let mut state = AppState::new(db, engine.clone(), require_auth);
    // Setup can reopen later, once an auto-detected server turns out to be Plex or the last
    // server with sign-in is deleted. Always hold a token so it can never reopen unprotected.
    state.setup_token = require_auth.then(|| generate_setup_token().into());
    if setup_needed {
        state.announce_setup_token();
    }
    state.trust_proxy = env_flag("OCTISTAT_TRUST_PROXY");
    state.cookie_secure =
        CookieSecureMode::from_env(std::env::var("OCTISTAT_SECURE_COOKIES").ok().as_deref());

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let recorder = engine.clone().spawn_background_loop();
    let shutdown = engine.clone();
    info!("Octistat dashboard listening on http://{bind}");
    let result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        shutdown.request_shutdown();
    })
    .await;
    engine.request_shutdown();
    let stopped = recorder.await;
    engine.flush_for_shutdown().await;
    stopped?;
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bootstrap(db: &Database, vars: &[(&str, &str)]) {
        bootstrap_server(db, |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        })
        .unwrap();
    }

    #[test]
    fn headless_bootstrap_is_optional_and_idempotent() {
        let db = Database::open_in_memory().unwrap();
        bootstrap(&db, &[]);
        bootstrap(
            &db,
            &[
                ("JELLYFIN_URL", "http://localhost"),
                ("FERROFIN_API_KEY", "wrong"),
            ],
        );
        assert!(!db.has_admin_account().unwrap());

        bootstrap(
            &db,
            &[
                ("JELLYFIN_URL", "http://LOCALHOST:80/Media/"),
                ("JELLYFIN_API_KEY", "token"),
            ],
        );
        assert!(db.has_admin_account().unwrap());
        let mut original = db.list_servers().unwrap().remove(0);
        assert_eq!(original.kind, ServerKind::Jellyfin);
        assert_eq!(original.poll_interval_secs, 5);
        original.enabled = false;
        db.upsert_server(&original).unwrap();

        bootstrap(
            &db,
            &[
                ("OCTISTAT_SERVER_URL", " http://localhost/Media/// "),
                ("OCTISTAT_API_KEY", " refreshed "),
                ("OCTISTAT_SERVER_NAME", "Living room"),
                ("OCTISTAT_POLL_INTERVAL", "999"),
            ],
        );
        let servers = db.list_servers().unwrap();
        assert_eq!(servers.len(), 1);
        let updated = &servers[0];
        assert_eq!(updated.id, original.id);
        assert!(updated.enabled);
        assert_eq!(updated.api_key, "refreshed");
        assert_eq!(updated.name, "Living room");
        assert_eq!(updated.poll_interval_secs, 120);

        bootstrap(
            &db,
            &[
                ("FERROFIN_URL", "http://localhost/media"),
                ("FERROFIN_API_KEY", "other"),
                ("OCTISTAT_POLL_INTERVAL", "0"),
            ],
        );
        assert_eq!(db.list_servers().unwrap().len(), 2);
        let other = db.server_by_url("http://localhost/media").unwrap().unwrap();
        assert_eq!(other.kind, ServerKind::Ferrofin);
        assert_eq!(other.poll_interval_secs, 2);
    }

    #[test]
    fn plex_bootstrap_still_requires_a_local_administrator() {
        let db = Database::open_in_memory().unwrap();
        let url = ("PLEX_URL", "http://localhost:32400");
        bootstrap(&db, &[url, ("JELLYFIN_API_KEY", "wrong")]);
        assert!(db.list_servers().unwrap().is_empty());
        bootstrap(&db, &[url, ("PLEX_TOKEN", "token")]);
        let server = db.list_servers().unwrap().remove(0);
        assert_eq!(server.kind, ServerKind::Plex);
        assert_eq!(server.api_key, "token");
        assert!(!db.has_admin_account().unwrap());
        db.create_initial_admin("admin", "StrongPass123!").unwrap();
        assert!(db.has_admin_account().unwrap());
    }
}
