use anyhow::Result;
use chrono::{Datelike, Duration, TimeZone, Timelike, Utc};

use crate::db::Database;
use crate::models::{
    ActiveStream, LibraryRecord, MediaItemRecord, MediaType, NewPlaybackSession, PlayMethod,
    TrackedUser,
};
use crate::sync::TelemetryEngine;

pub fn seed_demo_data(db: &Database, engine: Option<&TelemetryEngine>) -> Result<usize> {
    let now = Utc::now();

    // 5 canonical current Ferrofin users + 2 unmatched legacy imported profiles (Plex/Tautulli + old Jellystat)
    // so the User Identity Matcher UI can also be demonstrated immediately!
    let users = vec![
        TrackedUser {
            user_id: "demo:usr_jacob".to_string(),
            server_id: "demo_ferrofin".to_string(),
            username: "jacob".to_string(),
            friendly_name: Some("Jacob".to_string()),
            email: Some("jacob@homelab.local".to_string()),
            origin: "ferrofin".to_string(),
            is_current_server_user: true,
            is_admin: true,
            is_active: true,
            merged_into: None,
            created_at: now - Duration::days(400),
            last_seen_at: Some(now - Duration::minutes(18)),
            is_demo: true,
        },
        TrackedUser {
            user_id: "demo:usr_elena".to_string(),
            server_id: "demo_ferrofin".to_string(),
            username: "elena".to_string(),
            friendly_name: Some("Elena".to_string()),
            email: None,
            origin: "ferrofin".to_string(),
            is_current_server_user: true,
            is_admin: false,
            is_active: true,
            merged_into: None,
            created_at: now - Duration::days(320),
            last_seen_at: Some(now - Duration::hours(2)),
            is_demo: true,
        },
        TrackedUser {
            user_id: "demo:usr_marcus".to_string(),
            server_id: "demo_ferrofin".to_string(),
            username: "marcus".to_string(),
            friendly_name: Some("Marcus".to_string()),
            email: None,
            origin: "ferrofin".to_string(),
            is_current_server_user: true,
            is_admin: false,
            is_active: true,
            merged_into: None,
            created_at: now - Duration::days(280),
            last_seen_at: Some(now - Duration::hours(5)),
            is_demo: true,
        },
        TrackedUser {
            user_id: "demo:usr_sophia".to_string(),
            server_id: "demo_ferrofin".to_string(),
            username: "sophia".to_string(),
            friendly_name: Some("Sophia".to_string()),
            email: None,
            origin: "ferrofin".to_string(),
            is_current_server_user: true,
            is_admin: false,
            is_active: true,
            merged_into: None,
            created_at: now - Duration::days(210),
            last_seen_at: Some(now - Duration::hours(9)),
            is_demo: true,
        },
        TrackedUser {
            user_id: "demo:usr_liam".to_string(),
            server_id: "demo_ferrofin".to_string(),
            username: "liam".to_string(),
            friendly_name: Some("Liam".to_string()),
            email: None,
            origin: "ferrofin".to_string(),
            is_current_server_user: true,
            is_admin: false,
            is_active: true,
            merged_into: None,
            created_at: now - Duration::days(180),
            last_seen_at: Some(now - Duration::days(1)),
            is_demo: true,
        },
        // Unmatched Plex/Tautulli legacy user (auto-suggested to match -> "jacob"!)
        TrackedUser {
            user_id: "demo:tautulli_99102".to_string(),
            server_id: "plex_tautulli".to_string(),
            username: "jacob_plex".to_string(),
            friendly_name: Some("Jacob (Old Plex)".to_string()),
            email: Some("jacob@homelab.local".to_string()),
            origin: "tautulli_plex".to_string(),
            is_current_server_user: false,
            is_admin: true,
            is_active: true,
            merged_into: None,
            created_at: now - Duration::days(600),
            last_seen_at: Some(now - Duration::days(45)),
            is_demo: true,
        },
        // Unmatched Jellystat legacy user (auto-suggested to match -> "elena"!)
        TrackedUser {
            user_id: "demo:jstat_elena_old".to_string(),
            server_id: "jellystat_v1".to_string(),
            username: "elena_jf".to_string(),
            friendly_name: None,
            email: None,
            origin: "jellystat".to_string(),
            is_current_server_user: false,
            is_admin: false,
            is_active: true,
            merged_into: None,
            created_at: now - Duration::days(420),
            last_seen_at: Some(now - Duration::days(32)),
            is_demo: true,
        },
    ];

    let libraries = vec![
        LibraryRecord {
            library_id: "demo:lib_movies_4k".to_string(),
            server_id: "demo_ferrofin".to_string(),
            name: "Cinema 4K & Remux".to_string(),
            collection_type: "movies".to_string(),
            item_count: 642,
            total_runtime_secs: 642 * 7100,
            total_size_bytes: 18_400_000_000_000,
            is_demo: true,
        },
        LibraryRecord {
            library_id: "demo:lib_tv".to_string(),
            server_id: "demo_ferrofin".to_string(),
            name: "TV Series".to_string(),
            collection_type: "tvshows".to_string(),
            item_count: 4_280,
            total_runtime_secs: 4_280 * 2800,
            total_size_bytes: 11_200_000_000_000,
            is_demo: true,
        },
        LibraryRecord {
            library_id: "demo:lib_anime".to_string(),
            server_id: "demo_ferrofin".to_string(),
            name: "Anime & Animation".to_string(),
            collection_type: "tvshows".to_string(),
            item_count: 1_940,
            total_runtime_secs: 1_940 * 1440,
            total_size_bytes: 3_150_000_000_000,
            is_demo: true,
        },
        LibraryRecord {
            library_id: "demo:lib_flac".to_string(),
            server_id: "demo_ferrofin".to_string(),
            name: "Lossless Music (FLAC)".to_string(),
            collection_type: "music".to_string(),
            item_count: 14_820,
            total_runtime_secs: 14_820 * 235,
            total_size_bytes: 620_000_000_000,
            is_demo: true,
        },
    ];

    let movies = [
        ("Dune: Part Two", 9960, "hevc", "truehd", "4K HDR", 48_500),
        ("Oppenheimer", 10800, "hevc", "dts", "4K HDR", 54_000),
        (
            "Blade Runner 2049",
            9780,
            "hevc",
            "truehd",
            "4K HDR",
            51_200,
        ),
        ("Interstellar", 10140, "av1", "eac3", "4K HDR", 26_400),
        ("Arrival", 6960, "hevc", "dts", "4K", 31_000),
        ("The Batman", 10560, "hevc", "truehd", "4K HDR", 44_800),
        ("Civil War", 6540, "av1", "eac3", "1080p", 12_800),
        ("Alien: Romulus", 7140, "hevc", "eac3", "4K HDR", 34_200),
        (
            "Spider-Man: Across the Spider-Verse",
            8400,
            "av1",
            "eac3",
            "4K HDR",
            24_900,
        ),
        ("The Zone of Interest", 6300, "h264", "aac", "1080p", 9_600),
    ];

    let shows = [
        (
            "Severance",
            "demo:lib_tv",
            2,
            &[
                "Hello, Ms. Cobel",
                "Goodbye, Mrs. Selvig",
                "Who Is Alive?",
                "Woe's Hollow",
                "Trojan's Horse",
                "Attila",
            ][..],
            3120,
            "hevc",
            "4K HDR",
            22_400,
        ),
        (
            "Silo",
            "demo:lib_tv",
            2,
            &[
                "The Engineer",
                "Order",
                "Solo",
                "The Harmonium",
                "Descent",
                "Barricades",
            ][..],
            2940,
            "hevc",
            "4K HDR",
            19_800,
        ),
        (
            "Andor",
            "demo:lib_tv",
            1,
            &[
                "Kassa",
                "That Would Be Me",
                "Reckoning",
                "Aldhani",
                "The Axe Forgets",
                "The Eye",
            ][..],
            2760,
            "av1",
            "4K HDR",
            16_500,
        ),
        (
            "The Bear",
            "demo:lib_tv",
            3,
            &["Tomorrow", "Next", "Doors", "Violet", "Children", "Napkins"][..],
            1980,
            "h264",
            "1080p",
            8_900,
        ),
        (
            "Shogun",
            "demo:lib_tv",
            1,
            &[
                "Anjin",
                "Servants of Two Masters",
                "Tomorrow is Tomorrow",
                "The Eightfold Fence",
                "Broken to the Fist",
            ][..],
            3540,
            "hevc",
            "4K HDR",
            24_100,
        ),
        (
            "Frieren: Beyond Journey's End",
            "demo:lib_anime",
            1,
            &[
                "The Journey's End",
                "It Didn't Have to Be Magic",
                "Killing Magic",
                "The Land Where Souls Rest",
                "Phantoms of the Dead",
            ][..],
            1440,
            "av1",
            "1080p",
            6_400,
        ),
    ];

    let albums = [
        (
            "Daft Punk",
            "Random Access Memories",
            &[
                "Give Life Back to Music",
                "Giorgio by Moroder",
                "Instant Crush",
                "Touch",
                "Contact",
            ][..],
        ),
        (
            "Radiohead",
            "In Rainbows",
            &[
                "15 Step",
                "Bodysnatchers",
                "Nude",
                "Weird Fishes / Arpeggi",
                "Reckoner",
            ][..],
        ),
        (
            "Boards of Canada",
            "Music Has the Right to Children",
            &[
                "Wildlife Analysis",
                "An Eagle in Your Mind",
                "Roygbiv",
                "Turquoise Hexagon Sun",
            ][..],
        ),
    ];

    let user_profiles = [
        (
            "demo:usr_jacob",
            "Jacob",
            "Swiftfin",
            "Apple TV 4K (Theater)",
            20,
            "live_ferrofin",
        ),
        (
            "demo:usr_elena",
            "Elena",
            "Findroid",
            "Galaxy Tab S9 OLED",
            21,
            "live_ferrofin",
        ),
        (
            "demo:usr_marcus",
            "Marcus",
            "Jellyfin Media Player",
            "Windows HTPC",
            22,
            "live_ferrofin",
        ),
        (
            "demo:usr_sophia",
            "Sophia",
            "Ferrofin Web",
            "MacBook Pro M3",
            19,
            "live_ferrofin",
        ),
        (
            "demo:usr_liam",
            "Liam",
            "Roku Jellyfin",
            "Living Room Roku Ultra",
            18,
            "live_ferrofin",
        ),
        (
            "demo:tautulli_99102",
            "Jacob (Old Plex)",
            "Plex for Apple TV",
            "Apple TV 4K",
            21,
            "tautulli_db",
        ),
        (
            "demo:jstat_elena_old",
            "elena_jf",
            "Jellyfin Web",
            "iPad Pro",
            20,
            "jellystat_json",
        ),
    ];

    let mut sessions: Vec<NewPlaybackSession> = Vec::new();

    // Generate 150 days of rich, realistic multi-user watch patterns with natural circadian habits,
    // weekend spikes, evening concurrent overlaps, and multi-episode binge chains!
    let mut lcg: u64 = 0x57A7_F140_2026_CAFE;
    let mut next_rand = || -> u64 {
        lcg = lcg
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        lcg >> 32
    };

    let base_day = now.date_naive();
    for day_offset in (0..150).rev() {
        let day = base_day - Duration::days(day_offset);
        let is_weekend = matches!(day.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun);

        for (u_idx, (uid, uname, client, device, pref_hour, src_tag)) in
            user_profiles.iter().enumerate()
        {
            // Legacy accounts only active > 30 days ago; current Ferrofin accounts active through today
            if *src_tag == "tautulli_db" && day_offset < 38 {
                continue;
            }
            if *src_tag == "jellystat_json" && !(28..=120).contains(&day_offset) {
                continue;
            }
            if *src_tag == "live_ferrofin" && day_offset > 115 && u_idx > 2 {
                continue;
            }

            let activity_roll = next_rand() % 100;
            let threshold = if is_weekend { 78 } else { 58 };
            if activity_roll > threshold {
                continue;
            }

            let roll_kind = next_rand() % 100;
            if roll_kind < 52 {
                // Watch 1 to 4 TV episodes (creating realistic binge chains!)
                let show_idx = ((next_rand() as usize) + u_idx) % shows.len();
                let (show_name, lib_id, season_no, ep_titles, ep_rt, vcodec, res, br) =
                    shows[show_idx];
                let ep_count = if is_weekend && (next_rand() % 100 < 42) {
                    3 + (next_rand() as usize % 2)
                } else {
                    1 + (next_rand() as usize % 2)
                };

                let base_hr =
                    ((*pref_hour as i64) + ((next_rand() % 5) as i64 - 2)).clamp(9, 23) as u32;
                let base_min = (next_rand() % 50) as u32;
                let mut cursor =
                    Utc.from_utc_datetime(&day.and_hms_opt(base_hr, base_min, 0).unwrap());

                for e_step in 0..ep_count.min(ep_titles.len()) {
                    if cursor > now - Duration::minutes(5) {
                        break;
                    }
                    let ep_idx = ((day_offset as usize) + e_step) % ep_titles.len();
                    let ep_title = ep_titles[ep_idx];
                    let completion = if next_rand() % 100 < 88 {
                        94.0 + (next_rand() % 7) as f64
                    } else {
                        45.0 + (next_rand() % 35) as f64
                    };
                    let dur = ((ep_rt as f64) * (completion / 100.0)).round() as i64;
                    let paused = if next_rand() % 100 < 30 {
                        ((next_rand() % 240) + 25) as i64
                    } else {
                        0
                    };
                    let ended = cursor + Duration::seconds(dur + paused);
                    if ended > now {
                        break;
                    }

                    let pm = pick_play_method(u_idx, vcodec, next_rand());
                    let fp = format!(
                        "demo:{}:{}:{}:{}:{}",
                        uid,
                        show_name,
                        ep_idx,
                        cursor.timestamp(),
                        e_step
                    );

                    sessions.push(NewPlaybackSession {
                        fingerprint: fp,
                        server_id: "demo_ferrofin".to_string(),
                        user_id: (*uid).to_string(),
                        username: (*uname).to_string(),
                        item_id: format!("demo:ep:{show_idx}:{ep_idx}"),
                        library_id: Some(lib_id.to_string()),
                        media_type: MediaType::Episode,
                        item_name: ep_title.to_string(),
                        series_name: Some(show_name.to_string()),
                        season_name: Some(format!("Season {season_no}")),
                        season_number: Some(season_no),
                        episode_number: Some((ep_idx + 1) as i32),
                        started_at: cursor,
                        ended_at: ended,
                        duration_secs: dur,
                        paused_secs: paused,
                        runtime_secs: Some(ep_rt),
                        percent_complete: completion,
                        completed: completion >= 85.0,
                        play_method: pm,
                        client_name: (*client).to_string(),
                        device_name: (*device).to_string(),
                        platform: None,
                        ip_address: Some(if u_idx == 1 && next_rand() % 3 == 0 {
                            "174.52.19.88".to_string()
                        } else if u_idx == 3 && next_rand() % 4 == 0 {
                            "73.14.201.44".to_string()
                        } else {
                            format!("10.0.20.{}", 10 + u_idx * 7)
                        }),
                        video_codec: Some(vcodec.to_string()),
                        audio_codec: Some("eac3".to_string()),
                        target_video_codec: (pm == PlayMethod::Transcode)
                            .then(|| "h264".to_string()),
                        target_audio_codec: (pm == PlayMethod::Transcode)
                            .then(|| "aac".to_string()),
                        resolution: Some(res.to_string()),
                        container: Some("mkv".to_string()),
                        bitrate_kbps: Some(br),
                        source: (*src_tag).to_string(),
                        is_demo: true,
                    });

                    cursor = ended + Duration::minutes(2 + (next_rand() % 6) as i64);
                }
            } else if roll_kind < 82 {
                // Watch a Movie
                let m_idx = ((next_rand() as usize) + day_offset as usize) % movies.len();
                let (m_title, m_rt, vcodec, acodec, res, br) = movies[m_idx];
                let hr =
                    ((*pref_hour as i64) + ((next_rand() % 4) as i64 - 1)).clamp(12, 22) as u32;
                let min = (next_rand() % 55) as u32;
                let start = Utc.from_utc_datetime(&day.and_hms_opt(hr, min, 0).unwrap());
                let completion = if next_rand() % 100 < 82 {
                    95.0 + (next_rand() % 6) as f64
                } else {
                    38.0 + (next_rand() % 40) as f64
                };
                let dur = ((m_rt as f64) * (completion / 100.0)).round() as i64;
                let paused = ((next_rand() % 420) as i64) * i64::from(next_rand() % 3 == 0);
                let end = start + Duration::seconds(dur + paused);
                if end <= now {
                    let pm = pick_play_method(u_idx, vcodec, next_rand());
                    sessions.push(NewPlaybackSession {
                        fingerprint: format!("demo:mov:{uid}:{m_idx}:{}", start.timestamp()),
                        server_id: "demo_ferrofin".to_string(),
                        user_id: (*uid).to_string(),
                        username: (*uname).to_string(),
                        item_id: format!("demo:mov:{m_idx}"),
                        library_id: Some("demo:lib_movies_4k".to_string()),
                        media_type: MediaType::Movie,
                        item_name: m_title.to_string(),
                        series_name: None,
                        season_name: None,
                        season_number: None,
                        episode_number: None,
                        started_at: start,
                        ended_at: end,
                        duration_secs: dur,
                        paused_secs: paused,
                        runtime_secs: Some(m_rt),
                        percent_complete: completion,
                        completed: completion >= 85.0,
                        play_method: pm,
                        client_name: (*client).to_string(),
                        device_name: (*device).to_string(),
                        platform: None,
                        ip_address: Some(if u_idx == 1 && next_rand() % 3 == 0 {
                            "174.52.19.88".to_string()
                        } else if u_idx == 3 && next_rand() % 4 == 0 {
                            "73.14.201.44".to_string()
                        } else {
                            format!("10.0.20.{}", 10 + u_idx * 7)
                        }),
                        video_codec: Some(vcodec.to_string()),
                        audio_codec: Some(acodec.to_string()),
                        target_video_codec: (pm == PlayMethod::Transcode)
                            .then(|| "h264".to_string()),
                        target_audio_codec: (pm == PlayMethod::Transcode)
                            .then(|| "aac".to_string()),
                        resolution: Some(res.to_string()),
                        container: Some("mkv".to_string()),
                        bitrate_kbps: Some(br),
                        source: (*src_tag).to_string(),
                        is_demo: true,
                    });
                }
            } else {
                // Afternoon / morning lossless FLAC album listening block
                let a_idx = (next_rand() as usize) % albums.len();
                let (artist, album, tracks) = albums[a_idx];
                let hr = (9 + (next_rand() % 8)) as u32;
                let mut cursor = Utc.from_utc_datetime(&day.and_hms_opt(hr, 15, 0).unwrap());
                for (t_idx, track_title) in tracks.iter().enumerate() {
                    let dur = 210 + ((next_rand() % 95) as i64);
                    let end = cursor + Duration::seconds(dur);
                    if end > now {
                        break;
                    }
                    sessions.push(NewPlaybackSession {
                        fingerprint: format!(
                            "demo:aud:{uid}:{a_idx}:{t_idx}:{}",
                            cursor.timestamp()
                        ),
                        server_id: "demo_ferrofin".to_string(),
                        user_id: (*uid).to_string(),
                        username: (*uname).to_string(),
                        item_id: format!("demo:aud:{a_idx}:{t_idx}"),
                        library_id: Some("demo:lib_flac".to_string()),
                        media_type: MediaType::Audio,
                        item_name: (*track_title).to_string(),
                        series_name: Some(artist.to_string()),
                        season_name: Some(album.to_string()),
                        season_number: Some(1),
                        episode_number: Some((t_idx + 1) as i32),
                        started_at: cursor,
                        ended_at: end,
                        duration_secs: dur,
                        paused_secs: 0,
                        runtime_secs: Some(dur),
                        percent_complete: 100.0,
                        completed: true,
                        play_method: PlayMethod::DirectPlay,
                        client_name: "Finamp".to_string(),
                        device_name: (*device).to_string(),
                        platform: None,
                        ip_address: Some(if u_idx == 1 && next_rand() % 3 == 0 {
                            "174.52.19.88".to_string()
                        } else if u_idx == 3 && next_rand() % 4 == 0 {
                            "73.14.201.44".to_string()
                        } else {
                            format!("10.0.20.{}", 10 + u_idx * 7)
                        }),
                        video_codec: None,
                        audio_codec: Some("flac".to_string()),
                        target_video_codec: None,
                        target_audio_codec: None,
                        resolution: Some("FLAC 24-bit".to_string()),
                        container: Some("flac".to_string()),
                        bitrate_kbps: Some(1_411),
                        source: (*src_tag).to_string(),
                        is_demo: true,
                    });
                    cursor = end + Duration::seconds(3);
                }
            }
        }
    }

    let mut catalog = std::collections::BTreeMap::new();
    for session in &sessions {
        catalog.entry(&session.item_id).or_insert_with(|| {
            let mut item = MediaItemRecord::from_session(session);
            item.genres = Some(
                match session.series_name.as_deref().unwrap_or(&session.item_name) {
                    "Severance" | "Silo" | "Blade Runner 2049" => "Science fiction|Mystery",
                    "Andor" | "Dune: Part Two" => "Adventure|Science fiction",
                    "Interstellar" | "Arrival" => "Science fiction|Drama",
                    "The Bear" => "Comedy|Drama",
                    "Frieren: Beyond Journey's End" => "Animation|Fantasy",
                    "The Batman" => "Crime|Action",
                    "Alien: Romulus" => "Horror|Science fiction",
                    "Spider-Man: Across the Spider-Verse" => "Animation|Action",
                    "Radiohead" => "Alternative rock",
                    "Daft Punk" | "Boards of Canada" => "Electronic",
                    "Civil War" => "Thriller",
                    _ => "History|Drama",
                }
                .to_owned(),
            );
            item
        });
    }
    let items: Vec<_> = catalog.into_values().collect();
    let (inserted, _) = db.batch_ingest(&users, &libraries, &items, &sessions)?;

    if let Some(eng) = engine {
        eng.set_demo_active_streams(vec![
            ActiveStream {
                session_key: "demo_live_1".to_string(),
                jellyfin_session_id: "demo_sess_1".to_string(),
                server_id: "demo_ferrofin".to_string(),
                server_kind: "Ferrofin".to_string(),
                user_id: "demo:usr_jacob".to_string(),
                username: "Jacob".to_string(),
                item_id: "demo:mov:0".to_string(),
                item_name: "Dune: Part Two".to_string(),
                series_name: None,
                episode_label: Some("2024 · Remux".to_string()),
                media_type: MediaType::Movie,
                play_method: PlayMethod::DirectPlay,
                is_paused: false,
                position_secs: 4_120,
                runtime_secs: 9_960,
                active_watch_secs: 4_120,
                paused_secs: 95,
                client_name: "Swiftfin".to_string(),
                device_name: "Apple TV 4K (Theater)".to_string(),
                ip_address: Some("10.0.20.10".to_string()),
                video_pipeline: "HEVC 10-bit (Direct)".to_string(),
                audio_pipeline: "TRUEHD 7.1 (Direct)".to_string(),
                resolution: "4K HDR".to_string(),
                bitrate_mbps: 48.5,
                transcode_speed: None,
                started_at: now - Duration::seconds(4_215),
                messages_unsupported: false,
            },
            ActiveStream {
                session_key: "demo_live_2".to_string(),
                jellyfin_session_id: "demo_sess_2".to_string(),
                server_id: "demo_ferrofin".to_string(),
                server_kind: "Ferrofin".to_string(),
                user_id: "demo:usr_sophia".to_string(),
                username: "Sophia".to_string(),
                item_id: "demo:ep:0:3".to_string(),
                item_name: "Woe's Hollow".to_string(),
                series_name: Some("Severance".to_string()),
                episode_label: Some("S02E04".to_string()),
                media_type: MediaType::Episode,
                play_method: PlayMethod::Transcode,
                is_paused: false,
                position_secs: 1_640,
                runtime_secs: 3_120,
                active_watch_secs: 1_640,
                paused_secs: 0,
                client_name: "Ferrofin Web".to_string(),
                device_name: "MacBook Pro M3".to_string(),
                ip_address: Some("10.0.20.31".to_string()),
                video_pipeline: "HEVC → H264".to_string(),
                audio_pipeline: "EAC3 → AAC".to_string(),
                resolution: "1080p".to_string(),
                bitrate_mbps: 12.4,
                transcode_speed: Some(3.8),
                started_at: now - Duration::seconds(1_640),
                messages_unsupported: false,
            },
            ActiveStream {
                session_key: "demo_live_3".to_string(),
                jellyfin_session_id: "demo_sess_3".to_string(),
                server_id: "demo_ferrofin".to_string(),
                server_kind: "Ferrofin".to_string(),
                user_id: "demo:usr_elena".to_string(),
                username: "Elena".to_string(),
                item_id: "demo:aud:0:1".to_string(),
                item_name: "Giorgio by Moroder".to_string(),
                series_name: Some("Daft Punk".to_string()),
                episode_label: Some("Random Access Memories".to_string()),
                media_type: MediaType::Audio,
                play_method: PlayMethod::DirectPlay,
                is_paused: false,
                position_secs: 318,
                runtime_secs: 544,
                active_watch_secs: 318,
                paused_secs: 0,
                client_name: "Finamp".to_string(),
                device_name: "Galaxy Tab S9 OLED".to_string(),
                ip_address: Some("10.0.20.17".to_string()),
                video_pipeline: "Audio Stream".to_string(),
                audio_pipeline: "FLAC 24-bit (Direct)".to_string(),
                resolution: "FLAC 24-bit".to_string(),
                bitrate_mbps: 1.4,
                transcode_speed: None,
                started_at: now - Duration::seconds(318),
                messages_unsupported: false,
            },
        ]);
    }

    let _ = now.hour();
    Ok(inserted)
}

fn pick_play_method(user_idx: usize, vcodec: &str, rand_val: u64) -> PlayMethod {
    if user_idx == 0 || user_idx == 2 {
        // Apple TV 4K / HTPC mostly DirectPlay
        if rand_val % 100 < 90 {
            PlayMethod::DirectPlay
        } else {
            PlayMethod::DirectStream
        }
    } else if user_idx == 3 || user_idx == 4 {
        // Web browser / Roku transcodes AV1 or TrueHD more often
        if vcodec == "av1" || rand_val % 100 < 34 {
            PlayMethod::Transcode
        } else if rand_val % 100 < 62 {
            PlayMethod::DirectStream
        } else {
            PlayMethod::DirectPlay
        }
    } else if rand_val % 100 < 76 {
        PlayMethod::DirectPlay
    } else if rand_val % 100 < 90 {
        PlayMethod::DirectStream
    } else {
        PlayMethod::Transcode
    }
}
