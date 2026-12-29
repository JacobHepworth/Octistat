use std::collections::BTreeMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{db::Database, models::PlaybackSession};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Preferences {
    pub total_secs: i64,
    pub tagged_secs: i64,
    pub genres: Vec<Share>,
    pub categories: Vec<Share>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Share {
    pub label: String,
    pub seconds: f64,
    pub percent: f64,
}

// Accept Jellyfin and Plex genre objects, JSON arrays, and delimited backup fields.
pub(crate) fn tags(value: &Value) -> Option<String> {
    let mut tags = BTreeMap::new();
    let mut add = |s: &str| {
        let text = s.trim().trim_matches('"').trim();
        if !text.is_empty() && !["null", "unknown", "n/a"].contains(&text.to_lowercase().as_str()) {
            tags.entry(text.to_lowercase())
                .or_insert_with(|| text.to_owned());
        }
    };
    let parsed;
    let value = if let Some(s) = value.as_str()
        && s.trim_start().starts_with('[')
    {
        parsed = serde_json::from_str::<Value>(s).ok()?;
        &parsed
    } else {
        value
    };
    match value {
        Value::Array(list) => {
            for v in list {
                if let Some(s) = v.as_str().or_else(|| {
                    ["Name", "name", "tag"]
                        .iter()
                        .find_map(|k| v.get(k)?.as_str())
                }) {
                    add(s)
                }
            }
        }
        Value::String(s) => {
            for part in s.trim_matches(['{', '}']).split([',', ';', '|']) {
                add(part)
            }
        }
        _ => (),
    }
    if tags.is_empty() {
        None
    } else {
        serde_json::to_string(&tags.into_values().collect::<Vec<_>>()).ok()
    }
}

type Totals = BTreeMap<String, (String, f64)>;
fn credit(map: &mut Totals, name: &str, seconds: f64) {
    map.entry(name.to_lowercase())
        .or_insert_with(|| (name.to_owned(), 0.))
        .1 += seconds;
}

fn rank(map: Totals, total: i64) -> Vec<Share> {
    let mut rows: Vec<_> = map
        .into_values()
        .map(|(label, seconds)| Share {
            label,
            seconds,
            percent: 100. * seconds / total.max(1) as f64,
        })
        .collect();
    rows.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
    rows
}

impl Database {
    pub(crate) fn preferences(&self, sessions: &[PlaybackSession]) -> Result<Preferences> {
        let mut items = BTreeMap::new();
        let mut categories = Totals::new();
        let mut total = 0;
        for s in sessions.iter().filter(|s| s.duration_secs > 0) {
            total += s.duration_secs;
            credit(
                &mut categories,
                s.media_type.label(),
                s.duration_secs as f64,
            );
            *items.entry((&s.server_id, &s.item_id)).or_insert(0i64) += s.duration_secs;
        }
        let mut genres = Totals::new();
        let mut tagged = 0;
        self.with_conn(|conn| {
            let mut query =
                conn.prepare("SELECT genres FROM item_genres WHERE server_id=?1 AND item_id=?2")?;
            for ((server, item), seconds) in items {
                let mut rows = query.query([server, item])?;
                if let Some(row) = rows.next()? {
                    let labels: Vec<String> = serde_json::from_str(&row.get::<_, String>(0)?)?;
                    if labels.is_empty() {
                        continue;
                    }
                    tagged += seconds;
                    for label in &labels {
                        credit(&mut genres, label, seconds as f64 / labels.len() as f64);
                    }
                }
            }
            Ok(())
        })?;
        Ok(Preferences {
            total_secs: total,
            tagged_secs: tagged,
            genres: rank(genres, total),
            categories: rank(categories, total),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalizes_metadata() {
        assert_eq!(
            tags(&serde_json::json!(["Drama"," drama ",{"Name":"Comedy"},{"tag":"Drama"}]))
                .unwrap(),
            r#"["Comedy","Drama"]"#
        );
        assert_eq!(
            tags(&serde_json::json!("Drama;Comedy|Drama")).unwrap(),
            r#"["Comedy","Drama"]"#
        );
        assert!(tags(&serde_json::json!("[]")).is_none());
    }
}
