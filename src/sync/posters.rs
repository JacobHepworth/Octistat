//! Movie and series posters, read from connected Jellyfin and Ferrofin servers. Octistat proxies
//! them so server addresses and API keys never reach the browser.

use axum::body::Bytes;

use super::*;

const FOUND_TTL: Duration = Duration::from_secs(24 * 3600);
/// Short, so posters appear soon after a server is connected or comes back online.
const MISSING_TTL: Duration = Duration::from_secs(60);
const MAX_CACHED: usize = 200;
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Poster {
    pub content_type: &'static str,
    pub bytes: Bytes,
}

#[derive(Default)]
pub(super) struct PosterCache(HashMap<(bool, String), (Instant, Option<Poster>)>);

impl PosterCache {
    fn get(&self, key: &(bool, String)) -> Option<Option<Poster>> {
        let (at, poster) = self.0.get(key)?;
        let ttl = if poster.is_some() {
            FOUND_TTL
        } else {
            MISSING_TTL
        };
        (at.elapsed() < ttl).then(|| poster.clone())
    }

    fn put(&mut self, key: (bool, String), poster: Option<Poster>) {
        if self.0.len() >= MAX_CACHED
            && let Some(oldest) = self
                .0
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone())
        {
            self.0.remove(&oldest);
        }
        self.0.insert(key, (Instant::now(), poster));
    }
}

/// Only raster formats: the image is served from Octistat's own origin, where SVG could run scripts.
fn image_type(raw: &str) -> Option<&'static str> {
    match raw.split(';').next()?.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/png" => Some("image/png"),
        "image/webp" => Some("image/webp"),
        "image/avif" => Some("image/avif"),
        "image/gif" => Some("image/gif"),
        _ => None,
    }
}

fn is_item_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

impl TelemetryEngine {
    /// The poster for a watched movie or series, or `None` when no server has one.
    pub async fn poster(&self, media_type: MediaType, title: &str) -> Result<Option<Poster>> {
        let is_series = media_type == MediaType::Episode;
        let Some(item_ids) = self.db.watched_item_ids(media_type, title, None)? else {
            return Ok(None);
        };
        let key = (is_series, title.to_lowercase());
        if let Some(cached) = self.posters.lock().await.get(&key) {
            return Ok(cached);
        }

        let item_ids: Vec<String> = item_ids
            .iter()
            .map(|id| normalize_uuid_str(id))
            .filter(|id| is_item_id(id))
            .collect();
        let mut found = None;
        for server in self.db.list_servers()? {
            if !server.enabled || server.is_plex() {
                continue;
            }
            match self
                .server_poster(&server, is_series, title, &item_ids)
                .await
            {
                Ok(Some(poster)) => {
                    found = Some(poster);
                    break;
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::debug!("Poster lookup failed on {}: {err:#}", server.name);
                }
            }
        }
        self.posters.lock().await.put(key, found.clone());
        Ok(found)
    }

    async fn server_poster(
        &self,
        server: &MediaServer,
        is_series: bool,
        title: &str,
        item_ids: &[String],
    ) -> Result<Option<Poster>> {
        if !item_ids.is_empty() {
            let items = self
                .poster_items(server, &[("Ids", &item_ids.join(","))])
                .await?;
            let keys: &[&str] = if is_series {
                &["SeriesId", "seriesId"]
            } else {
                &["Id", "id"]
            };
            let ids = items.iter().filter_map(|item| val_str(item, keys));
            if let Some(poster) = self.first_image(server, ids).await? {
                return Ok(Some(poster));
            }
        }

        // Plex and Tautulli history has no Jellyfin ID, and IDs change when files move.
        let kind = if is_series { "Series" } else { "Movie" };
        let items = self
            .poster_items(
                server,
                &[
                    ("SearchTerm", title),
                    ("IncludeItemTypes", kind),
                    ("Recursive", "true"),
                    ("Limit", "20"),
                ],
            )
            .await?;
        let wanted = title.trim().to_lowercase();
        let ids = items
            .iter()
            .filter(|item| {
                val_str(item, &["Name", "name"]).is_some_and(|n| n.trim().to_lowercase() == wanted)
            })
            .filter_map(|item| val_str(item, &["Id", "id"]));
        self.first_image(server, ids).await
    }

    async fn poster_items(
        &self,
        server: &MediaServer,
        query: &[(&str, &str)],
    ) -> Result<Vec<Value>> {
        let body: Value = self
            .http
            .get(format!("{}/Items", server.url.trim_end_matches('/')))
            .query(query)
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(extract_json_array(&body, &["Items", "items"])
            .unwrap_or_default()
            .to_vec())
    }

    async fn first_image(
        &self,
        server: &MediaServer,
        ids: impl Iterator<Item = String>,
    ) -> Result<Option<Poster>> {
        let mut tried = HashSet::new();
        for id in ids.map(|id| normalize_uuid_str(&id)) {
            if !is_item_id(&id) || !tried.insert(id.clone()) {
                continue;
            }
            if tried.len() > 3 {
                break;
            }
            if let Some(poster) = self.fetch_image(server, &id).await? {
                return Ok(Some(poster));
            }
        }
        Ok(None)
    }

    async fn fetch_image(&self, server: &MediaServer, id: &str) -> Result<Option<Poster>> {
        let base = server.url.trim_end_matches('/');
        let mut resp = self
            .http
            .get(format!("{base}/Items/{id}/Images/Primary"))
            .query(&[("maxWidth", "400"), ("quality", "90")])
            .header("X-Emby-Token", server.api_key.trim())
            .header("Authorization", Self::auth_header(&server.api_key))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let Some(content_type) = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(image_type)
        else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            if bytes.len() + chunk.len() > MAX_IMAGE_BYTES {
                return Ok(None);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok((!bytes.is_empty()).then(|| Poster {
            content_type,
            bytes: bytes.into(),
        }))
    }
}
