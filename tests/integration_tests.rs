use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use tower::ServiceExt;

use octistat::{
    db::Database,
    demo::seed_demo_data,
    importer::{ImportOptions, import_bytes},
    models::{
        BatchIdentityChanges, BatchLinkPair, MediaServer, MediaType, NewPlaybackSession,
        PlayMethod, ServerKind, TimeRange,
    },
    sync::TelemetryEngine,
    web::{AppState, build_router},
};

#[test]
fn test_jellystat_monolithic_json_import_and_dedup() {
    let db = Database::open_in_memory().unwrap();

    let jellystat_backup = json!({
        "jf_users": [
            {
                "Id": "a1b2c3d4-e5f6-7890-abcd-ef1234567890",
                "Name": "jacob",
                "IsAdministrator": true,
                "ServerId": "srv_main"
            }
        ],
        "jf_libraries": [
            {
                "Id": "11112222-3333-4444-5555-666677778888",
                "Name": "Movies 4K",
                "CollectionType": "movies",
                "total_items": 250
            }
        ],
        "jf_library_items": [
            {
                "Id": "99998888-7777-6666-5555-444433332222",
                "Name": "Dune: Part Two",
                "Genres": ["Adventure", "Science fiction", "adventure"],
                "ParentId": "11112222-3333-4444-5555-666677778888",
                "Type": "Movie",
                "RunTimeTicks": 99_600_000_000_i64,
                "Width": 3840,
                "Height": 2160,
                "Container": "mkv"
            }
        ],
        "jf_playback_activity": [
            {
                "Id": "act_1",
                "UserId": "a1b2c3d4-e5f6-7890-abcd-ef1234567890",
                "UserName": "jacob",
                "NowPlayingItemId": "99998888-7777-6666-5555-444433332222",
                "NowPlayingItemName": "Dune: Part Two",
                "PlaybackDuration": 9850,
                "ActivityDateInserted": "2026-12-20T22:30:00Z",
                "Client": "Swiftfin",
                "DeviceName": "Apple TV 4K",
                "PlayMethod": "DirectPlay",
                "RemoteEndPoint": "10.0.0.15",
                "MediaStreams": [
                    {"Type": "Video", "Codec": "hevc", "Width": 3840, "Height": 2160, "VideoRange": "HDR10", "BitRate": 48500000},
                    {"Type": "Audio", "Codec": "truehd"}
                ]
            },
            {
                "Id": "act_2",
                "UserId": "a1b2c3d4e5f67890abcdef1234567890",
                "UserName": "jacob",
                "NowPlayingItemId": "ep_sev_01",
                "EpisodeId": "ep_sev_04",
                "NowPlayingItemName": "Woe's Hollow",
                "SeriesName": "Severance",
                "SeasonName": "Season 2",
                "ParentIndexNumber": 2,
                "IndexNumber": 4,
                "PlaybackDuration": 3100,
                "ActivityDateInserted": "2026-12-21T21:15:00Z",
                "Client": "Jellyfin Web",
                "DeviceName": "Firefox",
                "PlayMethod": "Transcode",
                "TranscodingInfo": {"VideoCodec": "h264", "AudioCodec": "aac", "Bitrate": 12000000}
            }
        ]
    });

    let payload = serde_json::to_vec(&jellystat_backup).unwrap();
    let r1 = import_bytes(
        &db,
        "jellystat_v1.json",
        &payload,
        &ImportOptions::default(),
    )
    .unwrap();
    assert_eq!(r1.sessions_imported, 2);
    assert_eq!(r1.sessions_skipped_duplicate, 0);
    assert_eq!(r1.libraries_imported, 1);

    // Second import of identical backup must skip 100% as duplicates
    let r2 = import_bytes(
        &db,
        "jellystat_v1.json",
        &payload,
        &ImportOptions::default(),
    )
    .unwrap();
    assert_eq!(r2.sessions_imported, 0);
    assert_eq!(r2.sessions_skipped_duplicate, 2);

    let overview = db.overview_analytics(TimeRange::Days30).unwrap();
    assert_eq!(overview.total_plays, 2);
    assert_eq!(overview.total_watch_secs, 9850 + 3100);
    assert_eq!(overview.transcode_count, 1);
    let p = &overview.preferences;
    assert_eq!(p.tagged_secs, 9850);
    assert_eq!(p.genres.len(), 2);
    assert_eq!(p.genres[0].seconds, 4925.0);
    assert_eq!(p.total_secs, 12950);
    assert_eq!(p.categories.iter().map(|r| r.seconds).sum::<f64>(), 12950.);
    assert_eq!(p.genres[0].percent, 492500. / 12950.);
}

#[test]
fn test_jellystat_jsonl_and_v2_bac_sqlite_import() {
    let db = Database::open_in_memory().unwrap();

    // 1. Streaming JSONL format
    let jsonl = concat!(
        r#"{"table":"jf_users","data":{"user_id":"u_elena","name":"elena","is_admin":false}}"#,
        "\n",
        r#"{"table":"jf_playback_activity","data":{"id":501,"user_id":"u_elena","item_id":"m_arrival","item_type":"Movie","item_name":"Arrival","row_played_duration":6900.0,"client":"Findroid","device_name":"Pixel 9","play_method":"DirectPlay","date_created":"2026-12-18T20:00:00Z","played_to_completion":true}}"#,
        "\n"
    );
    let r_jsonl = import_bytes(
        &db,
        "backup.jsonl",
        jsonl.as_bytes(),
        &ImportOptions::default(),
    )
    .unwrap();
    assert_eq!(r_jsonl.sessions_imported, 1);

    // 2. Jellystat v2 .bac SQLite container format
    let tmp = tempfile::NamedTempFile::new().unwrap();
    {
        let bac = Connection::open(tmp.path()).unwrap();
        bac.execute_batch(
            "
            CREATE TABLE jf_users (user_id TEXT, name TEXT, is_admin INTEGER);
            INSERT INTO jf_users VALUES ('u_marcus', 'marcus', 0);
            CREATE TABLE jf_playback_activity (
                id INTEGER PRIMARY KEY,
                user_id TEXT,
                item_id TEXT,
                item_type TEXT,
                item_name TEXT,
                series_name TEXT,
                row_played_duration REAL,
                client TEXT,
                device_name TEXT,
                play_method TEXT,
                date_created TEXT
            );
            INSERT INTO jf_playback_activity VALUES (
                1, 'u_marcus', 'ep_silo_1', 'Episode', 'The Engineer', 'Silo',
                2940.0, 'Jellyfin Media Player', 'HTPC', 'DirectStream', '2026-12-19T21:45:00Z'
            );
            ",
        )
        .unwrap();
    }
    let bac_bytes = std::fs::read(tmp.path()).unwrap();
    let r_bac = import_bytes(
        &db,
        "jellystat_v2.bac",
        &bac_bytes,
        &ImportOptions::default(),
    )
    .unwrap();
    assert_eq!(r_bac.sessions_imported, 1);
    assert!(r_bac.detected_format.contains("Jellystat SQLite"));

    let h = db.health().unwrap();
    assert_eq!(h.total_sessions, 2);
}

#[test]
fn test_tautulli_plex_sqlite_and_csv_import_plus_user_matching() {
    let db = Database::open_in_memory().unwrap();

    // First create current Ferrofin server users ("jacob" and "elena")
    let jacob_cur = db
        .create_current_user("jacob", Some("Jacob"), true)
        .unwrap();
    let elena_cur = db
        .create_current_user("elena", Some("Elena"), false)
        .unwrap();

    // Build a realistic Plex `tautulli.db` SQLite database!
    let tmp = tempfile::NamedTempFile::new().unwrap();
    {
        let tdb = Connection::open(tmp.path()).unwrap();
        tdb.execute_batch(
            "
            CREATE TABLE users (
                user_id INTEGER PRIMARY KEY,
                username TEXT,
                friendly_name TEXT,
                email TEXT,
                is_admin INTEGER
            );
            INSERT INTO users VALUES (108442, 'jacob_plex', 'Jacob', 'jacob@example.com', 1);
            INSERT INTO users VALUES (209991, 'plex_roommate_old', 'Roommate Legacy', 'rm@example.com', 0);

            CREATE TABLE library_sections (
                section_id INTEGER PRIMARY KEY,
                section_name TEXT,
                section_type TEXT,
                count INTEGER
            );
            INSERT INTO library_sections VALUES (1, 'Plex Movies', 'movie', 410);
            INSERT INTO library_sections VALUES (2, 'Plex TV Shows', 'show', 180);

            CREATE TABLE session_history (
                id INTEGER PRIMARY KEY,
                started INTEGER,
                stopped INTEGER,
                paused_counter INTEGER,
                user_id INTEGER,
                user TEXT,
                ip_address TEXT,
                platform TEXT,
                product TEXT,
                player TEXT,
                rating_key INTEGER,
                section_id INTEGER,
                view_offset INTEGER
            );
            CREATE TABLE session_history_metadata (
                id INTEGER PRIMARY KEY,
                media_type TEXT,
                title TEXT,
                parent_title TEXT,
                grandparent_title TEXT,
                parent_media_index INTEGER,
                media_index INTEGER,
                year INTEGER,
                duration INTEGER
            );
            CREATE TABLE session_history_media_info (
                id INTEGER PRIMARY KEY,
                transcode_decision TEXT,
                video_codec TEXT,
                audio_codec TEXT,
                transcode_video_codec TEXT,
                video_full_resolution TEXT,
                container TEXT,
                bitrate INTEGER
            );

            INSERT INTO session_history VALUES
                (10, 1766000000, 1766003200, 200, 108442, 'jacob_plex', '192.168.1.20', 'tvOS', 'Plex for Apple TV', 'Apple TV 4K', 5501, 2, 2950000),
                (11, 1766004000, 1766011000, 100, 209991, 'plex_roommate_old', '192.168.1.33', 'Chrome', 'Plex Web', 'Chrome Browser', 9901, 1, 6800000);

            INSERT INTO session_history_metadata VALUES
                (10, 'episode', 'Aldhani', 'Season 1', 'Andor', 1, 4, 2022, 3000000),
                (11, 'movie', 'Blade Runner 2049', '', '', NULL, NULL, 2017, 9780000);

            INSERT INTO session_history_media_info VALUES
                (10, 'direct play', 'hevc', 'eac3', '', '4k', 'mkv', 21400),
                (11, 'transcode', 'hevc', 'truehd', 'h264', '1080p', 'mkv', 12000);
            ",
        )
        .unwrap();
    }

    let tautulli_bytes = std::fs::read(tmp.path()).unwrap();
    let report = import_bytes(
        &db,
        "tautulli.db",
        &tautulli_bytes,
        &ImportOptions {
            override_server_id: None,
            auto_match_users: true,
        },
    )
    .unwrap();

    assert_eq!(report.detected_format, "Tautulli SQLite Database (Plex)");
    assert_eq!(report.sessions_imported, 2);
    // `jacob_plex` (friendly_name "Jacob") should have automatically matched into `jacob_cur`!
    assert_eq!(report.users_auto_matched, 1);

    // Also verify `.db.zip` archived Tautulli backup extracts and imports cleanly!
    {
        use std::io::Write;
        let mut zip_buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_buf));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("tautulli.backup-20261121190326.sched.db", opts)
                .unwrap();
            zw.write_all(&tautulli_bytes).unwrap();
            zw.finish().unwrap();
        }
        let zip_db = Database::open_in_memory().unwrap();
        let zip_rep = import_bytes(
            &zip_db,
            "tautulli.backup-20261121190326.sched.db.zip",
            &zip_buf,
            &ImportOptions::default(),
        )
        .unwrap();
        assert_eq!(zip_rep.sessions_imported, 2);
        assert!(zip_rep.detected_format.contains("extracted from ZIP"));

        // Verify a config.ini-only ZIP gives a helpful error message
        let mut ini_zip = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut ini_zip));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("config.ini", opts).unwrap();
            zw.write_all(b"[General]\nhttp_port = 8181\n").unwrap();
            zw.finish().unwrap();
        }
        let ini_err = import_bytes(
            &zip_db,
            "config.backup-20261122.sched.ini.zip",
            &ini_zip,
            &ImportOptions::default(),
        )
        .unwrap_err();
        assert!(ini_err.to_string().contains("config (.ini)"));
    }

    // Also import a Tautulli CSV row for `elena`
    let tautulli_csv = "\
started,stopped,paused_counter,user,friendly_name,platform,product,player,media_type,title,grandparent_title,parent_media_index,media_index,transcode_decision,video_codec,video_resolution\n\
1766100000,1766102800,0,elena_plex,Elena,Android,Plex for Android,Galaxy Tab,episode,Kassa,Andor,1,1,copy,hevc,1080p\n";

    let csv_report = import_bytes(
        &db,
        "tautulli_export.csv",
        tautulli_csv.as_bytes(),
        &ImportOptions::default(),
    )
    .unwrap();
    assert_eq!(csv_report.sessions_imported, 1);
    assert_eq!(csv_report.users_auto_matched, 1);

    // Verify Elena's unified profile received the Plex DirectStream ("copy") episode
    let elena_detail = db
        .user_detail_analytics(&elena_cur.user_id, TimeRange::All)
        .unwrap()
        .unwrap();
    assert_eq!(elena_detail.summary.play_count, 1);
    assert_eq!(
        elena_detail.recent_sessions[0].play_method,
        PlayMethod::DirectStream
    );

    // Manually match `tautulli:209991` (Roommate Legacy) into `jacob_cur`, verify unified count = 2, then UNLINK and verify restoration!
    let moved = db
        .link_user_identity("tautulli:209991", &jacob_cur.user_id, "manual")
        .unwrap();
    assert_eq!(moved, 1);

    let jacob_unified = db
        .user_detail_analytics(&jacob_cur.user_id, TimeRange::All)
        .unwrap()
        .unwrap();
    assert_eq!(jacob_unified.summary.play_count, 2);
    assert_eq!(jacob_unified.linked_identities.len(), 2);

    // Unlink `tautulli:209991` and verify Jacob drops back to 1 play while `tautulli:209991` regains its 1 play!
    let restored = db.unlink_user_identity("tautulli:209991").unwrap();
    assert_eq!(restored, 1);

    let jacob_after = db
        .user_detail_analytics(&jacob_cur.user_id, TimeRange::All)
        .unwrap()
        .unwrap();
    assert_eq!(jacob_after.summary.play_count, 1);
    assert_eq!(jacob_after.summary.total_watch_secs, 3000); // (3200 - 200 paused)

    let roommate_after = db
        .user_detail_analytics("tautulli:209991", TimeRange::All)
        .unwrap()
        .unwrap();
    assert_eq!(roommate_after.summary.play_count, 1);

    // Test Multi-Column Identity Patchbay & Atomic Batch Wire Merging!
    let patchbay = db.identity_patchbay_data().unwrap();
    // Should have at least 1 Tautulli import column + 1 Current Server Users target column
    assert!(patchbay.columns.len() >= 2);
    assert!(patchbay.columns.last().unwrap().is_target_column);

    let (batch_linked, batch_unlinked, _) = db
        .apply_batch_identity_changes(&BatchIdentityChanges {
            links: vec![BatchLinkPair {
                source_user_id: "tautulli:209991".to_string(),
                target_user_id: jacob_cur.user_id.clone(),
            }],
            unlinks: vec!["tautulli:elena_plex".to_string()],
        })
        .unwrap();
    assert_eq!(batch_linked, 1);
    assert_eq!(batch_unlinked, 1);
}

#[tokio::test]
async fn test_in_process_mock_ferrofin_sync_and_dashboard_routes() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    // Spin up an isolated in-process mock Ferrofin server on 127.0.0.1:0 (random ephemeral loopback port)
    let stream_active = Arc::new(AtomicBool::new(true));
    let flag = stream_active.clone();

    let mock_ferrofin = Router::new()
        .route(
            "/System/Info",
            get(|| async {
                Json(json!({
                    "Id": "ferro_mock_01",
                    "ServerName": "MockFerrofin",
                    "ProductName": "Ferrofin Server",
                    "Version": "0.9.5"
                }))
            }),
        )
        .route(
            "/Users/AuthenticateByName",
            post(|Json(payload): Json<serde_json::Value>| async move {
                let uname = payload["Username"].as_str().unwrap_or("");
                let pw = payload["Pw"].as_str().unwrap_or("");
                if uname == "jacob" && pw == "ferro_admin_pw" {
                    (
                        axum::http::StatusCode::OK,
                        Json(json!({
                            "User": {
                                "Id": "f0001111-2222-3333-4444-555566667777",
                                "Name": "jacob",
                                "Policy": {"IsAdministrator": true, "IsDisabled": false}
                            },
                            "AccessToken": "tok_admin_123",
                            "ServerId": "ferro_mock_01"
                        })),
                    )
                } else if uname == "elena" && pw == "ferro_viewer_pw" {
                    (
                        axum::http::StatusCode::OK,
                        Json(json!({
                            "User": {
                                "Id": "demo:usr_elena",
                                "Name": "elena",
                                "Policy": {"IsAdministrator": false, "IsDisabled": false}
                            },
                            "AccessToken": "tok_elena_456",
                            "ServerId": "ferro_mock_01"
                        })),
                    )
                } else {
                    (
                        axum::http::StatusCode::UNAUTHORIZED,
                        Json(json!({"error": "invalid credentials"})),
                    )
                }
            }),
        )
        .route(
            "/Users",
            get(|| async {
                Json(json!([
                    {
                        "Id": "f0001111-2222-3333-4444-555566667777",
                        "Name": "jacob",
                        "Policy": {"IsAdministrator": true, "IsDisabled": false}
                    }
                ]))
            }),
        )
        .route(
            "/Library/VirtualFolders",
            get(|| async {
                Json(json!([
                    {"ItemId": "lib_01", "Name": "Movies", "CollectionType": "movies"}
                ]))
            }),
        )
        .route(
            "/Items",
            get(|| async { Json(json!({"TotalRecordCount": 128, "Items":[{"Id":"mov_interstellar","Genres":["Science fiction"]}]})) }),
        )
        .route(
            "/Sessions",
            get(move || {
                let is_on = flag.load(Ordering::SeqCst);
                async move {
                    if is_on {
                        Json(json!([
                            {
                                "Id": "sess_abc",
                                "UserId": "f0001111-2222-3333-4444-555566667777",
                                "UserName": "jacob",
                                "Client": "Swiftfin",
                                "DeviceName": "Apple TV",
                                "RemoteEndPoint": "127.0.0.1",
                                "PlayState": {
                                    "PositionTicks": 12_000_000_000_i64,
                                    "IsPaused": false,
                                    "PlayMethod": "DirectPlay"
                                },
                                "NowPlayingItem": {
                                    "Id": "mov_interstellar",
                                    "Name": "Interstellar",
                                    "Type": "Movie",
                                    "RunTimeTicks": 100_000_000_000_i64,
                                    "Container": "mkv",
                                    "Width": 3840,
                                    "Height": 2160
                                }
                            }
                        ]))
                    } else {
                        Json(json!([]))
                    }
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_ferrofin).await;
    });

    let db = Database::open_in_memory().unwrap();
    let engine = TelemetryEngine::new(db.clone());

    let srv = MediaServer {
        id: "test_ferro".to_string(),
        name: "Test Ferrofin".to_string(),
        url: format!("http://{addr}"),
        api_key: "mock_token".to_string(),
        kind: ServerKind::Auto,
        detected_product: None,
        detected_version: None,
        poll_interval_secs: 12,
        enabled: true,
        last_sync_at: None,
        last_error: None,
        last_error_at: None,
        consecutive_failures: 0,
    };
    db.upsert_server(&srv).unwrap();

    // 1. Metadata sync detects Ferrofin!
    let (u_cnt, l_cnt) = engine.sync_server_metadata(&srv).await.unwrap();
    assert_eq!(u_cnt, 1);
    assert_eq!(l_cnt, 1);
    let saved_srv = &db.list_servers().unwrap()[0];
    assert_eq!(saved_srv.detected_product.as_deref(), Some("Ferrofin"));

    // 2. Poll active session (1 live stream), then stop stream and poll again to flush to SQLite!
    let live_cnt = engine.poll_server_sessions(saved_srv).await.unwrap();
    assert_eq!(live_cnt, 1);
    assert_eq!(engine.active_streams().len(), 1);

    stream_active.store(false, Ordering::SeqCst);
    let live_cnt_after = engine.poll_server_sessions(saved_srv).await.unwrap();
    assert_eq!(live_cnt_after, 0);
    assert_eq!(db.health().unwrap().total_sessions, 1);

    engine.sync_server_metadata(saved_srv).await.unwrap();
    let prefs = db.overview_analytics(TimeRange::All).unwrap().preferences;
    assert_eq!(prefs.genres[0].label, "Science fiction");
    assert_eq!(prefs.tagged_secs, prefs.total_secs);

    // 3. Seed demo telemetry & exercise all HTML & JSON web dashboard endpoints
    let seeded = seed_demo_data(&db, Some(&engine)).unwrap();
    assert!(seeded > 50);

    let app = build_router(AppState::new(db.clone(), engine.clone(), false));

    for (uri, expected_marker) in [
        ("/?range=30d", "calendar-svg"),
        ("/users?range=30d", "users-table"),
        ("/import", "dnd-board"),
        ("/api/v1/users/patchbay", "\"columns\""),
        ("/users/demo%3Ausr_jacob?range=90d&days=35", "swimlane-svg"),
        ("/libraries?range=30d", "Cinema 4K"),
        ("/media?title=Severance&range=90d", "Episode retention"),
        ("/telemetry?range=90d", "Local vs remote"),
        ("/history", "history-filters"),
        ("/import", "import-upload-form"),
        ("/api/v1/stats?range=30d", "\"total_plays\""),
        ("/api/v1/telemetry?range=90d", "\"lan_plays\""),
        ("/api/v1/export/history.csv", "started_at,ended_at"),
        ("/api/v1/export/octistat.db", "SQLite format 3"),
    ] {
        let resp = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "Route {uri} failed");
        let body_bytes = axum::body::to_bytes(resp.into_body(), 20 * 1024 * 1024)
            .await
            .unwrap();
        let body_txt = String::from_utf8_lossy(&body_bytes);
        if uri == "/?range=30d" {
            assert_eq!(
                body_txt.matches("<section data-widget=\"").count()
                    + body_txt.matches("<div data-widget=\"").count(),
                14
            );
            assert_eq!(body_txt.matches("data-metric=\"").count(), 10);
            for marker in [
                "id=\"customize\"",
                "id=\"home-settings\"",
                "id=\"section-options\"",
                "octistat.overview.v1",
                "Genre mix by viewer",
                "/partials/live",
                "EventSource",
            ] {
                assert!(body_txt.contains(marker), "Missing {marker}");
            }
        }
        if uri.starts_with("/users") {
            // Account matching lives only in Settings.
            for marker in ["dnd-merger-panel", "/api/v1/users/link", "Match accounts"] {
                assert!(!body_txt.contains(marker), "{uri} contains {marker}");
            }
        }
        assert!(
            body_txt.contains(expected_marker),
            "Route {uri} did not contain expected marker '{expected_marker}'"
        );
    }

    // 4. Test Ferrofin / Jellyfin `/Users/AuthenticateByName` SSO Login (both Admin & Scoped Viewer!)
    let admin_auth = engine
        .authenticate_by_name(&format!("http://{addr}"), "jacob", "ferro_admin_pw")
        .await
        .unwrap();
    assert!(admin_auth.is_admin);
    assert_eq!(admin_auth.user_id, "f0001111222233334444555566667777");

    let viewer_auth = engine
        .authenticate_by_name(&format!("http://{addr}"), "elena", "ferro_viewer_pw")
        .await
        .unwrap();
    assert!(!viewer_auth.is_admin);

    let viewer_tok = db
        .create_media_sso_session(
            &viewer_auth.username,
            &viewer_auth.user_id,
            false,
            "ferrofin",
        )
        .unwrap();

    let authed_app = build_router(AppState::new(db.clone(), engine.clone(), true));

    // Viewer accessing `/` redirects straight to their own `/users/demo%3Ausr_elena` timeline
    let v_root = authed_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header("cookie", format!("octistat_session={viewer_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(v_root.status(), 303);
    assert_eq!(
        v_root.headers().get("location").unwrap(),
        "/users/demo%3Ausr_elena"
    );

    // Viewer accessing their own timeline succeeds (`200 OK`)
    let v_self = authed_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/users/demo%3Ausr_elena")
                .header("cookie", format!("octistat_session={viewer_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(v_self.status(), 200);

    // Viewer trying to mutate admin endpoints (`POST /api/v1/demo/purge`) is blocked `403 Forbidden`
    let v_admin_attempt = authed_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/demo/purge")
                .header("cookie", format!("octistat_session={viewer_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(v_admin_attempt.status(), 403);
}

#[tokio::test]
async fn test_first_run_setup_gate_auth_and_postgres_pgdump_import() {
    let db = Database::open_in_memory().unwrap();
    let engine = TelemetryEngine::new(db.clone());

    // Test PostgreSQL `pg_dump` (.sql) Jellystat import!
    let pg_dump = "\
-- PostgreSQL database dump\n\
COPY public.jf_users (\"Id\", \"Name\", \"IsAdministrator\") FROM stdin;\n\
u_pg_01\tjacob\tt\n\
\\.\n\
COPY public.jf_libraries (\"Id\", \"Name\", \"CollectionType\") FROM stdin;\n\
lib_pg_1\t4K Movies\tmovies\n\
\\.\n\
COPY public.jf_playback_activity (\"Id\", \"UserId\", \"UserName\", \"NowPlayingItemId\", \"NowPlayingItemName\", \"PlaybackDuration\", \"ActivityDateInserted\", \"Client\", \"DeviceName\", \"PlayMethod\", \"MediaStreams\", \"RemoteEndPoint\") FROM stdin;\n\
pg_act_1\tu_pg_01\tjacob\tmov_1\tOppenheimer\t10500\t2026-12-22 20:00:00+00\tSwiftfin\tApple TV\tDirectPlay\t[{\"Type\":\"Video\",\"Codec\":\"hevc\",\"Width\":3840,\"Height\":2160,\"VideoRange\":\"HDR10\"}]\t192.168.1.55\n\
\\.\n";

    let rep = import_bytes(
        &db,
        "jellystat_dump.sql",
        pg_dump.as_bytes(),
        &ImportOptions::default(),
    )
    .unwrap();
    assert_eq!(rep.detected_format, "Jellystat PostgreSQL Dump (.sql)");
    assert_eq!(rep.sessions_imported, 1);
    assert_eq!(rep.users_imported, 1);

    // Test First-Run Setup Gate (`require_auth: true`)!
    let app = build_router(AppState::new(db.clone(), engine, true));

    // 1. `/api/v1/health` must be 200 OK and report `"setup_required":true` BEFORE setup!
    let health_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_resp.status(), 200);
    let h_body = axum::body::to_bytes(health_resp.into_body(), 65536)
        .await
        .unwrap();
    let h_json: serde_json::Value = serde_json::from_slice(&h_body).unwrap();
    assert_eq!(h_json["setup_required"], serde_json::Value::Bool(true));
    assert!(h_json.get("database").is_none());
    assert!(h_json.get("recording").is_none());

    // 2. Unconfigured `GET /` must redirect to `/setup`!
    let root_resp = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(root_resp.status(), 303);
    assert_eq!(root_resp.headers().get("location").unwrap(), "/setup");

    // 3. Complete setup via DB/auth and verify API key access works while anonymous `/` redirects to `/login`
    let session_tok = db.create_initial_admin("admin", "StrongPass123!").unwrap();
    let api_key = db.create_api_token("CI Test").unwrap();

    let anon_resp = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(anon_resp.status(), 303);
    assert_eq!(anon_resp.headers().get("location").unwrap(), "/login");

    let cookie_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header("cookie", format!("octistat_session={session_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cookie_resp.status(), 200);

    let key_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/stats")
                .header("x-octistat-key", api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(key_resp.status(), 200);

    // 4. Verify legacy v2 `auth_sessions` (`admin_id INTEGER NOT NULL`) auto-migrates cleanly for SSO!
    let tmp_db = tempfile::NamedTempFile::new().unwrap();
    {
        let raw_conn = Connection::open(tmp_db.path()).unwrap();
        raw_conn
            .execute_batch(
                "
                CREATE TABLE auth_sessions (
                    token_hash TEXT PRIMARY KEY,
                    admin_id INTEGER NOT NULL,
                    created_at TEXT NOT NULL,
                    expires_at TEXT NOT NULL
                );
                ",
            )
            .unwrap();
    }
    let upgraded_db = Database::open(tmp_db.path()).unwrap();
    let sso_tok = upgraded_db
        .create_media_sso_session("jacob", "uid_123", true, "ferrofin")
        .unwrap();
    assert!(
        upgraded_db
            .validate_session_principal(&sso_tok)
            .unwrap()
            .is_some()
    );
}

async fn serve_mock(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

fn movie(session: &str, seconds: i64) -> Value {
    json!({
        "Id": session, "UserId": "viewer", "UserName": "Alice",
        "PlayState": {"PositionTicks": seconds * 10_000_000, "IsPaused": false},
        "NowPlayingItem": {
            "Id": "movie", "Name": "First Film", "Type": "Movie",
            "RunTimeTicks": 72_000_000_000_i64
        }
    })
}

struct Recorder {
    db: Database,
    engine: TelemetryEngine,
    server: MediaServer,
    response: tokio::sync::watch::Sender<(StatusCode, Value)>,
}

impl Recorder {
    async fn new(db: Database) -> Self {
        let (response, rx) = tokio::sync::watch::channel((StatusCode::OK, json!([])));
        let url = serve_mock(
            Router::new()
                .route(
                    "/Sessions",
                    get(move || {
                        let (status, body) = rx.borrow().clone();
                        async move { (status, Json(body)) }
                    }),
                )
                .route(
                    "/System/Info",
                    get(|| async { Json(json!({"ProductName": "Jellyfin", "Version": "10"})) }),
                )
                .route("/Users", get(|| async { Json(json!([])) }))
                .route("/Library/VirtualFolders", get(|| async { Json(json!([])) })),
        )
        .await;
        let server = MediaServer::new(
            "Local mock".into(),
            &url,
            "mock-token".into(),
            ServerKind::Auto,
        );
        db.upsert_server(&server).unwrap();
        let engine = TelemetryEngine::new(db.clone());
        Self {
            db,
            engine,
            server,
            response,
        }
    }

    async fn poll(&self, body: Value) -> usize {
        self.response.send_replace((StatusCode::OK, body));
        self.engine
            .poll_server_sessions(&self.server)
            .await
            .unwrap()
    }

    fn history(&self) -> (String, i64) {
        assert_eq!(self.db.health().unwrap().total_sessions, 1);
        self.db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT fingerprint, duration_secs FROM playback_sessions",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .unwrap()
    }

    fn app(&self) -> Router {
        build_router(AppState::new(self.db.clone(), self.engine.clone(), false))
    }
}

#[tokio::test]
async fn live_history_survives_restart_and_recovers_playhead_gap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("recorder.db");
    let mut rec = Recorder::new(Database::open(&path).unwrap()).await;
    assert_eq!(rec.poll(json!([movie("player", 10)])).await, 1);
    let (fingerprint, duration) = rec.history();
    assert_eq!(duration, 10);

    // Backdate the checkpoint instead of waiting through an actual outage. No shutdown flush.
    rec.db
        .with_conn(|conn| {
            conn.execute(
                "UPDATE live_sessions SET last_seen_epoch = last_seen_epoch - 100,
             state_json = json_set(state_json, '$.last_seen_at', ?1)",
                [(chrono::Utc::now() - chrono::Duration::seconds(100)).to_rfc3339()],
            )?;
            Ok(())
        })
        .unwrap();
    rec.engine = TelemetryEngine::new(rec.db.clone());
    assert_eq!(rec.engine.active_streams()[0].position_secs, 10);
    // Only 70 of the missing 100 seconds were watched.
    assert_eq!(rec.poll(json!([movie("player", 80)])).await, 1);
    assert_eq!(rec.history(), (fingerprint.clone(), 80));

    rec.engine.flush_for_shutdown().await;
    let server = rec.server.clone();
    let response = rec.response.clone();
    drop(rec);
    let db = Database::open(&path).unwrap();
    let engine = TelemetryEngine::new(db.clone());
    assert_eq!(engine.active_streams()[0].active_watch_secs, 80);
    response.send_replace((StatusCode::OK, json!([])));
    assert_eq!(engine.poll_server_sessions(&server).await.unwrap(), 0);
    assert!(db.load_live_session_checkpoints().unwrap().is_empty());
    assert_eq!(db.health().unwrap().total_sessions, 1);
    db.with_conn(|conn| {
        let saved: String =
            conn.query_row("SELECT fingerprint FROM playback_sessions", [], |r| {
                r.get(0)
            })?;
        assert_eq!(saved, fingerprint);
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn late_ferrofin_detection_corrects_in_progress_history() {
    let url = serve_mock(
        Router::new()
            .route(
                "/Sessions",
                get(|| async { Json(json!([movie("first", 12)])) }),
            )
            .route(
                "/System/Info",
                get(|| async { Json(json!({"productName": "Ferrofin"})) }),
            ),
    )
    .await;
    let server = MediaServer::new("Local".into(), &url, "mock".into(), ServerKind::Auto);
    let db = Database::open_in_memory().unwrap();
    db.upsert_server(&server).unwrap();
    let engine = TelemetryEngine::new(db.clone());
    engine.poll_server_sessions(&server).await.unwrap();
    // Detection succeeds before the deliberately unavailable /Users endpoint.
    assert!(engine.sync_server_metadata(&server).await.is_err());
    engine.poll_server_sessions(&server).await.unwrap();
    assert_eq!(engine.active_streams()[0].server_kind, "Ferrofin");
    assert_eq!(db.health().unwrap().total_sessions, 1);
    db.with_conn(|conn| {
        let source: String =
            conn.query_row("SELECT source FROM playback_sessions", [], |r| r.get(0))?;
        assert_eq!(source, "live_ferrofin");
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn client_id_rotation_preserves_one_live_record() {
    let rec = Recorder::new(Database::open_in_memory().unwrap()).await;
    rec.poll(json!([movie("old", 12)])).await;
    let (fingerprint, _) = rec.history();
    assert_eq!(
        rec.poll(json!([{"Id":"old"}, movie("rotated", 14)])).await,
        1
    );
    assert_eq!(rec.history(), (fingerprint.clone(), 14));
    assert_eq!(
        rec.engine.active_streams()[0].jellyfin_session_id,
        "rotated"
    );
    let states = rec.db.load_live_session_checkpoints().unwrap();
    assert_eq!(states.len(), 1);
    let state: Value = serde_json::from_str(&states[0]).unwrap();
    assert_eq!(state["jellyfin_session_id"], "rotated");
    assert_eq!(state["fingerprint"], fingerprint);
    // Two simultaneously visible clients must remain distinct.
    assert_eq!(
        rec.poll(json!([movie("second", 12), movie("rotated", 16)]))
            .await,
        2
    );
    assert_eq!(rec.db.health().unwrap().total_sessions, 2);
}

#[tokio::test]
async fn reconnect_after_empty_poll_and_short_restart_preserve_progress() {
    let mut rec = Recorder::new(Database::open_in_memory().unwrap()).await;
    rec.poll(json!([movie("first", 10)])).await;
    let (fingerprint, _) = rec.history();
    rec.engine = TelemetryEngine::new(rec.db.clone());
    rec.poll(json!([movie("first", 16)])).await;
    assert_eq!(rec.history(), (fingerprint.clone(), 16));
    assert_eq!(rec.poll(json!([])).await, 0);
    assert!(rec.db.load_live_session_checkpoints().unwrap().is_empty());
    rec.poll(json!([movie("second", 18)])).await;
    assert_eq!(rec.history(), (fingerprint, 18));
}

#[tokio::test]
async fn failed_checkpoint_rolls_back_history_and_preserves_prior_session_id() {
    let rec = Recorder::new(Database::open_in_memory().unwrap()).await;
    rec.poll(json!([movie("first", 10)])).await;
    let before = rec.history();
    let checkpoints = rec.db.load_live_session_checkpoints().unwrap();
    rec.db
        .with_conn(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER reject_checkpoint BEFORE INSERT ON live_sessions
             BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    rec.response
        .send_replace((StatusCode::OK, json!([movie("second", 15)])));
    assert!(rec.engine.poll_server_sessions(&rec.server).await.is_err());
    assert_eq!(rec.history(), before);
    assert_eq!(rec.db.load_live_session_checkpoints().unwrap(), checkpoints);
}

#[tokio::test]
async fn mixed_schema_and_malformed_entries_are_isolated() {
    let rec = Recorder::new(Database::open_in_memory().unwrap()).await;
    let body = json!({"Items": [
        null, "bad", {"Id":"idle"}, {"id":"missing", "nowPlayingItem":{}},
        {"Id":"wrong-type","NowPlayingItem":42},
        movie("pascal", 11),
        {"id":"camel","userId":"user2","userName":"Bob",
         "playState":{"positionTicks": 165000000.0, "isPaused":"false","playMethod":"Transcode"},
         "nowPlayingItem":{"id":"b","name":"Second Film","type":"Movie",
                           "runTimeTicks":"36000000000.0","width":"1920"}}
    ]});
    assert_eq!(rec.poll(body).await, 2);
    assert_eq!(rec.db.health().unwrap().total_sessions, 2);
    let streams = rec.engine.active_streams();
    let camel = streams.iter().find(|s| s.username == "Bob").unwrap();
    assert_eq!((camel.position_secs, camel.runtime_secs), (16, 3600));
    assert_eq!(camel.play_method, PlayMethod::Transcode);
    assert!(
        streams
            .iter()
            .any(|s| s.username == "Alice" && s.position_secs == 11)
    );
    assert!(rec.db.list_servers().unwrap()[0].last_error.is_none());
}

#[tokio::test]
async fn failed_polls_preserve_last_success_until_sessions_recover() {
    let rec = Recorder::new(Database::open_in_memory().unwrap()).await;
    rec.poll(json!([movie("live", 13)])).await;
    let last_success = rec.db.list_servers().unwrap()[0].last_sync_at.unwrap();
    rec.response
        .send_replace((StatusCode::UNAUTHORIZED, json!({})));
    for n in 1..=2 {
        assert!(rec.engine.poll_server_sessions(&rec.server).await.is_err());
        // A successful metadata sync must not mask a playback failure.
        rec.engine.sync_server_metadata(&rec.server).await.unwrap();
        let server = &rec.db.list_servers().unwrap()[0];
        assert_eq!(server.consecutive_failures, n);
        assert_eq!(server.last_sync_at, Some(last_success));
        assert!(server.last_error.as_deref().unwrap().contains("401"));
        assert!(server.last_error_at.is_some());
        assert_eq!(rec.engine.active_streams().len(), 1);
    }
    let page = get_text(&rec.app(), "/import").await;
    assert!(page.contains("Recording error") && page.contains("Check server connections"));
    assert!(page.contains("2 consecutive failed polls") && page.contains("401 Unauthorized"));
    let health = get_health(&rec.app()).await;
    assert_eq!(health["recording"]["errored_servers"], 1);
    assert_eq!(health["recording"]["healthy_servers"], 0);
    assert!(!health.to_string().contains("mock-token"));
    rec.poll(json!([movie("live", 18)])).await;
    let server = &rec.db.list_servers().unwrap()[0];
    assert_eq!(server.consecutive_failures, 0);
    assert!(server.last_error.is_none() && server.last_error_at.is_none());
    assert!(server.last_sync_at.unwrap() >= last_success);
    assert_eq!(rec.db.health().unwrap().total_sessions, 1);
}

async fn get_text(app: &Router, uri: &str) -> String {
    let response = app
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn get_health(app: &Router) -> Value {
    serde_json::from_str(&get_text(app, "/api/v1/health").await).unwrap()
}

async fn submit(app: &Router, uri: &str, data: &str) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::post(uri)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(data.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "{uri}");
    response.headers()["location"].to_str().unwrap().to_owned()
}

#[tokio::test]
async fn setup_provisions_and_admin_login_reuses_verified_key_or_falls_back() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    for supported in [true, false] {
        let creations = Arc::new(AtomicUsize::new(0));
        let mut router = Router::new()
            .route(
                "/Users/AuthenticateByName",
                post(|Json(body): Json<Value>| async move {
                    Json(json!({
                        "user": {"id":"account","name":body["Username"],
                                 "policy":{"isAdministrator":body["Username"] == "admin"}},
                        "accessToken":"session-token","serverId":"mock"
                    }))
                }),
            )
            .route(
                "/System/Info",
                get(|headers: HeaderMap| async move {
                    if headers["x-emby-token"] == "permanent" {
                        StatusCode::OK
                    } else {
                        StatusCode::UNAUTHORIZED
                    }
                }),
            );
        if supported {
            let gets = creations.clone();
            let posts = creations.clone();
            router = router.route(
                "/Auth/Keys",
                get(move || {
                    let exists = gets.load(Ordering::SeqCst) != 0;
                    async move {
                        if exists {
                            Json(
                                json!({"Items":[{"AppName":"Octistat","AccessToken":"permanent"}]}),
                            )
                        } else {
                            Json(json!({"Items":[]}))
                        }
                    }
                })
                .post(
                    move |headers: HeaderMap, uri: axum::http::Uri| async move {
                        if headers["x-emby-token"] != "session-token"
                            || !uri.query().unwrap_or_default().contains("app=Octistat")
                        {
                            return StatusCode::BAD_REQUEST;
                        }
                        posts.fetch_add(1, Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    },
                ),
            );
        }
        let url = serve_mock(router).await;
        let db = Database::open_in_memory().unwrap();
        let app = build_router(AppState::new(
            db.clone(),
            TelemetryEngine::new(db.clone()),
            true,
        ));
        let setup = format!("server_url={url}&username=admin&password=pw&api_key=%20");
        assert!(
            submit(&app, "/setup/media-server", &setup)
                .await
                .starts_with("/import")
        );
        let expected = if supported {
            "permanent"
        } else {
            "session-token"
        };
        let mut server = db.list_servers().unwrap().remove(0);
        assert_eq!(server.api_key, expected);
        assert_eq!(server.poll_interval_secs, 5);
        server.api_key = "expired".into();
        db.upsert_server(&server).unwrap();
        db.record_server_poll_error(&server.id, "401").unwrap();
        db.set_allow_viewer_login(true).unwrap();
        submit(&app, "/login", "username=viewer&password=pw").await;
        assert_eq!(db.list_servers().unwrap()[0].api_key, "expired");
        assert_eq!(
            submit(&app, "/login", "username=admin&password=pw").await,
            "/"
        );
        let healed = &db.list_servers().unwrap()[0];
        assert_eq!(healed.api_key, expected);
        assert!(healed.last_error.is_none() && healed.last_error_at.is_none());
        assert_eq!(healed.consecutive_failures, 0);
        assert_eq!(creations.load(Ordering::SeqCst), usize::from(supported));
    }
}

#[tokio::test]
async fn admin_login_replaces_saved_token_only_when_rejected() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    // Like Jellyfin, each sign-in revokes the token previously issued to this device.
    let logins = Arc::new(AtomicUsize::new(0));
    let issued = logins.clone();
    let current = logins.clone();
    let router = Router::new()
        .route(
            "/Users/AuthenticateByName",
            post(move || {
                let n = issued.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    Json(json!({
                        "User": {"Id":"account","Name":"admin","Policy":{"IsAdministrator":true}},
                        "AccessToken":format!("session-{n}"),"ServerId":"mock"
                    }))
                }
            }),
        )
        .route(
            "/Sessions",
            get(move |headers: HeaderMap| {
                let valid = format!("session-{}", current.load(Ordering::SeqCst));
                async move {
                    match headers["x-emby-token"].to_str().unwrap() {
                        "permanent" => StatusCode::OK,
                        "unavailable" => StatusCode::SERVICE_UNAVAILABLE,
                        token if token == valid => StatusCode::OK,
                        _ => StatusCode::UNAUTHORIZED,
                    }
                }
            }),
        );
    let url = serve_mock(router).await;
    let db = Database::open_in_memory().unwrap();
    let app = build_router(AppState::new(
        db.clone(),
        TelemetryEngine::new(db.clone()),
        true,
    ));
    let setup = format!("server_url={url}&username=admin&password=pw&api_key=");
    submit(&app, "/setup/media-server", &setup).await;
    let mut server = db.list_servers().unwrap().remove(0);
    assert_eq!(server.api_key, "session-1");
    assert!(server.last_error.is_none());

    // No poll has failed, but this sign-in revokes the saved token.
    submit(&app, "/login", "username=admin&password=pw").await;
    assert_eq!(db.list_servers().unwrap()[0].api_key, "session-2");

    // Working keys and inconclusive responses leave the saved credential alone.
    for key in ["permanent", "unavailable"] {
        server.api_key = key.into();
        db.upsert_server(&server).unwrap();
        submit(&app, "/login", "username=admin&password=pw").await;
        assert_eq!(db.list_servers().unwrap()[0].api_key, key);
    }
}

#[tokio::test]
async fn resaving_url_polls_in_place_and_pause_and_delete_finalize_sessions() {
    let rec = Recorder::new(Database::open_in_memory().unwrap()).await;
    let app = rec.app();
    rec.response
        .send_replace((StatusCode::OK, json!([movie("a", 15)])));
    let form = format!(
        "name=Renamed&url=%20{}///&kind=auto&api_key=new&enabled=1&poll_interval_secs=1",
        rec.server.url
    );
    let result = submit(&app, "/api/v1/servers/upsert", &form).await;
    assert!(result.contains("Connected") && result.contains("Jellyfin"));
    let servers = rec.db.list_servers().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].id, rec.server.id);
    assert_eq!(servers[0].api_key, "new");
    assert_eq!(servers[0].poll_interval_secs, 2);
    assert_eq!(rec.engine.active_streams().len(), 1);
    let id = format!("server_id={}", rec.server.id);
    submit(&app, "/api/v1/servers/toggle", &id).await;
    assert!(rec.engine.active_streams().is_empty());
    assert!(rec.db.load_live_session_checkpoints().unwrap().is_empty());
    assert!(get_text(&app, "/").await.contains("Recording inactive"));
    assert_eq!(get_health(&app).await["recording"]["enabled_servers"], 0);
    // A delayed response to a pre-pause request cannot resurrect the stream.
    assert!(rec.engine.poll_server_sessions(&servers[0]).await.is_err());
    assert!(rec.engine.active_streams().is_empty());

    rec.response
        .send_replace((StatusCode::OK, json!([movie("b", 15)])));
    submit(&app, "/api/v1/servers/toggle", &id).await;
    rec.engine.poll_server_sessions(&servers[0]).await.unwrap();
    submit(&app, "/api/v1/servers/delete", &id).await;
    assert!(rec.engine.active_streams().is_empty());
    assert!(rec.db.load_live_session_checkpoints().unwrap().is_empty());
    assert!(rec.db.list_servers().unwrap().is_empty());
    assert_eq!(rec.db.health().unwrap().total_sessions, 2);
}

#[tokio::test]
async fn supervisor_reports_health_and_shutdown_closes_event_streams() {
    use tokio::time::{Duration, timeout};
    let rec = Recorder::new(Database::open_in_memory().unwrap()).await;
    let app = rec.app();
    let initial = get_health(&app).await;
    assert_eq!(initial["status"], "ok");
    assert_eq!(initial["setup_required"], false);
    assert!(initial["database"].is_object());
    assert_eq!(initial["recording"]["active"], false);
    assert!(initial["recording"]["heartbeat_age_secs"].is_null());

    // An unresponsive second server must not hold up a config change or shutdown.
    let slow_url =
        serve_mock(Router::new().route("/Sessions", get(std::future::pending::<StatusCode>))).await;
    let slow = MediaServer::new(
        "Slow".into(),
        &slow_url,
        "mock".into(),
        ServerKind::Jellyfin,
    );
    rec.db.upsert_server(&slow).unwrap();
    let mut updates = rec.engine.subscribe_events();
    let task = rec.engine.clone().spawn_background_loop();
    let limit = Duration::from_secs(3);
    timeout(limit, updates.recv()).await.unwrap().unwrap();
    rec.response
        .send_replace((StatusCode::OK, json!([movie("a", 12)])));
    rec.engine.notify_servers_changed();
    timeout(limit, updates.recv()).await.unwrap().unwrap();

    let health = get_health(&app).await;
    let status = &health["recording"];
    assert_eq!(status["active"], true);
    assert_eq!(status["loop_alive"], true);
    assert!(status["heartbeat_age_secs"].as_i64().unwrap() <= 3);
    assert_eq!(status["enabled_servers"], 2);
    assert_eq!(status["healthy_servers"], 1);
    assert_eq!(status["errored_servers"], 0);
    assert_eq!(status["active_streams"], 1);
    let events = app
        .clone()
        .oneshot(Request::get("/api/v1/events").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(events.status(), StatusCode::OK);
    rec.engine.request_shutdown();
    timeout(limit, task).await.unwrap().unwrap();
    timeout(limit, to_bytes(events.into_body(), 4096))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(get_health(&app).await["recording"]["loop_alive"], false);
}

#[tokio::test]
async fn public_health_hides_details_until_authenticated() {
    let db = Database::open_in_memory().unwrap();
    let session = db.create_initial_admin("admin", "StrongPass123!").unwrap();
    let app = build_router(AppState::new(db.clone(), TelemetryEngine::new(db), true));

    let public = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(public.status(), StatusCode::OK);
    assert_eq!(public.headers().get("x-frame-options").unwrap(), "DENY");
    let public_json: Value =
        serde_json::from_slice(&to_bytes(public.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(public_json["status"], "ok");
    assert!(public_json.get("database").is_none());

    let authed = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .header("cookie", format!("octistat_session={session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let authed_json: Value =
        serde_json::from_slice(&to_bytes(authed.into_body(), 65536).await.unwrap()).unwrap();
    assert!(authed_json["database"].is_object());
}

#[tokio::test]
async fn setup_requires_token_and_rejects_metadata_urls() {
    let db = Database::open_in_memory().unwrap();
    let mut state = AppState::new(db.clone(), TelemetryEngine::new(db.clone()), true);
    state.setup_token = Some("ocssetup_testtoken".into());
    let app = build_router(state);

    let locked = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/setup")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let locked_html =
        String::from_utf8(to_bytes(locked.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert!(locked_html.contains("setup token"));
    assert!(!locked_html.contains("Connect server"));

    let denied = app
        .clone()
        .oneshot(
            Request::post("/setup")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(
                    "username=admin&password=StrongPass123!&confirm_password=StrongPass123!",
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::SEE_OTHER);
    assert!(!db.has_admin_account().unwrap());

    let metadata = app
        .clone()
        .oneshot(
            Request::post("/setup/media-server")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(
                    "setup_token=ocssetup_testtoken&server_url=http://169.254.169.254/&username=admin&password=pw",
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(metadata.status(), StatusCode::SEE_OTHER);
    assert!(
        metadata.headers()["location"]
            .to_str()
            .unwrap()
            .contains("not%20allowed")
    );

    let accepted = app
        .oneshot(
            Request::builder()
                .uri("/setup?token=ocssetup_testtoken")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let accepted_html = String::from_utf8(
        to_bytes(accepted.into_body(), 65536)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(accepted_html.contains("Connect server"));
}

#[tokio::test]
async fn login_locks_out_after_repeated_failures() {
    let db = Database::open_in_memory().unwrap();
    db.create_initial_admin("admin", "StrongPass123!").unwrap();
    let app = build_router(AppState::new(db.clone(), TelemetryEngine::new(db), true));

    for _ in 0..5 {
        let response = app
            .clone()
            .oneshot(
                Request::post("/login")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from("username=admin&password=wrong-password"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    }

    let locked = app
        .clone()
        .oneshot(
            Request::post("/login")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("username=admin&password=StrongPass123!"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);

    let login_page = app
        .oneshot(
            Request::builder()
                .uri("/login")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        login_page
            .headers()
            .get("content-security-policy")
            .is_some()
    );
}

fn history_session(id: &str, started: chrono::DateTime<chrono::Utc>) -> NewPlaybackSession {
    NewPlaybackSession {
        fingerprint: id.to_string(),
        server_id: "archive".into(),
        user_id: "usr_archive".into(),
        username: "Archive".into(),
        item_id: format!("item_{id}"),
        library_id: None,
        media_type: MediaType::Movie,
        item_name: format!("Title {id}"),
        series_name: None,
        season_name: None,
        season_number: None,
        episode_number: None,
        started_at: started,
        ended_at: started + chrono::Duration::hours(2),
        duration_secs: 7200,
        paused_secs: 0,
        runtime_secs: Some(7200),
        percent_complete: 100.0,
        completed: true,
        play_method: PlayMethod::DirectPlay,
        client_name: "Infuse".into(),
        device_name: "Apple TV".into(),
        platform: None,
        ip_address: None,
        video_codec: None,
        audio_codec: None,
        target_video_codec: None,
        target_audio_codec: None,
        resolution: None,
        container: None,
        bitrate_kbps: None,
        source: "jellystat".into(),
        is_demo: false,
    }
}

#[test]
fn all_time_charts_cover_imported_years() {
    let db = Database::open_in_memory().unwrap();
    let old = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2020, 8, 22, 5, 51, 40).unwrap();
    let recent = chrono::Utc::now() - chrono::Duration::days(2);
    db.insert_playback_session(&history_session("old", old))
        .unwrap();
    db.insert_playback_session(&history_session("recent", recent))
        .unwrap();

    let all = db.overview_analytics(TimeRange::All).unwrap();
    assert_eq!(all.total_plays, 2);
    assert!(all.activity_by_month);
    assert_eq!(
        all.daily_stacks.first().unwrap().date.to_string(),
        "2020-08-01"
    );
    assert!(all.daily_stacks.iter().any(
        |bucket| bucket.play_count > 0 && bucket.date.format("%Y-%m").to_string() == "2020-08"
    ));

    let year = db.overview_analytics(TimeRange::Days365).unwrap();
    assert!(!year.activity_by_month);
    assert_eq!(year.daily_stacks.len(), 365);
}

#[tokio::test]
async fn live_partial_and_overview_genre_pies_render() {
    let db = Database::open_in_memory().unwrap();
    let engine = TelemetryEngine::new(db.clone());
    seed_demo_data(&db, Some(&engine)).unwrap();
    let app = build_router(AppState::new(db, engine, false));

    let overview = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/?range=all")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(overview.status(), StatusCode::OK);
    let overview_html = String::from_utf8(
        to_bytes(overview.into_body(), 20 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(overview_html.contains("Genre mix by viewer"));
    assert!(overview_html.contains("donut-svg"));

    let live = app
        .oneshot(
            Request::builder()
                .uri("/partials/live")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(live.status(), StatusCode::OK);
    let live_html = String::from_utf8(
        to_bytes(live.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(live_html.contains("data-widget=\"live\""));
    assert!(live_html.contains("Now playing"));
}

fn plex_episode(offset_ms: i64, state: &str) -> Value {
    json!({"MediaContainer": {"size": 1, "Metadata": [{
        "type": "episode", "ratingKey": "501", "sessionKey": "12",
        "grandparentRatingKey": "500", "librarySectionID": "2",
        "grandparentTitle": "Some Show", "parentTitle": "Season 1", "title": "Pilot",
        "parentIndex": 1, "index": 3, "year": 2024,
        "duration": 3_600_000, "viewOffset": offset_ms,
        "Media": [{"bitrate": 4200, "container": "mkv", "selected": true, "Part": [{
            "decision": "transcode", "Stream": [
                {"streamType": 1, "codec": "h264", "width": 1920, "height": 1080, "decision": "transcode"},
                {"streamType": 2, "codec": "aac", "selected": true, "decision": "copy"}
            ]
        }]}],
        "User": {"id": "1", "title": "Alice"},
        "Player": {"address": "192.168.1.9", "product": "Plex for Roku", "title": "Den", "state": state},
        "Session": {"id": "plexsession", "bandwidth": 5000, "location": "lan"},
        "TranscodeSession": {
            "videoDecision": "transcode", "audioDecision": "copy", "speed": 2.5,
            "sourceVideoCodec": "hevc", "videoCodec": "h264",
            "sourceAudioCodec": "aac", "audioCodec": "aac"
        }
    }]}})
}

#[tokio::test]
async fn plex_auto_detection_records_live_streams_end_to_end() {
    let (sessions, rx) = tokio::sync::watch::channel(plex_episode(12_000, "playing"));
    // Every request that reaches the mock: path with query, and whether it carried the token.
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, bool)>::new()));
    let log = seen.clone();
    let url = serve_mock(Router::new().fallback(move |req: Request| {
        let uri = req.uri().to_string();
        let authed = req
            .headers()
            .get("x-plex-token")
            .is_some_and(|v| v == "plex-token");
        log.lock().unwrap().push((uri, authed));
        let path = req.uri().path().to_owned();
        let posted = req.method() == "POST";
        let live = rx.borrow().clone();
        async move {
            let body = match path.as_str() {
                "/identity" => json!({"machineIdentifier": "machine", "version": "1.41"}),
                _ if !authed => return (StatusCode::UNAUTHORIZED, Json(Value::Null)),
                "/status/sessions" => return (StatusCode::OK, Json(live)),
                "/status/sessions/terminate" if posted => json!({}),
                "/accounts" => json!({"Account": [
                    {"id": 0, "name": ""}, {"id": 1, "name": "Alice"}, {"id": 77, "name": "Bob"}
                ]}),
                "/library/sections" => json!({"Directory": [
                    {"key": "2", "type": "show", "title": "TV"}
                ]}),
                "/library/sections/2/all" => json!({"size": 0, "totalSize": 42}),
                "/library/metadata/501" => json!({"Metadata": [
                    {"ratingKey": "501", "grandparentRatingKey": "500"}
                ]}),
                "/library/metadata/500" => json!({"Metadata": [
                    {"ratingKey": "500", "Genre": [{"tag": "Drama"}]}
                ]}),
                _ => return (StatusCode::NOT_FOUND, Json(Value::Null)),
            };
            (StatusCode::OK, Json(json!({"MediaContainer": body})))
        }
    }))
    .await;

    let db = Database::open_in_memory().unwrap();
    let server = MediaServer::new("Plex".into(), &url, "plex-token".into(), ServerKind::Auto);
    db.upsert_server(&server).unwrap();
    let engine = TelemetryEngine::new(db.clone());

    // The first poll runs before any metadata sync and must identify Plex by itself.
    assert_eq!(engine.poll_server_sessions(&server).await.unwrap(), 1);
    let server = db.list_servers().unwrap().remove(0);
    assert!(server.is_plex());
    assert!(server.last_error.is_none());

    let stream = engine.active_streams().remove(0);
    assert_eq!(stream.server_kind, "Plex");
    assert_eq!(stream.username, "Alice");
    assert_eq!(stream.series_name.as_deref(), Some("Some Show"));
    assert_eq!(stream.episode_label.as_deref(), Some("S01E03"));
    assert_eq!((stream.position_secs, stream.runtime_secs), (12, 3600));
    assert_eq!(stream.play_method, PlayMethod::Transcode);
    assert_eq!(stream.video_pipeline, "HEVC → H264");
    assert_eq!(stream.audio_pipeline, "AAC (Direct)");
    assert_eq!(stream.bitrate_mbps, 4.2);
    assert_eq!(stream.transcode_speed, Some(2.5));
    assert_eq!(stream.ip_address.as_deref(), Some("192.168.1.9"));

    assert_eq!(engine.sync_server_metadata(&server).await.unwrap(), (2, 1));
    let users = db.list_all_users().unwrap();
    assert_eq!(users.len(), 2, "live and synced accounts share one ID");
    assert!(users.iter().any(|u| u.username == "Alice" && u.is_admin));
    db.with_conn(|conn| {
        let genres: String = conn.query_row("SELECT genres FROM item_genres", [], |r| r.get(0))?;
        assert_eq!(genres, r#"["Drama"]"#);
        let count: i64 = conn.query_row("SELECT item_count FROM libraries", [], |r| r.get(0))?;
        assert_eq!(count, 42);
        Ok(())
    })
    .unwrap();

    let app = build_router(AppState::new(db.clone(), engine.clone(), false));
    let live = get_text(&app, "/partials/live").await;
    assert!(live.contains("/api/v1/streams/stop"));
    assert!(!live.contains("/api/v1/streams/message"));

    sessions.send_replace(plex_episode(14_000, "paused"));
    engine.poll_server_sessions(&server).await.unwrap();
    assert!(engine.active_streams()[0].is_paused);

    sessions.send_replace(json!({"MediaContainer": {"size": 0}}));
    let form = format!("server_id={}&session_id=plexsession", server.id);
    let stopped = submit(&app, "/api/v1/streams/stop", &form).await;
    assert!(stopped.contains("Sent%20stream%20stop"), "{stopped}");
    assert!(engine.active_streams().is_empty());
    db.with_conn(|conn| {
        let row: (String, i64) =
            conn.query_row("SELECT source, COUNT(*) FROM playback_sessions", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        assert_eq!(row, ("live_plex".to_owned(), 1));
        Ok(())
    })
    .unwrap();
    assert!(
        get_text(&app, "/history?source=live_plex")
            .await
            .contains("Pilot")
    );

    // Plex cannot verify sign-ins: no passwords are sent and local setup stays available.
    assert!(!db.has_admin_account().unwrap());
    db.create_initial_admin("admin", "StrongPass123!").unwrap();
    let app = build_router(AppState::new(db.clone(), engine, true));
    let location = submit(&app, "/login", "username=admin&password=StrongPass123!").await;
    assert_eq!(location, "/");
    let empty = Database::open_in_memory().unwrap();
    let app = build_router(AppState::new(
        empty.clone(),
        TelemetryEngine::new(empty),
        true,
    ));
    let form = format!("server_url={url}&username=alice&password=secret");
    let location = submit(&app, "/setup/media-server", &form).await;
    assert!(location.contains("local%20administrator"), "{location}");

    let seen = seen.lock().unwrap();
    assert!(!seen.iter().any(|(uri, _)| uri.contains("Authenticate")));
    assert!(!seen.iter().any(|(uri, _)| uri.contains("plex-token")));
    assert!(
        seen.iter()
            .any(|(uri, ok)| *ok && uri.contains("terminate?sessionId=plexsession&"))
    );
}

#[tokio::test]
async fn history_day_and_month_links_use_utc_bounds() {
    let db = Database::open_in_memory().unwrap();
    let at = |y, m, d, h, min| {
        chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, y, m, d, h, min, 0).unwrap()
    };
    for (key, started) in [
        ("before", at(2020, 11, 30, 23, 59)),
        ("first", at(2020, 12, 1, 0, 0)),
        ("last", at(2020, 12, 31, 23, 59)),
        ("after", at(2021, 1, 1, 0, 0)),
        ("recent", chrono::Utc::now() - chrono::Duration::days(1)),
    ] {
        db.insert_playback_session(&history_session(key, started))
            .unwrap();
    }
    let engine = TelemetryEngine::new(db.clone());
    let app = build_router(AppState::new(db, engine, false));

    for (query, expected) in [
        ("date=2020-12-01", 1),
        ("date=2020-12-31", 1),
        ("date=2020-12-02", 0),
        ("month=2020-12", 2),
        // A day wins over a month, and either one replaces the rolling range.
        ("month=2020-12&date=2021-01-01", 1),
        ("range=7d&date=2020-12-01", 1),
        ("range=7d&month=2020-12", 2),
        // An empty or malformed value means no period filter.
        ("date=", 5),
        ("date=nonsense&month=2020-13", 5),
    ] {
        let page = get_text(&app, &format!("/history?{query}")).await;
        assert!(
            page.contains(&format!("{expected} matching sessions")),
            "unexpected count for {query}"
        );
    }

    let paged = get_text(&app, "/history?month=2020-12&limit=10").await;
    assert!(paged.contains(r#"name="month" value="2020-12""#));

    let overview = get_text(&app, "/?range=all").await;
    assert!(overview.contains("month=2020-12"));
    assert!(overview.contains(r#"class="brand-home" href="/""#));
    assert!(!overview.contains("Imports &amp; servers"));
    assert!(
        get_text(&app, "/?range=30d")
            .await
            .contains("/history?range=all&amp;date=")
    );
}

/// Local midnight on 2022-03-01 for a UTC-7 server, matching how Plex stores daily totals.
const PLEX_DAY: i64 = 1_646_118_000;

fn plex_library(views: &[(i64, i64, &str, i64)], days: &[(i64, i64, i64, i64)]) -> Vec<u8> {
    let file = tempfile::NamedTempFile::new().unwrap();
    let conn = Connection::open(file.path()).unwrap();
    conn.execute_batch(
        "CREATE TABLE accounts (id INTEGER, name TEXT);
         CREATE TABLE devices (id INTEGER, name TEXT, platform TEXT);
         CREATE TABLE metadata_items (id INTEGER, guid TEXT, metadata_type INTEGER, duration INTEGER, library_section_id INTEGER);
         CREATE TABLE metadata_item_views (id INTEGER, account_id INTEGER, guid TEXT, metadata_type INTEGER,
             grandparent_title TEXT, parent_index INTEGER, \"index\" INTEGER, title TEXT, viewed_at INTEGER, device_id INTEGER);
         CREATE TABLE statistics_media (account_id INTEGER, device_id INTEGER, timespan INTEGER, at INTEGER,
             metadata_type INTEGER, count INTEGER, duration INTEGER);
         INSERT INTO accounts VALUES (1, 'Owner'), (42, 'Viewer');
         INSERT INTO devices VALUES (7, 'Living Room', 'Roku');
         INSERT INTO metadata_items VALUES (100, 'movie-a', 1, 6000000, 1), (101, 'movie-b', 1, 6000000, 1), (102, 'movie-c', 1, 6000000, 1);",
    )
    .unwrap();
    for (n, (account, _, guid, at)) in views.iter().enumerate() {
        conn.execute(
            "INSERT INTO metadata_item_views VALUES (?1, ?2, ?3, 1, '', -1, -1, ?3, ?4, 7)",
            rusqlite::params![n as i64 + 1, account, guid, at],
        )
        .unwrap();
    }
    for (account, day, count, secs) in days {
        conn.execute(
            "INSERT INTO statistics_media VALUES (?1, 7, 3, ?2, 1, ?3, ?4)",
            rusqlite::params![account, day, count, secs],
        )
        .unwrap();
    }
    drop(conn);
    std::fs::read(file.path()).unwrap()
}

fn plex_sessions(db: &Database) -> Vec<octistat::models::PlaybackSession> {
    let filter = octistat::db::queries::HistoryFilter {
        source: Some("plex_history".into()),
        limit: 100,
        ..Default::default()
    };
    db.query_history(&filter).unwrap().0
}

#[test]
fn plex_library_rebuilds_plays_within_daily_totals() {
    let (h, day) = (3_600, 86_400);
    let bytes = plex_library(
        &[
            // Two films finished on a day with only 100 of their 200 minutes watched.
            (42, 0, "movie-a", PLEX_DAY + 12 * h),
            (42, 0, "movie-b", PLEX_DAY + 20 * h),
            // Finished half an hour after midnight, so Plex counted most of it the day before.
            (42, 0, "movie-c", PLEX_DAY + 3 * day + h / 2),
            // No watch time that day.
            (42, 0, "movie-a", PLEX_DAY + 6 * day),
            // Marked as watched together.
            (42, 0, "movie-a", PLEX_DAY + 9 * day + h),
            (42, 0, "movie-b", PLEX_DAY + 9 * day + h + 5),
            (42, 0, "movie-c", PLEX_DAY + 9 * day + h + 9),
            (1, 0, "movie-a", PLEX_DAY + 15 * h),
        ],
        &[
            (42, PLEX_DAY, 2, 6_000),
            (42, PLEX_DAY + 2 * day, 1, 4_200),
            (42, PLEX_DAY + 3 * day, 1, 1_800),
            (42, PLEX_DAY + 9 * day, 3, 9_000),
            (1, PLEX_DAY, 1, 6_000),
        ],
    );
    let db = Database::open_in_memory().unwrap();
    let options = ImportOptions::default();
    let report = import_bytes(&db, "com.plexapp.plugins.library.db", &bytes, &options).unwrap();
    assert!(report.detected_format.contains("Plex Library"));
    assert_eq!(report.sessions_imported, 4, "{:?}", report.warnings);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with("Skipped 3") && w.contains("bulk"))
    );

    let sessions = plex_sessions(&db);
    let mut viewer: Vec<_> = sessions
        .iter()
        .filter(|s| s.user_id == "tautulli:42")
        .map(|s| (s.ended_at.timestamp(), s.duration_secs))
        .collect();
    viewer.sort_unstable();
    assert_eq!(
        viewer,
        [
            (PLEX_DAY + 12 * h, 3_000),
            (PLEX_DAY + 20 * h, 3_000),
            (PLEX_DAY + 3 * day + h / 2, 6_000),
        ]
    );
    assert!(sessions.iter().all(|s| s.device_name == "Living Room"
        && s.client_name.contains("estimated")
        && s.source_badge() == "Plex history (estimated)"));

    let again = import_bytes(&db, "library.db", &bytes, &options).unwrap();
    assert_eq!(again.sessions_imported, 0);
    assert_eq!(plex_sessions(&db).len(), 4);
}

#[test]
fn plex_library_only_fills_long_gaps_and_keeps_recorded_history() {
    let (h, day) = (3_600, 86_400);
    let at = |n: i64| PLEX_DAY + n * day + 12 * h;
    let bytes = plex_library(
        &[
            (1, 0, "movie-a", at(3)),
            (1, 0, "movie-b", at(40)),
            (1, 0, "movie-c", at(80)),
            (1, 0, "movie-a", at(100)),
        ],
        &[3, 40, 80, 100].map(|n| (1, PLEX_DAY + n * day, 1, 6_000)),
    );
    let db = Database::open_in_memory().unwrap();
    // The owner is account 1 in Plex but keeps the plex.tv id that Tautulli recorded.
    let tautulli: Vec<Value> = [0, 10, 75, 90]
        .iter()
        .enumerate()
        .map(|(id, n)| {
            json!({"id": id, "user_id": 555, "user": "owner", "media_type": "movie",
                "title": format!("Recorded {id}"), "rating_key": if id == 0 { "100".into() } else { format!("9{id}") },
                "started": at(*n) - 3_000, "stopped": at(*n), "paused_counter": 0, "duration": 5_400_000})
        })
        .collect();
    let options = ImportOptions::default();
    import_bytes(
        &db,
        "t.json",
        json!(tautulli).to_string().as_bytes(),
        &options,
    )
    .unwrap();

    let report = import_bytes(&db, "library.db", &bytes, &options).unwrap();
    // Day 3 and day 80 sit between nearby recordings, and day 100 follows one too closely.
    let ended: Vec<_> = plex_sessions(&db)
        .iter()
        .map(|s| (s.user_id.clone(), s.ended_at.timestamp()))
        .collect();
    assert_eq!(ended, [("tautulli:555".to_string(), at(40))]);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with("Skipped 3") && w.contains("recorded"))
    );

    let title: String = db
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT title FROM media_items WHERE item_id = 'plex:100'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(title, "Recorded 0");
}

#[tokio::test]
async fn popular_titles_rank_by_viewers_and_proxy_jellyfin_posters() {
    const MOVIE: &str = "0123456789abcdef0123456789abcdef";
    const EPISODE: &str = "11111111111111111111111111111111";
    const SERIES: &str = "22222222222222222222222222222222";
    const SEARCHED: &str = "33333333333333333333333333333333";
    const SVG: &str = "44444444444444444444444444444444";
    type Params = axum::extract::Query<std::collections::HashMap<String, String>>;
    let url =
        serve_mock(
            Router::new()
                .route(
                    "/Items",
                    get(|query: Params| async move {
                        let items = match (query.get("Ids"), query.get("SearchTerm")) {
                            (Some(ids), _) if ids == MOVIE => json!([{"Id": MOVIE}]),
                            (Some(ids), _) if ids == EPISODE => {
                                json!([{"Id": EPISODE, "SeriesId": SERIES}])
                            }
                            (_, Some(term)) if term == "From Plex" => json!([
                                {"Id": MOVIE, "Name": "From Plex 2"},
                                {"Id": SEARCHED, "Name": "from plex"}
                            ]),
                            (_, Some(term)) if term == "Vector" => {
                                json!([{"Id": SVG, "Name": "Vector"}])
                            }
                            _ => json!([]),
                        };
                        Json(json!({ "Items": items }))
                    }),
                )
                .route(
                    "/Items/{id}/Images/Primary",
                    get(
                        |axum::extract::Path(id): axum::extract::Path<String>,
                         headers: HeaderMap| async move {
                            assert_eq!(headers["x-emby-token"], "secret-key");
                            let kind = if id == SVG {
                                "image/svg+xml"
                            } else {
                                "image/jpeg"
                            };
                            ([("content-type", kind)], id)
                        },
                    ),
                ),
        )
        .await;

    let db = Database::open_in_memory().unwrap();
    db.upsert_server(&MediaServer::new(
        "Main".into(),
        &url,
        "secret-key".into(),
        ServerKind::Jellyfin,
    ))
    .unwrap();
    let start = chrono::Utc::now() - chrono::Duration::hours(3);
    let add = |id: &str, user: &str, title: &str, item: &str, series: Option<&str>, secs| {
        let mut s = history_session(id, start);
        s.user_id = user.into();
        s.item_name = title.into();
        s.item_id = item.into();
        s.duration_secs = secs;
        if series.is_some() {
            s.media_type = MediaType::Episode;
            s.series_name = series.map(Into::into);
        }
        assert!(db.insert_playback_session(&s).unwrap());
    };
    add("a", "ann", "Long Solo", MOVIE, None, 9_000);
    add("b", "ann", "From Plex", "plex:7", None, 600);
    add("c", "bob", "From Plex", "plex:7", None, 600);
    add("d", "ann", "Vector", "plex:8", None, 60);
    add("e", "ann", "Pilot", EPISODE, Some("Tom & Co"), 60);

    let stats = db.overview_analytics(TimeRange::All).unwrap();
    assert_eq!(stats.top_movies[0].title, "Long Solo");
    let popular: Vec<_> = stats.popular_movies.iter().map(|t| &t.title).collect();
    assert_eq!(popular, ["From Plex", "Long Solo", "Vector"]);
    assert_eq!(stats.popular_series[0].title, "Tom & Co");

    let app = build_router(AppState::new(
        db.clone(),
        TelemetryEngine::new(db.clone()),
        false,
    ));
    let page = get_text(&app, "/?range=all").await;
    assert!(page.contains("/api/v1/poster?kind=series&amp;title=Tom%20%26%20Co"));
    assert!(!page.contains("secret-key"));

    // Direct ID, episode to series, and name search for history without a Jellyfin ID.
    for (query, expected) in [
        ("kind=movie&title=Long%20Solo", MOVIE),
        ("kind=series&title=Tom%20%26%20Co", SERIES),
        ("kind=movie&title=From%20Plex", SEARCHED),
    ] {
        assert_eq!(
            get_text(&app, &format!("/api/v1/poster?{query}")).await,
            expected
        );
    }
    for (query, expected) in [
        ("kind=movie&title=Vector", StatusCode::NOT_FOUND),
        ("kind=movie&title=Never%20Watched", StatusCode::NOT_FOUND),
        ("kind=other&title=Vector", StatusCode::BAD_REQUEST),
    ] {
        let (status, _, _) = get_as(&app, "", &format!("/api/v1/poster?{query}")).await;
        assert_eq!(status, expected, "{query}");
    }

    // Viewers get posters only for titles they watched themselves.
    let token = db
        .create_media_sso_session("bob", "bob", false, "jellyfin")
        .unwrap();
    let app = build_router(AppState::new(
        db.clone(),
        TelemetryEngine::new(db.clone()),
        true,
    ));
    let cookie = format!("octistat_session={token}");
    for (query, expected) in [
        ("kind=movie&title=From%20Plex", StatusCode::OK),
        ("kind=movie&title=Long%20Solo", StatusCode::NOT_FOUND),
    ] {
        let (status, _, _) = get_as(&app, &cookie, &format!("/api/v1/poster?{query}")).await;
        assert_eq!(status, expected, "{query}");
    }
}

/// Signs in and returns the redirect target with the session cookie.
async fn sign_in(app: &Router, username: &str) -> (String, String) {
    let response = app
        .clone()
        .oneshot(
            Request::post("/login")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(format!("username={username}&password=pw")))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default()
    };
    let cookie = header("set-cookie");
    (
        header("location"),
        cookie.split(';').next().unwrap().to_owned(),
    )
}

/// Returns status, redirect target and body.
async fn get_as(app: &Router, cookie: &str, uri: &str) -> (StatusCode, String, String) {
    let response = app
        .clone()
        .oneshot(
            Request::get(uri)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        location,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// A server where every name can sign in. The user ID is `{name}-id`.
async fn serve_accounts(admin: &'static str) -> String {
    serve_mock(
        Router::new()
            .route(
                "/Users/AuthenticateByName",
                post(move |Json(body): Json<Value>| async move {
                    let name = body["Username"].as_str().unwrap().to_owned();
                    Json(json!({
                        "User": {"Id": format!("{name}-id"), "Name": name,
                                 "Policy": {"IsAdministrator": name == admin}},
                        "AccessToken": "session-token", "ServerId": "mock"
                    }))
                }),
            )
            .route("/Sessions", get(|| async { Json(json!([])) })),
    )
    .await
}

async fn viewer_access_app() -> (Database, Router) {
    let db = Database::open_in_memory().unwrap();
    let url = serve_accounts("boss").await;
    db.upsert_server(&MediaServer::new(
        "Main".into(),
        &url,
        "key".into(),
        ServerKind::Jellyfin,
    ))
    .unwrap();
    for (name, title) in [("alice", "Alice Film"), ("bob", "Bob Secret")] {
        let mut s = history_session(name, chrono::Utc::now() - chrono::Duration::hours(3));
        s.user_id = format!("{name}-id");
        s.username = name.into();
        s.item_name = title.into();
        s.series_name = None;
        assert!(db.insert_playback_session(&s).unwrap());
    }
    let app = build_router(AppState::new(
        db.clone(),
        TelemetryEngine::new(db.clone()),
        true,
    ));
    (db, app)
}

#[tokio::test]
async fn viewers_see_only_their_own_data_and_admins_see_everything() {
    let (_db, app) = viewer_access_app().await;

    // On by default, without an administrator enabling it.
    let (dest, alice) = sign_in(&app, "alice").await;
    assert_eq!(dest, "/users/alice-id");

    for uri in [
        "/users/alice-id",
        "/api/v1/users/alice-id",
        "/history",
        "/history?user_id=bob-id",
        "/history?user_id=all",
        "/api/v1/export/history.csv",
        "/api/v1/export/history.json",
    ] {
        let (status, _, body) = get_as(&app, &alice, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert!(body.contains("Alice Film"), "{uri}");
        assert!(!body.contains("Bob Secret"), "{uri}");
        assert!(!body.contains("bob-id"), "{uri}");
    }
    let (_, _, body) = get_as(&app, &alice, "/history?q=Bob").await;
    assert!(body.contains("No matching sessions") && !body.contains("Bob Secret"));

    for uri in [
        "/",
        "/users",
        "/users/bob-id",
        "/libraries",
        "/telemetry",
        "/import",
        "/partials/live",
    ] {
        let (status, dest, _) = get_as(&app, &alice, uri).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{uri}");
        assert_eq!(dest, "/users/alice-id", "{uri}");
    }
    let (_, dest, _) = get_as(&app, &alice, "/media?title=Bob%20Secret&range=7d").await;
    assert_eq!(dest, "/history?q=Bob%20Secret&range=7d");

    for uri in [
        "/api/v1/stats",
        "/api/v1/telemetry",
        "/api/v1/media?title=Bob%20Secret",
        "/api/v1/active",
        "/api/v1/users",
        "/api/v1/users/patchbay",
        "/api/v1/users/bob-id",
        "/api/v1/export/octistat.db",
        "/api/v1/export/statfin.db",
        "/api/v1/events",
    ] {
        let (status, _, _) = get_as(&app, &alice, uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
    let (_, _, health) = get_as(&app, &alice, "/api/v1/health").await;
    assert!(!health.contains("database") && !health.contains("recording"));
    let write = app
        .clone()
        .oneshot(
            Request::post("/api/v1/auth/toggle-viewer-login")
                .header("cookie", &alice)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(write.status(), StatusCode::FORBIDDEN);

    let (dest, boss) = sign_in(&app, "boss").await;
    assert_eq!(dest, "/");
    for uri in ["/history", "/api/v1/export/history.json"] {
        let (_, _, body) = get_as(&app, &boss, uri).await;
        assert!(body.contains("Alice Film") && body.contains("Bob Secret"));
    }
    let (status, _, body) = get_as(&app, &boss, "/users/bob-id").await;
    assert!(status == StatusCode::OK && body.contains("Bob Secret"));
}

#[test]
fn ip_history_reports_concurrent_streams() {
    let db = Database::open_in_memory().unwrap();
    let base = chrono::Utc::now() - chrono::Duration::hours(30);
    let add = |id: &str, title: &str, from: i64, to: i64, ip: Option<&str>, client: &str| {
        let mut s = history_session(id, base + chrono::Duration::minutes(from));
        s.ended_at = base + chrono::Duration::minutes(to);
        s.duration_secs = (to - from) * 60;
        s.item_name = title.into();
        s.ip_address = ip.map(Into::into);
        s.client_name = client.into();
        assert!(db.insert_playback_session(&s).unwrap());
    };
    let (home, away) = (Some("192.168.1.5"), Some("203.0.113.9"));
    // Back to back is not concurrent, and neither is one play recorded by two sources.
    add("a", "First", 0, 60, home, "Infuse");
    add("b", "Second", 60, 120, home, "Infuse");
    add("b2", "Second", 61, 120, home, "Tautulli");
    // Two addresses at once. The second stream moves to its next title partway through.
    add("c", "Long", 300, 420, home, "Infuse");
    add("d", "Part one", 330, 360, away, "Infuse");
    add("e", "Part two", 361, 390, away, "Infuse");
    // Estimated plays have no real start time.
    add(
        "f",
        "Guess",
        300,
        420,
        None,
        "Plex watch history (estimated)",
    );

    let detail = db
        .user_detail_analytics("usr_archive", TimeRange::All)
        .unwrap()
        .unwrap();
    assert_eq!(detail.concurrent_total, 1);
    let overlap = &detail.concurrent_streams[0];
    assert_eq!((overlap.peak, overlap.distinct_ips), (2, 2));
    assert_eq!(overlap.streams.len(), 3);
    assert_eq!((overlap.ended_at - overlap.started_at).num_minutes(), 60);

    let rows: Vec<_> = detail
        .ip_history
        .iter()
        .map(|r| {
            let ip = r.ip_address.as_deref();
            (ip, r.is_lan, r.play_count, r.concurrent_count)
        })
        .collect();
    assert_eq!(
        rows,
        [(home, true, 4, 1), (away, false, 2, 1), (None, true, 1, 0)]
    );
}

#[tokio::test]
async fn user_page_layout_is_shared_and_only_administrators_change_it() {
    let (db, app) = viewer_access_app().await;
    let (_, boss) = sign_in(&app, "boss").await;
    let (_, alice) = sign_in(&app, "alice").await;
    let save = |cookie: &str, layout: &str| {
        let request = Request::post("/api/v1/users/layout")
            .header("cookie", cookie)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("layout={layout}")))
            .unwrap();
        let app = app.clone();
        async move { app.oneshot(request).await.unwrap().status() }
    };
    let layout = r#"{"order":["sessions","ips"],"sections":["ips"],"pairs":[]}"#;
    assert_eq!(save(&alice, layout).await, StatusCode::FORBIDDEN);
    assert!(db.user_page_layout().unwrap().is_none());
    for bad in [
        "nonsense",
        r#"{"order":["<b>"],"sections":["ips"],"pairs":[]}"#,
        r#"{"order":["ips"],"sections":[],"pairs":[]}"#,
    ] {
        assert_eq!(save(&boss, bad).await, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(save(&boss, layout).await, StatusCode::NO_CONTENT);

    // Every user's page gets it, and only administrators get the editor.
    let embedded = layout.replace('"', "&quot;");
    for (cookie, uri, editor) in [
        (&boss, "/users/alice-id", true),
        (&boss, "/users/bob-id", true),
        (&alice, "/users/alice-id", false),
    ] {
        let (status, _, page) = get_as(&app, cookie, uri).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains(&embedded), "{uri}");
        assert_eq!(page.contains("id=\"customize\""), editor, "{uri}");
    }
    let (_, _, page) = get_as(&app, &alice, "/users/alice-id").await;
    assert!(page.contains("<h1>alice’s Data</h1>"));
    assert!(page.contains("/api/v1/poster?kind=movie&amp;title=Alice%20Film"));

    // The genre page covers everyone, so viewers are sent to their own page.
    let (status, _, page) = get_as(&app, &boss, "/genres?range=all").await;
    assert!(status == StatusCode::OK && page.contains("alice") && page.contains("bob"));
    assert_eq!(get_as(&app, &alice, "/genres").await.1, "/users/alice-id");
}

#[tokio::test]
async fn viewer_sessions_follow_account_links_and_the_sign_in_setting() {
    let (db, app) = viewer_access_app().await;
    let (_, bob) = sign_in(&app, "bob").await;
    sign_in(&app, "alice").await;

    // Bob is linked to Alice by mistake, signs in again, then the link is removed.
    db.link_user_identity("bob-id", "alice-id", "manual")
        .unwrap();
    let (_, linked) = sign_in(&app, "bob").await;
    for cookie in [&bob, &linked] {
        assert_eq!(get_as(&app, cookie, "/").await.1, "/users/alice-id");
    }
    db.unlink_user_identity("bob-id").unwrap();
    for cookie in [&bob, &linked] {
        assert_eq!(get_as(&app, cookie, "/").await.1, "/users/bob-id");
        let (_, _, body) = get_as(&app, cookie, "/history").await;
        assert!(body.contains("Bob Secret") && !body.contains("Alice Film"));
    }

    // Turning viewer sign-in off also ends open sessions.
    db.set_allow_viewer_login(false).unwrap();
    assert_eq!(get_as(&app, &bob, "/users/bob-id").await.1, "/login");
    assert!(sign_in(&app, "bob").await.0.starts_with("/login?error="));
    assert_eq!(sign_in(&app, "boss").await.0, "/");
}

#[tokio::test]
async fn two_current_accounts_can_be_combined_and_separated() {
    let (db, app) = viewer_access_app().await;
    let (_, boss) = sign_in(&app, "boss").await;
    sign_in(&app, "alice").await;
    sign_in(&app, "bob").await;
    let mut old = history_session("old", chrono::Utc::now() - chrono::Duration::hours(9));
    old.user_id = "tautulli:old".into();
    old.username = "old".into();
    old.item_name = "Old Import".into();
    db.insert_playback_session(&old).unwrap();
    let mut imported = db.list_all_users().unwrap()[0].clone();
    imported.user_id = "tautulli:old".into();
    imported.username = "old".into();
    imported.friendly_name = None;
    imported.origin = "tautulli_plex".into();
    imported.is_current_server_user = false;
    db.upsert_user(&imported).unwrap();
    db.link_user_identity("tautulli:old", "bob-id", "manual")
        .unwrap();

    let post = |uri: &'static str, form: &'static str| {
        let (app, boss) = (app.clone(), boss.clone());
        async move {
            let res = app
                .oneshot(
                    Request::post(uri)
                        .header("cookie", boss)
                        .header("content-type", "application/x-www-form-urlencoded")
                        .body(Body::from(form))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::SEE_OTHER);
        }
    };
    let plays = |id: &str| {
        db.user_detail_analytics(id, TimeRange::All)
            .unwrap()
            .unwrap()
            .summary
            .play_count
    };
    let is_destination = |id: &str| {
        let data = db.identity_patchbay_data().unwrap();
        data.columns
            .last()
            .unwrap()
            .nodes
            .iter()
            .any(|n| n.user_id == id && n.merged_into.is_none())
    };
    assert_eq!((plays("alice-id"), plays("bob-id")), (1, 2));

    post(
        "/api/v1/users/link",
        "source_user_id=bob-id&target_user_id=alice-id",
    )
    .await;
    assert_eq!(plays("alice-id"), 3);
    assert!(!is_destination("bob-id"));
    // The board nests each account under the one it was linked to directly.
    let parents = || {
        let links = db.list_user_identity_links().unwrap();
        let mut pairs: Vec<_> = links
            .into_iter()
            .map(|l| (l.source_user_id, l.parent_user_id))
            .collect();
        pairs.sort();
        pairs
    };
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    let nested = vec![pair("bob-id", "alice-id"), pair("tautulli:old", "bob-id")];
    assert_eq!(parents(), nested);
    let (_, _, page) = get_as(&app, &boss, "/settings").await;
    assert!(page.contains(
        "{&quot;source&quot;:&quot;tautulli:old&quot;,&quot;target&quot;:&quot;bob-id&quot;}"
    ));
    // Matching into a nested account keeps it there.
    db.unlink_user_identity("tautulli:old").unwrap();
    db.link_user_identity("tautulli:old", "bob-id", "manual")
        .unwrap();
    assert_eq!((parents(), plays("alice-id")), (nested, 3));

    // New plays on the combined account follow it, and a reverse link is refused.
    let mut new = history_session("new", chrono::Utc::now() - chrono::Duration::hours(1));
    new.user_id = "bob-id".into();
    db.insert_playback_session(&new).unwrap();
    assert_eq!(plays("alice-id"), 4);
    assert!(
        db.link_user_identity("alice-id", "bob-id", "manual")
            .is_err()
    );

    // Chains keep their shape: moving Alice and back leaves Bob and his import with her.
    db.link_user_identity("alice-id", "boss-id", "manual")
        .unwrap();
    assert_eq!(plays("boss-id"), 4);
    db.unlink_user_identity("alice-id").unwrap();
    assert_eq!(plays("alice-id"), 4);

    // One save can turn the nesting around, whatever order the links arrive in.
    let link = |a: &str, b: &str| BatchLinkPair {
        source_user_id: a.into(),
        target_user_id: b.into(),
    };
    db.apply_batch_identity_changes(&BatchIdentityChanges {
        links: vec![link("alice-id", "bob-id"), link("bob-id", "boss-id")],
        unlinks: vec![],
    })
    .unwrap();
    assert_eq!(plays("boss-id"), 4);
    assert!(parents().contains(&pair("alice-id", "bob-id")));
    db.apply_batch_identity_changes(&BatchIdentityChanges {
        links: vec![link("bob-id", "alice-id")],
        unlinks: vec!["alice-id".into()],
    })
    .unwrap();
    assert_eq!(plays("alice-id"), 4);

    // Separating returns Bob's plays and the import matched to him.
    post("/api/v1/users/unlink", "source_user_id=bob-id").await;
    assert_eq!((plays("alice-id"), plays("bob-id")), (1, 3));
    assert!(is_destination("bob-id"));
    let links = db.list_links_for_target("bob-id").unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].source_user_id, "tautulli:old");
}

#[tokio::test]
async fn admin_on_any_connected_server_is_not_signed_in_as_a_viewer() {
    let (db, app) = viewer_access_app().await;
    // "carol" is a plain viewer on Main and an administrator here.
    let url = serve_accounts("carol").await;
    db.upsert_server(&MediaServer::new(
        "Second".into(),
        &url,
        "key".into(),
        ServerKind::Jellyfin,
    ))
    .unwrap();
    assert_eq!(sign_in(&app, "carol").await.0, "/");
    assert_eq!(sign_in(&app, "alice").await.0, "/users/alice-id");
}

#[tokio::test]
async fn overlong_sessions_are_limited_on_import_and_repaired_when_saved() {
    let start = 1_754_145_837_i64;
    // A 23-minute episode left open for months, one paused overnight, and one rewound a little.
    let rows = json!([
        {"id": 1, "user_id": 42, "user": "viewer", "media_type": "episode", "title": "Stuck",
         "grandparent_title": "Show", "rating_key": "1", "started": start, "stopped": start + 29_000_000,
         "paused_counter": 30_000, "duration": 1_352_000},
        {"id": 2, "user_id": 42, "user": "viewer", "media_type": "episode", "title": "Paused",
         "grandparent_title": "Show", "rating_key": "2", "started": start - 90_000,
         "stopped": start - 90_000 + 31_352, "paused_counter": 30_000, "duration": 1_352_000},
        {"id": 3, "user_id": 42, "user": "viewer", "media_type": "episode", "title": "Rewound",
         "grandparent_title": "Show", "rating_key": "3", "started": start - 200_000,
         "stopped": start - 200_000 + 3_000, "paused_counter": 0, "duration": 1_352_000},
    ])
    .to_string();
    let read = |db: &Database| -> Vec<(String, i64, i64, String)> {
        db.with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT item_name, duration_secs, ended_epoch, ended_at FROM playback_sessions ORDER BY item_id NOT LIKE 'plex:%', item_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap()
    };
    let options = ImportOptions::default();
    let db = Database::open_in_memory().unwrap();
    let report = import_bytes(&db, "t.json", rows.as_bytes(), &options).unwrap();
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with("Shortened 1 "))
    );
    let limited = read(&db);
    let seen: Vec<_> = limited.iter().map(|r| (r.0.as_str(), r.1, r.2)).collect();
    assert_eq!(
        seen,
        [
            ("Stuck", 1_352, start + 31_352),
            ("Paused", 1_352, start - 90_000 + 31_352),
            ("Rewound", 3_000, start - 200_000 + 3_000),
        ]
    );
    assert_eq!(db.count_overlong_sessions().unwrap(), 0);

    // Put the session back the way versions without the limit saved it, next to two that must stay.
    db.with_conn(|c| {
        c.execute(
            "UPDATE playback_sessions SET duration_secs = 28970000, ended_epoch = started_epoch + 29000000,
                 ended_at = '2026-07-04T10:03:57+00:00' WHERE item_name = 'Stuck'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    for (id, source, kind) in [
        (
            "z-live",
            "live_jellyfin",
            octistat::models::MediaType::Episode,
        ),
        (
            "z-tv",
            "jellystat_json",
            octistat::models::MediaType::LiveTv,
        ),
    ] {
        let mut s = history_session(id, chrono::Utc::now() - chrono::Duration::hours(30));
        s.source = source.into();
        s.media_type = kind;
        s.runtime_secs = Some(1_800);
        s.duration_secs = 20_000;
        assert!(db.insert_playback_session(&s).unwrap());
    }

    let app = build_router(AppState::new(
        db.clone(),
        TelemetryEngine::new(db.clone()),
        false,
    ));
    let page = |app: Router| async move {
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        String::from_utf8(
            axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    };
    assert!(page(app.clone()).await.contains("Repair 1 overlong"));
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/db/repair-sessions")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert!(!page(app).await.contains("overlong sessions"));

    let repaired = read(&db);
    assert_eq!(repaired[..], [&limited[..], &repaired[3..]].concat()[..]);
    assert!(repaired[3..].iter().all(|r| r.1 == 20_000));
    let again = import_bytes(&db, "t.json", rows.as_bytes(), &options).unwrap();
    assert_eq!(again.sessions_imported, 0);
}

#[test]
fn viewer_rows_ignore_estimated_clients_and_use_the_chosen_zone() {
    use chrono::Timelike;
    let db = Database::open_in_memory().unwrap();
    db.set_time_zone(chrono_tz::Asia::Kathmandu).unwrap();
    let start = chrono::Utc::now() - chrono::Duration::hours(20);
    let add = |id: &str, user: &str, client: &str, device: &str, method, secs| {
        let mut s = history_session(id, start);
        s.user_id = format!("{user}-id");
        s.username = user.into();
        s.client_name = client.into();
        s.device_name = device.into();
        s.play_method = method;
        s.duration_secs = secs;
        assert!(db.insert_playback_session(&s).unwrap());
    };
    use octistat::models::PlayMethod::{DirectPlay, Transcode};
    let estimated = "Plex watch history (estimated)";
    add("a", "mixed", "Plex for Roku", "Den", Transcode, 600);
    add("b", "mixed", "Plex for Roku", "Den", DirectPlay, 600);
    for id in ["c", "d", "e"] {
        add(id, "mixed", estimated, "Shield", DirectPlay, 5_000);
    }
    add(
        "f",
        "rebuilt",
        "Jellyfin activity log (estimated)",
        "Shield",
        DirectPlay,
        900,
    );

    let rows = db.user_directory(octistat::models::TimeRange::All).unwrap();
    let row = |name: &str| rows.iter().find(|r| r.username == name).unwrap();
    let mixed = row("mixed");
    assert_eq!(mixed.play_count, 5);
    assert_eq!(mixed.transcode_pct, Some(50.0));
    assert_eq!(
        (mixed.top_client.as_str(), mixed.top_device.as_str()),
        ("Plex for Roku", "Den")
    );
    assert_eq!(
        mixed.peak_hour,
        start.with_timezone(&chrono_tz::Asia::Kathmandu).hour() as usize
    );
    let rebuilt = row("rebuilt");
    assert_eq!(rebuilt.transcode_pct, None);
    assert_eq!(
        (rebuilt.top_client.as_str(), rebuilt.top_device.as_str()),
        ("—", "Shield")
    );
}

#[tokio::test]
async fn stream_messages_report_whether_the_player_can_receive_them() {
    let session = |id: &str, commands: Value, connected: bool| {
        let mut session = movie(id, 60);
        session["SupportedCommands"] = commands;
        session["SupportsRemoteControl"] = json!(connected);
        session
    };
    let sessions = json!([
        session("web", json!(["DisplayMessage"]), true),
        session("asleep", json!(["DisplayMessage"]), false),
        session("roku", json!([]), false),
        movie("legacy", 60),
    ]);
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, Value)>::new()));
    let log = sent.clone();
    let url = serve_mock(
        Router::new()
            .route("/Sessions", get(move || async move { Json(sessions) }))
            .route(
                "/Sessions/{id}/Message",
                post(
                    move |axum::extract::Path(id): axum::extract::Path<String>,
                          Json(body): Json<Value>| async move {
                        log.lock().unwrap().push((id, body));
                        StatusCode::NO_CONTENT
                    },
                ),
            ),
    )
    .await;

    let db = Database::open_in_memory().unwrap();
    let server = MediaServer::new("Home".into(), &url, "key".into(), ServerKind::Jellyfin);
    db.upsert_server(&server).unwrap();
    let engine = TelemetryEngine::new(db.clone());
    engine.poll_server_sessions(&server).await.unwrap();
    let app = build_router(AppState::new(db, engine, false));
    let live = get_text(&app, "/partials/live").await;
    assert_eq!(live.matches("This player may not show messages").count(), 1);

    for (id, expected) in [
        ("web", "Message%20sent"),
        ("legacy", "Message%20sent"),
        ("asleep", "not%20connected"),
        ("roku", "does%20not%20support"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/streams/message")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "server_id={}&session_id={id}&text=+Dinner+time+",
                        server.id
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        let location = response.headers()["location"].to_str().unwrap();
        assert!(location.contains(expected), "{id}: {location}");
    }

    // Every player is still sent the message, without the timeout that shortens it on web players.
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 4);
    for (_, body) in sent.iter() {
        assert_eq!(
            body,
            &json!({"Header": "Octistat Admin", "Text": "Dinner time"})
        );
    }
}

/// Answers sign-ins the way Jellyfin does. "kid" has no password, and a policy blocks "guest".
fn strict_jellyfin() -> Router {
    Router::new()
        .route(
            "/Users/AuthenticateByName",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                let client = headers["authorization"].to_str().unwrap();
                assert!(client.starts_with("MediaBrowser ") && client.contains("DeviceId="));
                let name = body["Username"].as_str().unwrap().to_lowercase();
                let expected = if name == "kid" { "" } else { "right pw&+é" };
                if !["boss", "alice", "kid", "guest"].contains(&name.as_str())
                    || body["Pw"] != expected
                {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                if name == "guest" {
                    return Err(StatusCode::FORBIDDEN);
                }
                Ok(Json(json!({
                    "User": {"Id": format!("{name}-id"), "Name": name,
                             "Policy": {"IsAdministrator": name == "boss", "IsDisabled": false}},
                    "AccessToken": "session-token", "ServerId": "mock"
                })))
            }),
        )
        .route("/Sessions", get(|| async { Json(json!([])) }))
}

fn app_with(servers: &[(&str, ServerKind)]) -> (Database, TelemetryEngine) {
    let db = Database::open_in_memory().unwrap();
    for (url, kind) in servers {
        db.upsert_server(&MediaServer::new("Main".into(), url, "key".into(), *kind))
            .unwrap();
    }
    let engine = TelemetryEngine::new(db.clone());
    (db, engine)
}

const RIGHT_PW: &str = "password=right+pw%26%2B%C3%A9";

#[tokio::test]
async fn ordinary_and_passwordless_jellyfin_users_open_their_timeline() {
    let url = serve_mock(Router::new().nest("/jellyfin", strict_jellyfin())).await;
    // None of these accounts was ever synced. The address has a base path and a trailing slash.
    let (db, engine) = app_with(&[(&format!("{url}/jellyfin/"), ServerKind::Auto)]);
    let app = build_router(AppState::new(db, engine, true));

    for (form, dest) in [
        (format!("username=boss&{RIGHT_PW}"), "/"),
        (format!("username=alice&{RIGHT_PW}"), "/users/alice-id"),
        (format!("username=+ALICE+&{RIGHT_PW}"), "/users/alice-id"),
        ("username=kid&password=".to_owned(), "/users/kid-id"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post("/login")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.headers()["location"], dest, "{form}");
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        let (status, _, body) = get_as(&app, cookie.split(';').next().unwrap(), dest).await;
        assert_eq!(status, StatusCode::OK, "{form}: {body}");
    }

    // The browser must be able to submit the form without a password.
    let page = get_text(&app, "/login").await;
    let field = page
        .split("<input")
        .find(|s| s.contains("name=\"password\""));
    let field = field.unwrap().split('>').next().unwrap();
    assert!(!field.contains("required"), "{field}");
}

#[tokio::test]
async fn sign_in_survives_a_redirecting_address() {
    let real = serve_mock(strict_jellyfin()).await;
    // A reverse proxy that sends everything to another port with a plain 301 or 302.
    for code in [StatusCode::MOVED_PERMANENTLY, StatusCode::FOUND] {
        let to = real.clone();
        let front = serve_mock(Router::new().fallback(move |req: Request| {
            let location = format!("{to}{}", req.uri());
            async move { (code, [("location", location)]) }
        }))
        .await;
        let (db, engine) = app_with(&[(&front, ServerKind::Jellyfin)]);
        let server = db.list_servers().unwrap().remove(0);
        assert_eq!(engine.poll_server_sessions(&server).await.unwrap(), 0);
        let app = build_router(AppState::new(db, engine, true));
        let form = format!("username=alice&{RIGHT_PW}");
        assert_eq!(submit(&app, "/login", &form).await, "/users/alice-id");
    }

    // A password never follows a redirect to another host.
    let to = real.replace("127.0.0.1", "localhost");
    let front = serve_mock(Router::new().fallback(move |req: Request| {
        let location = format!("{to}{}", req.uri());
        async move { (StatusCode::TEMPORARY_REDIRECT, [("location", location)]) }
    }))
    .await;
    let (db, engine) = app_with(&[(&front, ServerKind::Jellyfin)]);
    let app = build_router(AppState::new(db, engine, true));
    let dest = submit(&app, "/login", &format!("username=alice&{RIGHT_PW}")).await;
    assert!(dest.contains("could%20not%20check"), "{dest}");
}

#[tokio::test]
async fn refused_sign_ins_say_what_is_wrong() {
    let url = serve_mock(strict_jellyfin()).await;
    let (db, engine) = app_with(&[(&url, ServerKind::Jellyfin)]);
    let app = build_router(AppState::new(db, engine, true));
    let wrong = submit(&app, "/login", "username=alice&password=no").await;
    assert!(wrong.contains("Invalid"), "{wrong}");
    let blocked = submit(&app, "/login", &format!("username=guest&{RIGHT_PW}")).await;
    assert!(blocked.contains("does%20not%20allow"), "{blocked}");

    let (db, engine) = app_with(&[("http://127.0.0.1:1", ServerKind::Jellyfin)]);
    let app = build_router(AppState::new(db, engine, true));
    let down = submit(&app, "/login", &format!("username=alice&{RIGHT_PW}")).await;
    assert!(down.contains("could%20not%20check"), "{down}");
}

/// A fake plex.tv and Plex server. `who` is the account that confirms the next PIN.
struct FakePlex {
    who: std::sync::Arc<std::sync::Mutex<&'static str>>,
    machine: std::sync::Arc<std::sync::Mutex<&'static str>>,
    urls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    tv: String,
    server: String,
}

impl FakePlex {
    async fn new() -> Self {
        let who = std::sync::Arc::new(std::sync::Mutex::new(""));
        let machine = std::sync::Arc::new(std::sync::Mutex::new("machine"));
        let urls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (log, account) = (urls.clone(), who.clone());
        let tv = serve_mock(Router::new().fallback(move |req: Request| {
            log.lock().unwrap().push(req.uri().to_string());
            let client = req.headers()["x-plex-client-identifier"].clone();
            assert!(client.len() == 36, "each installation has its own ID");
            let token = req
                .headers()
                .get("x-plex-token")
                .map(|v| v.to_str().unwrap().to_owned())
                .unwrap_or_default();
            let who = *account.lock().unwrap();
            let call = format!("{} {}", req.method(), req.uri().path());
            let query = req.uri().query().unwrap_or_default().to_owned();
            async move {
                let server = |id: &str, owned: bool| {
                    json!({"clientIdentifier": id, "provides": "server", "owned": owned})
                };
                let body = match call.as_str() {
                    "POST /api/v2/pins" => json!({"id": 42, "code": "pin-code", "authToken": null}),
                    "GET /api/v2/pins/42" if query == "code=pin-code" => match who {
                        "" => json!({"id": 42, "authToken": null}),
                        _ => json!({"id": 42, "authToken": format!("secret-{who}")}),
                    },
                    "GET /api/v2/user" => match token.as_str() {
                        "secret-olga" => json!({"id": 9001, "username": "olga"}),
                        "secret-sam" => json!({"id": 77, "username": "sam"}),
                        "secret-eve" => json!({"id": 78, "username": "eve"}),
                        _ => return (StatusCode::UNAUTHORIZED, Json(Value::Null)),
                    },
                    "GET /api/v2/resources" => match token.as_str() {
                        "secret-olga" => json!([server("machine", true)]),
                        "secret-sam" => json!([server("other", true), server("machine", false)]),
                        // Owns a server elsewhere, and a player that reuses the right ID.
                        "secret-eve" => json!([server("other", true), {
                            "clientIdentifier": "machine", "provides": "client,player", "owned": true
                        }]),
                        _ => return (StatusCode::UNAUTHORIZED, Json(Value::Null)),
                    },
                    _ => return (StatusCode::NOT_FOUND, Json(Value::Null)),
                };
                (StatusCode::OK, Json(body))
            }
        }))
        .await;
        let id = machine.clone();
        let server = serve_mock(Router::new().route(
            "/identity",
            get(move || {
                let id = *id.lock().unwrap();
                async move { Json(json!({"MediaContainer": {"machineIdentifier": id}})) }
            }),
        ))
        .await;
        Self {
            who,
            machine,
            urls,
            tv,
            server,
        }
    }

    /// Goes through a whole sign-in. Returns where it ends and the cookies set there.
    async fn sign_in(&self, app: &Router, who: &'static str) -> (String, Vec<String>) {
        *self.who.lock().unwrap() = who;
        let (url, visit) = plex_step(app, "/login/plex", "").await;
        assert!(
            url.starts_with("https://app.plex.tv/auth#?clientID="),
            "{url}"
        );
        plex_step(app, "/login/plex/return", &visit[0]).await
    }
}

/// Opens a sign-in address. Returns the redirect target and the cookies, without attributes.
async fn plex_step(app: &Router, uri: &str, cookie: &str) -> (String, Vec<String>) {
    let response = app
        .clone()
        .oneshot(
            Request::get(uri)
                .header("host", "stats.local:8097")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookies = response.headers().get_all("set-cookie").iter().map(|v| {
        let cookie = v.to_str().unwrap();
        assert!(cookie.contains("; HttpOnly; SameSite=Lax"), "{cookie}");
        cookie.split(';').next().unwrap().to_owned()
    });
    (
        response.headers()["location"].to_str().unwrap().to_owned(),
        cookies.collect(),
    )
}

#[tokio::test]
async fn plex_owner_and_shared_users_sign_in_and_strangers_are_refused() {
    let plex = FakePlex::new().await;
    let (db, engine) = app_with(&[(&plex.server, ServerKind::Plex)]);
    db.create_initial_admin("admin", "StrongPass123!").unwrap();
    let server = db.list_servers().unwrap().remove(0);
    for (id, title) in [("1", "Olga Secret"), ("77", "Sam Film")] {
        let mut s = history_session(id, chrono::Utc::now() - chrono::Duration::hours(3));
        s.user_id = format!("plex:{}:{id}", server.id);
        s.item_name = title.into();
        s.series_name = None;
        assert!(db.insert_playback_session(&s).unwrap());
    }
    let app = build_router(AppState::new(
        db.clone(),
        engine.with_plex_tv(&plex.tv),
        true,
    ));
    assert!(
        get_text(&app, "/login")
            .await
            .contains("href=\"/login/plex\"")
    );

    // The owner sees everything. Plex servers know their owner as account 1.
    let (dest, cookies) = plex.sign_in(&app, "olga").await;
    assert_eq!(dest, "/");
    let olga = cookies[0].clone();
    assert!(olga.starts_with("octistat_session="));
    assert_eq!(
        cookies[1], "octistat_plex=",
        "the finished visit is cleared"
    );
    let (_, _, body) = get_as(&app, &olga, "/history").await;
    assert!(body.contains("Olga Secret") && body.contains("Sam Film"));

    // A shared user sees what was recorded for them, and nothing else.
    let (dest, cookies) = plex.sign_in(&app, "sam").await;
    assert_eq!(dest, format!("/users/plex%3A{}%3A77", server.id));
    let sam = &cookies[0];
    for uri in [dest.as_str(), "/history", "/api/v1/export/history.json"] {
        let (status, _, body) = get_as(&app, sam, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert!(body.contains("Sam Film") && !body.contains("Olga Secret"));
    }
    for uri in ["/", "/users", "/import"] {
        assert_eq!(get_as(&app, sam, uri).await.1, dest, "{uri}");
    }
    let (status, _, _) = get_as(&app, sam, "/api/v1/stats").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // No access to this server, or nobody confirmed the PIN.
    for (who, reason) in [("eve", "no%20access"), ("", "did%20not%20confirm")] {
        let (dest, cookies) = plex.sign_in(&app, who).await;
        assert!(
            dest.starts_with("/login?error=") && dest.contains(reason),
            "{dest}"
        );
        assert_eq!(cookies, ["octistat_plex="]);
    }
    assert!(
        !db.list_all_users()
            .unwrap()
            .iter()
            .any(|u| u.username == "eve")
    );

    // Switching viewers off covers Plex too, and ends their sessions.
    db.set_allow_viewer_login(false).unwrap();
    assert_eq!(get_as(&app, sam, "/history").await.1, "/login");
    assert!(plex.sign_in(&app, "sam").await.0.contains("viewer%20login"));
    assert_eq!(plex.sign_in(&app, "olga").await.0, "/");

    // Tokens stay out of addresses and the database, including its full snapshot.
    assert!(
        !plex
            .urls
            .lock()
            .unwrap()
            .iter()
            .any(|u| u.contains("secret"))
    );
    let snapshot = app
        .clone()
        .oneshot(
            Request::get("/api/v1/export/octistat.db")
                .header("cookie", &olga)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(snapshot.status(), StatusCode::OK);
    let bytes = to_bytes(snapshot.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap();
    for secret in ["secret-olga", "secret-sam", "pin-code"] {
        assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
    }

    // Another server answers at the saved address now, so access to the old one means nothing.
    *plex.machine.lock().unwrap() = "replacement";
    assert!(plex.sign_in(&app, "olga").await.0.contains("no%20access"));
}

#[tokio::test]
async fn a_person_can_sign_in_with_jellyfin_plex_both_or_neither() {
    let plex = FakePlex::new().await;
    let jellyfin = serve_accounts("boss").await;
    let (db, engine) = app_with(&[
        (&plex.server, ServerKind::Plex),
        (&jellyfin, ServerKind::Jellyfin),
    ]);
    let plex_id = db
        .list_servers()
        .unwrap()
        .into_iter()
        .find(|s| s.is_plex())
        .unwrap()
        .id;
    let plex_sam = format!("plex:{plex_id}:77");
    for (id, title) in [(plex_sam.as_str(), "Plex Film"), ("sam-id", "Jelly Film")] {
        let mut s = history_session(title, chrono::Utc::now() - chrono::Duration::hours(3));
        s.user_id = id.into();
        s.item_name = title.into();
        s.series_name = None;
        assert!(db.insert_playback_session(&s).unwrap());
    }
    let app = build_router(AppState::new(
        db.clone(),
        engine.with_plex_tv(&plex.tv),
        true,
    ));
    let (_, boss) = sign_in(&app, "boss").await;
    let (_, jelly_session) = sign_in(&app, "sam").await;
    let plex_session = plex.sign_in(&app, "sam").await.1.remove(0);
    let post = |cookie: &str, uri: &str, form: String| {
        let request = Request::post(uri)
            .header("cookie", cookie)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(form))
            .unwrap();
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.unwrap();
            let location = response.headers().get("location");
            (
                response.status(),
                location.map_or(String::new(), |v| v.to_str().unwrap().to_owned()),
            )
        }
    };
    let allow = |id: &str, on: u8| format!("user_id={id}&allowed={on}");
    let uri = "/api/v1/users/sign-in";

    // Moving to Jellyfin keeps the history and closes the Plex session.
    let link = format!("person_id={plex_sam}&account_id=sam-id&only=1");
    let add = "/api/v1/users/add-account";
    let (status, _) = post(&jelly_session, add, link.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, dest) = post(&boss, add, link.clone()).await;
    assert!(dest.contains("Linked"), "{dest}");
    assert_eq!(get_as(&app, &plex_session, "/history").await.1, "/login");
    assert!(plex.sign_in(&app, "sam").await.0.contains("turned%20off"));
    let (dest, moved) = sign_in(&app, "sam").await;
    assert_eq!(dest, "/users/sam-id");
    for cookie in [&jelly_session, &moved] {
        let body = get_as(&app, cookie, "/history").await.2;
        assert!(body.contains("Plex Film") && body.contains("Jelly Film"));
    }
    let (_, dest) = post(&boss, add, link).await;
    assert!(dest.contains("Could%20not"), "{dest}");

    // Both open the same data.
    post(&boss, uri, allow(&plex_sam, 1)).await;
    let both = plex.sign_in(&app, "sam").await.1.remove(0);
    assert_eq!(get_as(&app, &both, "/").await.1, "/users/sam-id");
    let body = get_as(&app, &both, "/history").await.2;
    assert!(body.contains("Plex Film") && body.contains("Jelly Film"));

    // Neither. A server sync doesn't turn them back on.
    for id in [plex_sam.as_str(), "sam-id"] {
        post(&boss, uri, allow(id, 0)).await;
        let user = db.list_all_users().unwrap();
        let user = user.iter().find(|u| u.user_id == id).unwrap();
        db.upsert_user(user).unwrap();
    }
    assert!(sign_in(&app, "sam").await.0.contains("turned%20off"));
    assert!(plex.sign_in(&app, "sam").await.0.contains("turned%20off"));
    for cookie in [&both, &moved] {
        assert_eq!(get_as(&app, cookie, "/history").await.1, "/login");
    }
    let plays = |id: &str| {
        db.user_detail_analytics(id, TimeRange::All)
            .unwrap()
            .unwrap()
            .summary
            .play_count
    };
    assert_eq!(plays("sam-id"), 2);
    let page = get_as(&app, &boss, "/settings").await.2;
    assert!(page.contains("id=\"people\"") && page.contains("Plex sign-in off"));

    // Unlinking splits the history again.
    post(
        &boss,
        "/api/v1/users/unlink",
        format!("source_user_id={plex_sam}"),
    )
    .await;
    assert_eq!((plays("sam-id"), plays(&plex_sam)), (1, 1));

    // Administrators can't shut themselves or everyone else out.
    let (_, dest) = post(&boss, uri, allow("boss-id", 0)).await;
    assert!(dest.contains("signed%20in%20with%20this"), "{dest}");
    assert!(db.set_sign_in_allowed("boss-id", false).is_err());
    assert_eq!(get_as(&app, &boss, "/settings").await.0, StatusCode::OK);
    db.with_conn(|conn| {
        conn.execute("UPDATE auth_sessions SET account_user_id = NULL", [])?;
        Ok(())
    })
    .unwrap();
    let (_, dest) = post(&boss, uri, allow("boss-id", 0)).await;
    assert!(dest.contains("signed%20in%20with%20this"), "{dest}");

    // Another administrator can be turned off, which also ends sessions from older versions.
    db.with_conn(|conn| {
        conn.execute("UPDATE users SET is_admin = 1 WHERE user_id = 'sam-id'", [])?;
        Ok(())
    })
    .unwrap();
    db.set_sign_in_allowed("sam-id", true).unwrap();
    db.set_sign_in_allowed("boss-id", false).unwrap();
    assert_eq!(get_as(&app, &boss, "/settings").await.1, "/login");
    assert!(sign_in(&app, "boss").await.0.contains("turned%20off"));
}

#[tokio::test]
async fn a_plex_visit_belongs_to_one_browser_and_works_once() {
    let plex = FakePlex::new().await;
    *plex.who.lock().unwrap() = "olga";
    let (db, engine) = app_with(&[(&plex.server, ServerKind::Plex)]);
    let engine = engine.with_plex_tv(&plex.tv);

    // Without an administrator, setup comes first and Plex cannot skip it.
    let app = build_router(AppState::new(db.clone(), engine.clone(), true));
    for uri in ["/login/plex", "/login/plex/return"] {
        assert_eq!(get_as(&app, "", uri).await.1, "/setup");
    }
    db.create_initial_admin("admin", "StrongPass123!").unwrap();

    let (url, visit) = plex_step(&app, "/login/plex", "").await;
    assert!(
        url.contains("forwardUrl=http%3A%2F%2Fstats.local%3A8097%2Flogin%2Fplex%2Freturn"),
        "{url}"
    );
    for cookie in ["", "octistat_plex=ocp_guess"] {
        let (dest, _) = plex_step(&app, "/login/plex/return", cookie).await;
        assert!(dest.contains("another%20browser"), "{dest}");
    }
    assert_eq!(
        plex_step(&app, "/login/plex/return", &visit[0]).await.0,
        "/"
    );
    let (again, _) = plex_step(&app, "/login/plex/return", &visit[0]).await;
    assert!(again.contains("another%20browser"), "{again}");

    // plex.tv is down, then no Plex server is connected.
    let down = build_router(AppState::new(
        db,
        engine.with_plex_tv("http://127.0.0.1:1"),
        true,
    ));
    let (dest, _) = plex_step(&down, "/login/plex", "").await;
    assert!(dest.contains("could%20not%20reach%20Plex"), "{dest}");
    let jellyfin = serve_mock(strict_jellyfin()).await;
    let (db, engine) = app_with(&[(&jellyfin, ServerKind::Jellyfin)]);
    let app = build_router(AppState::new(db, engine, true));
    assert!(!get_text(&app, "/login").await.contains("/login/plex"));
    let (dest, _) = plex_step(&app, "/login/plex", "").await;
    assert!(dest.contains("No%20Plex%20server"), "{dest}");
}

#[tokio::test]
async fn setup_leaves_the_server_name_blank_and_uses_the_servers_own() {
    for (reported, typed, expected) in [
        (Some("Living Room"), "", "Living Room"),
        (Some("Living Room"), "%20Den%20", "Den"),
        (Some(" "), "", "Media server"),
        (None, "", "Media server"),
    ] {
        let mut router = Router::new().route(
            "/Users/AuthenticateByName",
            post(|| async {
                Json(json!({"AccessToken": "t", "User": {"Id": "a", "Name": "admin", "Policy": {"IsAdministrator": true}}}))
            }),
        );
        if let Some(name) = reported {
            router = router.route(
                "/System/Info/Public",
                get(move || async move { Json(json!({"ServerName": name})) }),
            );
        }
        let url = serve_mock(router).await;
        let (db, engine) = app_with(&[]);
        let app = build_router(AppState::new(db.clone(), engine, true));
        let page = get_text(&app, "/setup").await;
        assert!(!page.contains("value=\"Ferrofin\""));
        let form = format!("server_url={url}&server_name={typed}&username=admin&password=pw");
        let dest = submit(&app, "/setup/media-server", &form).await;
        assert!(dest.starts_with("/import"), "{dest}");
        assert_eq!(db.list_servers().unwrap()[0].name, expected);
    }
}

#[tokio::test]
async fn viewers_get_only_appearance_settings() {
    let (db, engine) = app_with(&[]);
    db.create_initial_admin("admin", "StrongPass123!").unwrap();
    let viewer = db
        .create_media_sso_session("bob", "bob", false, "jellyfin")
        .unwrap();
    let admin = db
        .create_media_sso_session("amy", "amy", true, "jellyfin")
        .unwrap();
    let app = build_router(AppState::new(db, engine, true));
    for (path, token, status, settings) in [
        ("/settings", &viewer, StatusCode::OK, false),
        ("/import", &viewer, StatusCode::SEE_OTHER, false),
        ("/settings", &admin, StatusCode::OK, true),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(path)
                    .header("cookie", format!("octistat_session={token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{path}");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&body);
        assert_eq!(body.contains("id=\"appearance\""), status == StatusCode::OK);
        for private in ["id=\"connections\"", "id=\"keys\"", "id=\"database\""] {
            assert_eq!(body.contains(private), settings, "{path} {private}");
        }
    }
}

#[tokio::test]
async fn setup_explains_why_localhost_does_not_answer() {
    let (db, engine) = app_with(&[]);
    let app = build_router(AppState::new(db, engine, true));
    for (url, hint) in [
        ("http://localhost:1", true),
        ("http://127.0.0.1:1", true),
        ("http://[::1]:1", true),
        ("http://nowhere.invalid:1", false),
    ] {
        let form = format!("server_url={url}&username=boss&password=pw");
        let dest = submit(&app, "/setup/media-server", &form).await;
        assert!(dest.contains("Could%20not%20reach"), "{dest}");
        assert_eq!(dest.contains("its%20own%20container"), hint, "{dest}");
    }
}

#[tokio::test]
async fn addresses_copied_from_the_browser_connect_and_leak_no_token() {
    let plex = serve_mock(Router::new().fallback(|req: Request| async move {
        let ok = req.uri().query().is_none()
            && req
                .headers()
                .get("x-plex-token")
                .is_some_and(|v| v == "plex-token");
        match req.uri().path() {
            "/identity" => Json(json!({"MediaContainer": {"machineIdentifier": "m"}})),
            "/status/sessions" if ok => Json(json!({"MediaContainer": {"size": 0}})),
            other => panic!("unexpected request to {other}"),
        }
    }))
    .await;
    for copied in [
        "",
        "/",
        "/web/index.html#!/media/abc",
        "/library/metadata/12?checkFiles=1&X-Plex-Token=plex-token",
        "/?X-Plex-Token=plex-token",
    ] {
        let (db, engine) = app_with(&[]);
        let app = build_router(AppState::new(db.clone(), engine, false));
        let url = format!("{plex}{copied}");
        let url = url.replace('&', "%26").replace('#', "%23");
        let form = format!("name=Plex&kind=plex&enabled=1&api_key=plex-token&url={url}");
        let dest = submit(&app, "/api/v1/servers/upsert", &form).await;
        assert!(dest.contains("Connected%20to"), "{copied}: {dest}");
        assert!(!dest.contains("plex-token"), "{dest}");
        assert_eq!(db.list_servers().unwrap()[0].url, plex, "{copied}");
    }
}

#[tokio::test]
async fn an_unreachable_plex_server_is_not_blamed_on_the_token() {
    let (db, engine) = app_with(&[("http://127.0.0.1:1", ServerKind::Plex)]);
    let server = db.list_servers().unwrap().remove(0);
    let err = format!(
        "{:#}",
        engine.poll_server_sessions(&server).await.unwrap_err()
    );
    assert!(err.starts_with("No connection to http://127.0.0.1:1, so the token was not checked"));
}

#[tokio::test]
async fn stopping_a_plex_stream_follows_the_documented_command() {
    let url = serve_mock(Router::new().route(
        "/status/sessions/terminate",
        post(|headers: HeaderMap, uri: axum::http::Uri| async move {
            let query = uri.query().unwrap();
            if headers["x-plex-token"] != "key" || query.contains("sessionId=no-pass") {
                StatusCode::UNAUTHORIZED
            } else if query.contains("sessionId=live%2F1&reason=") {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            }
        }),
    ))
    .await;
    let (db, engine) = app_with(&[(&url, ServerKind::Plex)]);
    let server = db.list_servers().unwrap().remove(0);
    let app = build_router(AppState::new(db, engine, false));
    for (session, expected) in [
        ("live%2F1", "Sent%20stream%20stop"),
        ("no-pass", "account%20that%20owns%20the%20server"),
        ("gone", "already%20ended"),
    ] {
        let form = format!("server_id={}&session_id={session}", server.id);
        let dest = submit(&app, "/api/v1/streams/stop", &form).await;
        assert!(dest.contains(expected), "{session}: {dest}");
    }
}

#[tokio::test]
async fn days_and_times_follow_the_chosen_time_zone() {
    let db = Database::open_in_memory().unwrap();
    let at = |text: &str| text.parse::<chrono::DateTime<chrono::Utc>>().unwrap();
    for (key, started) in [
        // 23:30 on 30 November in Denver, which is already December in UTC.
        ("late", "2020-12-01T06:30:00Z"),
        ("midnight", "2020-12-01T07:00:00Z"),
        // Clocks went forward on 14 March 2021, so this day is 23 hours long.
        ("short-first", "2021-03-14T07:00:00Z"),
        ("short-last", "2021-03-15T05:59:59Z"),
        ("short-after", "2021-03-15T06:00:00Z"),
    ] {
        let mut s = history_session(key, at(started));
        s.user_id = "viewer".into();
        db.insert_playback_session(&s).unwrap();
    }
    db.create_initial_admin("admin", "StrongPass123!").unwrap();
    let app = build_router(AppState::new(
        db.clone(),
        TelemetryEngine::new(db.clone()),
        false,
    ));
    let count = async |query: &str| {
        let page = get_text(&app, &format!("/history?{query}")).await;
        let end = page.find(" matching sessions").unwrap();
        page[..end].rsplit('>').next().unwrap().to_owned()
    };
    assert_eq!(
        count("month=2020-11").await,
        "0",
        "UTC until a zone is chosen"
    );

    let bad = submit(&app, "/api/v1/time-zone", "time_zone=Mars%2FBase").await;
    assert!(bad.contains("Unknown%20time%20zone"), "{bad}");
    assert_eq!(db.time_zone(), chrono_tz::UTC);
    let ok = submit(&app, "/api/v1/time-zone", "time_zone=+america%2Fdenver+").await;
    assert!(ok.contains("America%2FDenver"), "{ok}");
    // A server-wide default never replaces a saved choice.
    db.set_default_time_zone(chrono_tz::Asia::Tokyo).unwrap();
    assert_eq!(db.time_zone(), chrono_tz::America::Denver);

    for (query, expected) in [
        ("month=2020-11", "1"),
        ("date=2020-11-30", "1"),
        ("date=2020-12-01", "1"),
        ("date=2021-03-14", "2"),
        ("date=2021-03-15", "1"),
    ] {
        assert_eq!(count(query).await, expected, "{query}");
    }
    let page = get_text(&app, "/history?date=2020-11-30").await;
    assert!(page.contains("2020-11-30 23:30") && page.contains("America/Denver"));
    assert!(
        get_text(&app, "/settings")
            .await
            .contains(r#"value="America/Denver""#)
    );

    // Charts agree with the filters they link to.
    let stats = db.overview_analytics(TimeRange::All).unwrap();
    let day = |text: &str| text.parse::<chrono::NaiveDate>().unwrap();
    let plays: Vec<_> = stats
        .daily_stacks
        .iter()
        .filter(|d| d.play_count > 0)
        .map(|d| (d.date, d.play_count))
        .collect();
    assert_eq!(plays[..1], [(day("2020-11-30"), 1)]);
    assert!(stats.hourly_clock_secs[23] > 0 && stats.hourly_clock_secs[6] == 0);
    let calendar: Vec<_> = stats
        .calendar_days
        .iter()
        .filter(|d| d.1 > 0)
        .map(|d| d.0)
        .collect();
    assert!(calendar.starts_with(&[day("2020-11-30"), day("2020-12-01")]));
    let user = db
        .user_detail_analytics_with_depth("viewer", TimeRange::All, 90)
        .unwrap()
        .unwrap();
    let lane = user
        .swimlane_days
        .iter()
        .find(|d| d.date == day("2020-11-30"));
    assert_eq!(lane.unwrap().segments[0].start_minute_of_day, 1410.0);
    assert_eq!(lane.unwrap().segments[0].started_label, "23:30");

    // Exports stay in UTC, and viewers cannot change the setting.
    let csv = get_text(&app, "/api/v1/export/history.csv").await;
    assert!(csv.contains("2020-12-01T06:30:00+00:00"));
    let token = db
        .create_media_sso_session("viewer", "viewer", false, "jellyfin")
        .unwrap();
    let strict = build_router(AppState::new(db.clone(), TelemetryEngine::new(db), true));
    let denied = strict
        .oneshot(
            Request::post("/api/v1/time-zone")
                .header("cookie", format!("octistat_session={token}"))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("time_zone=UTC"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
}

#[test]
fn time_zone_survives_a_restart_and_odd_midnights() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zone.db");
    let beirut = chrono_tz::Asia::Beirut;
    {
        let db = Database::open(&path).unwrap();
        db.set_default_time_zone(beirut).unwrap();
        assert_eq!(db.time_zone(), beirut);
    }
    let db = Database::open(&path).unwrap();
    assert_eq!(db.time_zone(), chrono_tz::UTC, "a default is not saved");
    db.set_time_zone(beirut).unwrap();
    drop(db);
    let db = Database::open(&path).unwrap();
    assert_eq!(db.time_zone(), beirut);

    // Midnight itself was skipped there on 28 March 2021. The session runs across the gap.
    let start = "2021-03-27T21:30:00Z".parse().unwrap();
    let mut s = history_session("gap", start);
    s.user_id = "viewer".into();
    s.ended_at = start + chrono::Duration::hours(1);
    db.insert_playback_session(&s).unwrap();
    let user = db
        .user_detail_analytics_with_depth("viewer", TimeRange::All, 90)
        .unwrap()
        .unwrap();
    let lanes: Vec<_> = user
        .swimlane_days
        .iter()
        .filter(|d| !d.segments.is_empty())
        .map(|d| (d.date.to_string(), d.segments[0].start_minute_of_day))
        .collect();
    assert_eq!(
        lanes,
        [("2021-03-28".into(), 60.0), ("2021-03-27".into(), 1410.0)]
    );
}
