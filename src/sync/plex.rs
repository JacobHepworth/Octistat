//! Plex Media Server adapter. Converts `/status/sessions` into the recorder's session DTOs so
//! Plex streams share checkpointing, reconnect stitching and history with Jellyfin and Ferrofin.

use super::*;
use crate::ui::overview::url_enc;

const PRODUCT: &str = "Plex";
pub(super) const PLEX_TV: &str = "https://plex.tv";
const SETTING_PLEX_CLIENT: &str = "plex_client_id";

/// A sign-in at plex.tv that is waiting for somebody to confirm it. Keep `code` out of logs.
#[derive(Clone)]
pub struct PlexPin {
    pub id: i64,
    pub code: String,
}

/// Who signed in at plex.tv, and the machine identifiers of the servers they can use.
pub struct PlexAccount {
    id: String,
    pub username: String,
    /// Machine identifier, and whether this account owns the server.
    servers: Vec<(String, bool)>,
}

impl PlexAccount {
    /// Whether this account owns the server, or `None` without access to it.
    pub fn owns(&self, machine_id: &str) -> Option<bool> {
        self.servers
            .iter()
            .find(|(id, _)| id == machine_id)
            .map(|(_, owned)| *owned)
    }

    /// The ID that recorded streams and synced accounts of this server use. A server numbers its
    /// owner 1 and everybody else like plex.tv does.
    pub fn user_id(&self, server: &MediaServer, owned: bool) -> String {
        scoped_id(&server.id, if owned { "1" } else { &self.id })
    }
}

/// Plex numbers accounts, items and libraries per server (the owner is always account 1), so
/// every ID is scoped to its server before it reaches tables keyed by ID alone.
fn scoped_id(server_id: &str, raw: &str) -> String {
    format!("plex:{server_id}:{raw}")
}

fn library_id(server_id: &str, section: &str) -> String {
    scoped_id(server_id, &format!("lib:{section}"))
}

fn text(val: &Value, keys: &[&str]) -> Option<String> {
    val_str(val, keys).filter(|s| !s.trim().is_empty())
}

/// Prefers the entry Plex marks as selected, falling back to the first one.
fn pick<'a>(items: impl Iterator<Item = &'a Value> + Clone) -> Option<&'a Value> {
    items
        .clone()
        .find(|v| val_bool(v, &["selected"]) == Some(true))
        .or_else(|| items.clone().next())
}

fn children<'a>(val: Option<&'a Value>, key: &str) -> &'a [Value] {
    val.and_then(|v| v.get(key))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub(super) fn parse_sessions(server_id: &str, body: &Value) -> Result<Vec<ParsedSessionDto>> {
    let container = body
        .get("MediaContainer")
        .filter(|v| v.is_object())
        .context("Unexpected /status/sessions response (expected a Plex MediaContainer)")?;
    // Plex omits Metadata entirely when nobody is watching.
    let entries = children(Some(container), "Metadata");
    if entries.is_empty() && val_i64(container, &["size"]).unwrap_or(0) > 0 {
        anyhow::bail!("Plex reported active sessions without any session details");
    }
    Ok(entries
        .iter()
        .filter_map(|entry| parse_session(server_id, entry))
        .collect())
}

fn parse_session(server_id: &str, entry: &Value) -> Option<ParsedSessionDto> {
    let kind = text(entry, &["type"]).unwrap_or_default();
    if kind == "photo" {
        return None;
    }
    let session = entry.get("Session");
    let player = entry.get("Player");
    let user = entry.get("User");
    let transcode = entry.get("TranscodeSession").filter(|v| v.is_object());

    // Session.id is what the terminate endpoint expects. sessionKey still identifies the stream.
    let id = session
        .and_then(|s| text(s, &["id"]))
        .or_else(|| text(entry, &["sessionKey"]))?;
    let item_id = text(entry, &["ratingKey", "guid", "key"])?;

    let media = pick(children(Some(entry), "Media").iter());
    let part = pick(children(media, "Part").iter());
    let streams = children(part, "Stream");
    let stream_of = |stream_type: i64| {
        pick(
            streams
                .iter()
                .filter(move |s| val_i64(s, &["streamType"]) == Some(stream_type)),
        )
    };
    let (video, audio) = (stream_of(1), stream_of(2));

    let decision = |key: &str, stream: Option<&Value>| {
        transcode
            .and_then(|t| text(t, &[key]))
            .or_else(|| stream.and_then(|s| text(s, &["decision"])))
    };
    let video_decision = decision("videoDecision", video);
    let audio_decision = decision("audioDecision", audio);
    let is =
        |d: &Option<String>, want: &str| d.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(want));
    let play_method = if is(&video_decision, "transcode") || is(&audio_decision, "transcode") {
        "Transcode"
    } else if transcode.is_some() || is(&video_decision, "copy") || is(&audio_decision, "copy") {
        "DirectStream"
    } else {
        "DirectPlay"
    };

    // While converting, Media and Stream describe the output. TranscodeSession names the source.
    let codec = |source_key: &str, media_key: &str, stream: Option<&Value>| {
        transcode
            .and_then(|t| text(t, &[source_key]))
            .or_else(|| stream.and_then(|s| text(s, &["codec"])))
            .or_else(|| media.and_then(|m| text(m, &[media_key])))
    };
    let video_codec = codec("sourceVideoCodec", "videoCodec", video);
    let audio_codec = codec("sourceAudioCodec", "audioCodec", audio);
    let hdr = video.is_some_and(|v| {
        val_bool(v, &["DOVIPresent"]) == Some(true)
            || text(v, &["colorTrc"])
                .is_some_and(|c| matches!(c.as_str(), "smpte2084" | "arib-std-b67"))
    });

    let mut media_streams = Vec::new();
    for (stream_type, codec, stream) in
        [("Video", video_codec, video), ("Audio", audio_codec, audio)]
    {
        if codec.is_some() {
            media_streams.push(ParsedMediaStreamDto {
                stream_type: Some(stream_type.to_owned()),
                codec,
                width: stream.and_then(|s| val_i64(s, &["width"])),
                height: stream.and_then(|s| val_i64(s, &["height"])),
                video_range: (hdr && stream_type == "Video").then(|| "HDR".to_owned()),
                video_range_type: None,
                bit_rate: None,
            });
        }
    }

    let is_live = val_bool(entry, &["live"]) == Some(true);
    // Movies have no parents, and an extra's parent is the title it belongs to.
    let has_parents = matches!(kind.as_str(), "episode" | "track");
    let parent_text = |key: &str| has_parents.then(|| text(entry, &[key])).flatten();
    let parent_number = |key: &str| has_parents.then(|| val_i32(entry, &[key])).flatten();
    let millis_to_ticks = |key: &str| val_i64(entry, &[key]).map(|ms| ms.saturating_mul(10_000));

    let item = ParsedNowPlayingDto {
        genres: item_genres(entry),
        id: scoped_id(server_id, &item_id),
        parent_id: text(entry, &["librarySectionID"]).map(|s| library_id(server_id, &s)),
        name: text(entry, &["title"]),
        item_type: Some(if is_live { "livetv".to_owned() } else { kind }),
        series_name: parent_text("grandparentTitle"),
        season_name: parent_text("parentTitle"),
        parent_index_number: parent_number("parentIndex"),
        index_number: parent_number("index"),
        production_year: val_i32(entry, &["year"]),
        run_time_ticks: millis_to_ticks("duration"),
        container: media
            .and_then(|m| text(m, &["container"]))
            .or_else(|| part.and_then(|p| text(p, &["container"]))),
        bitrate: None,
        width: media.and_then(|m| val_i64(m, &["width"])),
        height: media.and_then(|m| {
            val_i64(m, &["height"]).or_else(|| {
                match text(m, &["videoResolution"])?.to_ascii_lowercase().as_str() {
                    "4k" => Some(2160),
                    "sd" => Some(480),
                    other => other.parse().ok(),
                }
            })
        }),
        media_streams,
    };

    Some(ParsedSessionDto {
        id,
        user_id: user
            .and_then(|u| text(u, &["id"]))
            .map(|id| scoped_id(server_id, &id)),
        user_name: user.and_then(|u| text(u, &["title"])),
        client: player
            .and_then(|p| text(p, &["product", "platform"]))
            .or_else(|| Some("Plex Client".to_owned())),
        device_name: player.and_then(|p| text(p, &["title", "device"])),
        remote_end_point: player.and_then(|p| text(p, &["address", "remotePublicAddress"])),
        position_ticks: millis_to_ticks("viewOffset"),
        is_paused: player
            .and_then(|p| text(p, &["state"]))
            .is_some_and(|s| s.eq_ignore_ascii_case("paused")),
        play_method: Some(play_method.to_owned()),
        // Plex already reports kbps, so this skips the bits-per-second guess used for Jellyfin.
        bitrate_kbps: media
            .and_then(|m| val_i64(m, &["bitrate"]))
            .filter(|b| *b > 0)
            .or_else(|| session.and_then(|s| val_i64(s, &["bandwidth"]))),
        item,
        transcode: transcode.map(|t| ParsedTranscodeDto {
            audio_codec: text(t, &["audioCodec"]),
            video_codec: text(t, &["videoCodec"]),
            bitrate: None,
            framerate: val_f64(t, &["speed"]).filter(|s| *s > 0.0),
            is_video_direct: Some(!is(&video_decision, "transcode")),
            is_audio_direct: Some(!is(&audio_decision, "transcode")),
        }),
        messages_unsupported: true,
    })
}

impl TelemetryEngine {
    /// Uses another address in place of plex.tv, for tests.
    pub fn with_plex_tv(mut self, url: &str) -> Self {
        self.plex_tv = url.into();
        self
    }

    /// The name plex.tv knows this installation by. Made up once.
    fn plex_client_id(&self) -> Result<String> {
        self.db
            .setting_or_insert(SETTING_PLEX_CLIENT, &uuid::Uuid::new_v4().to_string())
    }

    /// Sends a request to plex.tv. Errors leave out the address, because it can hold a PIN code.
    async fn plex_tv_json(
        &self,
        request: reqwest::RequestBuilder,
        token: Option<&str>,
    ) -> Result<Value> {
        let mut request = request
            .header("Accept", "application/json")
            .header("X-Plex-Client-Identifier", self.plex_client_id()?)
            .header("X-Plex-Product", "Octistat")
            .header("X-Plex-Version", env!("CARGO_PKG_VERSION"));
        if let Some(token) = token {
            let mut token = reqwest::header::HeaderValue::from_str(token)
                .map_err(|_| anyhow::anyhow!("plex.tv sent an unusable token"))?;
            token.set_sensitive(true);
            request = request.header("X-Plex-Token", token);
        }
        let response = request
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Unable to reach plex.tv")?;
        if !response.status().is_success() {
            anyhow::bail!("plex.tv answered with HTTP {}", response.status());
        }
        response
            .json()
            .await
            .map_err(|e| e.without_url())
            .context("Unexpected answer from plex.tv")
    }

    /// Starts a sign-in at plex.tv. Returns its PIN and the page to confirm it on, which sends
    /// the browser to `return_url` afterwards.
    pub async fn start_plex_sign_in(&self, return_url: &str) -> Result<(PlexPin, String)> {
        let request = self
            .http_direct
            .post(format!("{}/api/v2/pins", self.plex_tv))
            .query(&[("strong", "true")]);
        let body = self.plex_tv_json(request, None).await?;
        let pin = PlexPin {
            id: val_i64(&body, &["id"]).context("plex.tv sent no PIN")?,
            code: text(&body, &["code"]).context("plex.tv sent no PIN")?,
        };
        let client = self.plex_client_id()?;
        let query = [
            ("clientID", client.as_str()),
            ("code", &pin.code),
            ("forwardUrl", return_url),
            ("context[device][product]", "Octistat"),
        ]
        .map(|(key, value)| format!("{}={}", url_enc(key), url_enc(value)))
        .join("&");
        Ok((pin, format!("https://app.plex.tv/auth#?{query}")))
    }

    /// The account that confirmed a PIN, or `None` while nobody has. Its token is used for these
    /// lookups only and never kept.
    pub async fn finish_plex_sign_in(&self, pin: &PlexPin) -> Result<Option<PlexAccount>> {
        let request = self
            .http_direct
            .get(format!("{}/api/v2/pins/{}", self.plex_tv, pin.id))
            .query(&[("code", &pin.code)]);
        let claimed = self.plex_tv_json(request, None).await?;
        let Some(token) = text(&claimed, &["authToken"]) else {
            return Ok(None);
        };
        let get = |path: &str| self.http_direct.get(format!("{}{path}", self.plex_tv));
        let user = self.plex_tv_json(get("/api/v2/user"), Some(&token)).await?;
        let resources = self
            .plex_tv_json(
                get("/api/v2/resources").query(&[("includeHttps", "1")]),
                Some(&token),
            )
            .await?;
        let servers = resources
            .as_array()
            .context("Unexpected list of servers from plex.tv")?
            .iter()
            .filter(|r| {
                text(r, &["provides"]).is_some_and(|p| p.split(',').any(|p| p.trim() == "server"))
            })
            .filter_map(|r| {
                Some((
                    text(r, &["clientIdentifier"])?,
                    val_bool(r, &["owned"]) == Some(true),
                ))
            })
            .collect();
        Ok(Some(PlexAccount {
            id: text(&user, &["id"]).context("plex.tv named no account")?,
            username: text(&user, &["username", "title"]).unwrap_or_else(|| "Plex user".to_owned()),
            servers,
        }))
    }

    fn plex_get(&self, server: &MediaServer, path: &str) -> reqwest::RequestBuilder {
        self.plex_request(reqwest::Method::GET, server, path)
    }

    fn plex_request(
        &self,
        method: reqwest::Method,
        server: &MediaServer,
        path: &str,
    ) -> reqwest::RequestBuilder {
        self.http
            .request(
                method,
                format!("{}{path}", server.url.trim_end_matches('/')),
            )
            .header("Accept", "application/json")
            .header("X-Plex-Token", server.api_key.trim())
            .header("X-Plex-Client-Identifier", "octistat-01")
            .header("X-Plex-Product", "Octistat")
            .header("X-Plex-Version", env!("CARGO_PKG_VERSION"))
    }

    async fn plex_json(&self, server: &MediaServer, path: &str) -> Result<Value> {
        self.plex_get(server, path)
            .send()
            .await
            .map_err(|err| {
                let reason = if err.is_connect() {
                    format!(
                        "No connection to {}, so the token was not checked. Check the address, and that a firewall lets Octistat reach it",
                        server.url
                    )
                } else {
                    format!("Failed connecting to Plex at {path}")
                };
                anyhow::Error::new(err.without_url()).context(reason)
            })?
            .error_for_status()
            .with_context(|| format!("HTTP error from Plex at {path}"))?
            .json()
            .await
            .with_context(|| format!("Failed to decode Plex JSON from {path}"))
    }

    /// Identifies a Plex server without sending any credentials. Returns `(product, version, id)`.
    pub async fn probe_plex(&self, url: &str) -> Result<(String, String, Option<String>)> {
        let body: Value = self
            .http
            .get(format!("{}/identity", url.trim().trim_end_matches('/')))
            .header("Accept", "application/json")
            .send()
            .await
            .context("Unable to reach Plex /identity")?
            .error_for_status()
            .context("HTTP error from Plex /identity")?
            .json()
            .await
            .context("Invalid JSON from Plex /identity")?;
        let info = body.get("MediaContainer").unwrap_or(&Value::Null);
        let id = text(info, &["machineIdentifier"]).context("This is not a Plex Media Server")?;
        let version = text(info, &["version"]).unwrap_or_else(|| "unknown".to_owned());
        Ok((PRODUCT.to_owned(), version, Some(id)))
    }

    pub(super) async fn fetch_plex_sessions(
        &self,
        server: &MediaServer,
    ) -> Result<Vec<ParsedSessionDto>> {
        parse_sessions(
            &server.id,
            &self.plex_json(server, "/status/sessions").await?,
        )
    }

    pub(super) async fn sync_plex_metadata(&self, server: &MediaServer) -> Result<(usize, usize)> {
        let accounts = self.plex_json(server, "/accounts").await?;
        let mut users = 0;
        for account in children(accounts.get("MediaContainer"), "Account") {
            // Account 0 is an unnamed placeholder.
            let (Some(id), Some(name)) = (text(account, &["id"]), text(account, &["name"])) else {
                continue;
            };
            self.db.upsert_user(&TrackedUser {
                user_id: scoped_id(&server.id, &id),
                server_id: server.id.clone(),
                username: name,
                friendly_name: None,
                email: None,
                origin: "plex".to_owned(),
                is_current_server_user: true,
                is_admin: id == "1",
                is_active: true,
                merged_into: None,
                created_at: Utc::now(),
                last_seen_at: None,
                is_demo: false,
            })?;
            users += 1;
        }

        let sections = self.plex_json(server, "/library/sections").await?;
        let mut libraries = 0;
        for section in children(sections.get("MediaContainer"), "Directory") {
            let (Some(key), Some(name)) = (text(section, &["key"]), text(section, &["title"]))
            else {
                continue;
            };
            // Count playable items, so episodes and tracks rather than shows and artists.
            let (collection_type, item_type) = match text(section, &["type"]).as_deref() {
                Some("movie") => ("movies", "?type=1"),
                Some("show") => ("tvshows", "?type=4"),
                Some("artist") => ("music", "?type=10"),
                _ => ("mixed", ""),
            };
            let item_count = match self
                .plex_get(server, &format!("/library/sections/{key}/all{item_type}"))
                .header("X-Plex-Container-Start", "0")
                .header("X-Plex-Container-Size", "0")
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| val_i64(v.get("MediaContainer")?, &["totalSize", "size"]))
                    .unwrap_or(0),
                _ => 0,
            };
            self.db.upsert_library(&LibraryRecord {
                library_id: library_id(&server.id, &key),
                server_id: server.id.clone(),
                name,
                collection_type: collection_type.to_owned(),
                item_count,
                total_runtime_secs: 0,
                total_size_bytes: 0,
                is_demo: false,
            })?;
            libraries += 1;
        }
        Ok((users, libraries))
    }

    /// Looks up genres for scoped item IDs. Episodes and tracks also return their show or artist.
    pub(super) async fn fetch_plex_genres(
        &self,
        server: &MediaServer,
        ids: &[String],
    ) -> Result<Vec<GenreLookup>> {
        let prefix = scoped_id(&server.id, "");
        // Live TV can use a non-numeric key that has no library metadata.
        let keys: Vec<&str> = ids
            .iter()
            .filter_map(|id| id.strip_prefix(&prefix))
            .filter(|key| !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()))
            .collect();
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let resp = self
            .plex_get(server, &format!("/library/metadata/{}", keys.join(",")))
            .send()
            .await?;
        // Every requested item has since been removed from the library.
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        let body: Value = resp.error_for_status()?.json().await?;
        Ok(children(body.get("MediaContainer"), "Metadata")
            .iter()
            .filter_map(|item| {
                Some(GenreLookup {
                    id: scoped_id(&server.id, &text(item, &["ratingKey"])?),
                    genres: item_genres(item),
                    parent: text(item, &["grandparentRatingKey"])
                        .map(|key| scoped_id(&server.id, &key)),
                })
            })
            .collect())
    }

    pub(super) async fn stop_plex_stream(
        &self,
        server: &MediaServer,
        session_id: &str,
    ) -> Result<()> {
        let response = self
            .plex_request(reqwest::Method::POST, server, "/status/sessions/terminate")
            .query(&[
                ("sessionId", session_id),
                ("reason", "Stopped by the server administrator"),
            ])
            .send()
            .await
            .map_err(|err| err.without_url())
            .context("Unable to reach Plex")?;
        // Plex gives each of these statuses its own meaning for this command.
        match response.status() {
            status if status.is_success() => {}
            reqwest::StatusCode::UNAUTHORIZED => anyhow::bail!(
                "Plex refused. The account that owns the server needs Plex Pass, and Octistat needs that account's token. A viewer's Plex Pass does not count"
            ),
            reqwest::StatusCode::NOT_FOUND => {
                anyhow::bail!("This stream has already ended, or Plex gave it a new ID. Try again")
            }
            status => anyhow::bail!("Plex answered with HTTP {status}"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse_one(entry: Value) -> ParsedSessionDto {
        let body = json!({"MediaContainer": {"size": 1, "Metadata": [entry]}});
        parse_sessions("srv", &body).unwrap().remove(0)
    }

    #[test]
    fn idle_and_malformed_responses_are_distinguished() {
        assert!(
            parse_sessions("srv", &json!({"MediaContainer": {"size": 0}}))
                .unwrap()
                .is_empty()
        );
        assert!(parse_sessions("srv", &json!({"MediaContainer": {"size": 2}})).is_err());
        assert!(parse_sessions("srv", &json!([])).is_err());
    }

    #[test]
    fn direct_stream_live_tv_and_track_details() {
        let remux = parse_one(json!({
            "type": "movie", "ratingKey": "7", "sessionKey": "3", "title": "Film",
            "TranscodeSession": {"videoDecision": "copy", "audioDecision": "copy", "speed": 0.0},
            "Media": [{"bitrate": 120000, "videoResolution": "4k", "videoCodec": "hevc"}]
        }));
        assert_eq!(remux.id, "3");
        assert_eq!(remux.play_method.as_deref(), Some("DirectStream"));
        assert_eq!(remux.bitrate_kbps, Some(120_000));
        assert_eq!(remux.item.height, Some(2160));
        assert_eq!(remux.transcode.unwrap().framerate, None);

        let live = parse_one(json!({
            "type": "episode", "live": "1", "key": "/livetv/sessions/abc",
            "Session": {"id": "s"}, "title": "News"
        }));
        assert_eq!(live.item.item_type.as_deref(), Some("livetv"));
        assert_eq!(live.play_method.as_deref(), Some("DirectPlay"));

        let track = parse_one(json!({
            "type": "track", "ratingKey": 9, "Session": {"id": "s"}, "title": "Song",
            "grandparentTitle": "Artist", "Media": [{"bitrate": 96, "audioCodec": "opus"}]
        }));
        assert_eq!(track.item.series_name.as_deref(), Some("Artist"));
        assert_eq!(track.bitrate_kbps, Some(96));
        assert_eq!(track.item.media_streams.len(), 1);
    }
}
