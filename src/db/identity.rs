use anyhow::{Result, bail};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use crate::db::{Database, parse_dt_opt};
use crate::models::{
    BatchIdentityChanges, IdentityPatchbayData, PatchbayColumn, PatchbayNode, TrackedUser,
    UserIdentityLink, UserMatchSuggestion,
};

impl Database {
    /// Lists all canonical users (not merged into another user), optionally filtered to current server users.
    pub fn list_canonical_users(&self) -> Result<Vec<TrackedUser>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "
                SELECT user_id, server_id, username, friendly_name, email, origin,
                       is_current_server_user, is_admin, is_active, merged_into,
                       created_at, last_seen_at, is_demo
                FROM users
                WHERE merged_into IS NULL
                ORDER BY is_current_server_user DESC, LOWER(COALESCE(NULLIF(friendly_name, ''), username)) ASC
                ",
            )?;
            let rows = stmt.query_map([], map_tracked_user)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Lists all users including merged/imported profiles.
    pub fn list_all_users(&self) -> Result<Vec<TrackedUser>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "
                SELECT user_id, server_id, username, friendly_name, email, origin,
                       is_current_server_user, is_admin, is_active, merged_into,
                       created_at, last_seen_at, is_demo
                FROM users
                ORDER BY is_current_server_user DESC, merged_into IS NOT NULL ASC, LOWER(username) ASC
                ",
            )?;
            let rows = stmt.query_map([], map_tracked_user)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Creates a manual local/current user profile (useful when matching imported Tautulli/Jellystat users
    /// before connecting a live Jellyfin/Ferrofin server, or creating household canonical profiles).
    pub fn create_current_user(
        &self,
        username: &str,
        friendly_name: Option<&str>,
        is_admin: bool,
    ) -> Result<TrackedUser> {
        let clean = username.trim();
        if clean.is_empty() {
            bail!("Username cannot be empty");
        }
        let user = TrackedUser {
            user_id: format!("local:{}", uuid::Uuid::new_v4().simple()),
            server_id: "local".to_string(),
            username: clean.to_string(),
            friendly_name: friendly_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            email: None,
            origin: "ferrofin".to_string(),
            is_current_server_user: true,
            is_admin,
            is_active: true,
            merged_into: None,
            created_at: Utc::now(),
            last_seen_at: None,
            is_demo: false,
        };
        self.upsert_user(&user)?;
        Ok(user)
    }

    /// Links/matches `source_user_id` (e.g. an imported Plex/Tautulli or Jellystat user) into `target_user_id`
    /// (a current Jellyfin/Ferrofin/canonical user). Reassigns all historical and future playback sessions
    /// from `source_user_id` (and any transitive aliases pointing to `source_user_id`) to `target_user_id`,
    /// while preserving `raw_user_id` and `raw_username` so the link can be undone cleanly at any time.
    pub fn link_user_identity(
        &self,
        source_user_id: &str,
        target_user_id: &str,
        matched_by: &str,
    ) -> Result<usize> {
        if source_user_id == target_user_id {
            bail!("Choose two different accounts");
        }

        self.with_conn(|conn| {
            let tx = conn.transaction()?;

            // Moving an already linked account: undo that link first so its own accounts move with it.
            let already_linked: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM user_identity_links WHERE source_user_id = ?1)",
                params![source_user_id],
                |r| r.get(0),
            )?;
            if already_linked {
                detach_user_tx(&tx, source_user_id)?;
            }

            // Resolve if target itself was merged into someone else (prevent chains!)
            let final_target_id: String = tx
                .query_row(
                    "SELECT COALESCE(merged_into, user_id) FROM users WHERE user_id = ?1",
                    params![target_user_id],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("Target user '{}' does not exist", target_user_id))?;

            if final_target_id == source_user_id {
                bail!("These accounts are already combined");
            }

            let target_display: String = tx.query_row(
                "SELECT COALESCE(NULLIF(friendly_name, ''), username) FROM users WHERE user_id = ?1",
                params![final_target_id],
                |r| r.get(0),
            )?;

            let (source_username, source_origin): (String, String) = tx
                .query_row(
                    "SELECT COALESCE(NULLIF(friendly_name, ''), username), origin FROM users WHERE user_id = ?1",
                    params![source_user_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .unwrap_or_else(|| (source_user_id.to_string(), "imported".to_string()));

            let now_str = Utc::now().to_rfc3339();

            // Upsert link for source_user_id -> final_target_id
            tx.execute(
                "
                INSERT INTO user_identity_links (
                    source_user_id, source_username, source_origin, target_user_id, matched_by, created_at, via_user_id
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULLIF(?7, ?4))
                ON CONFLICT(source_user_id) DO UPDATE SET
                    target_user_id = excluded.target_user_id,
                    matched_by = excluded.matched_by,
                    created_at = excluded.created_at,
                    via_user_id = excluded.via_user_id
                ",
                params![
                    source_user_id,
                    source_username,
                    source_origin,
                    final_target_id,
                    matched_by,
                    now_str,
                    target_user_id,
                ],
            )?;

            // Flatten any prior links that pointed to source_user_id so they point directly to final_target_id,
            // remembering the account they came through so unlinking can restore them
            tx.execute(
                "UPDATE user_identity_links SET via_user_id = COALESCE(via_user_id, target_user_id), target_user_id = ?2 WHERE target_user_id = ?1",
                params![source_user_id, final_target_id],
            )?;

            tx.execute(
                "UPDATE users SET merged_into = ?2 WHERE user_id = ?1 OR merged_into = ?1",
                params![source_user_id, final_target_id],
            )?;

            // Update all playback_sessions belonging to source_user_id (either by raw_user_id or current user_id)
            let updated = tx.execute(
                "
                UPDATE playback_sessions
                SET user_id = ?2,
                    username = ?3
                WHERE raw_user_id = ?1 OR user_id = ?1
                ",
                params![source_user_id, final_target_id, target_display],
            )?;

            // Refresh target user's last_seen_at
            tx.execute(
                "
                UPDATE users
                SET last_seen_at = (
                    SELECT MAX(ended_at) FROM playback_sessions WHERE user_id = ?1
                )
                WHERE user_id = ?1
                ",
                params![final_target_id],
            )?;

            tx.commit()?;
            Ok(updated)
        })
    }

    /// Unlinks a previously matched `source_user_id`, restoring its sessions back to its own independent profile.
    /// Accounts that were linked to it before it was merged come back with it.
    pub fn unlink_user_identity(&self, source_user_id: &str) -> Result<usize> {
        self.with_conn(|conn| {
            let tx = conn.transaction()?;

            let restored = detach_user_tx(&tx, source_user_id)?;
            tx.commit()?;
            Ok(restored)
        })
    }

    /// Lists all active user identity links with session counts.
    pub fn list_user_identity_links(&self) -> Result<Vec<UserIdentityLink>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "
                SELECT l.source_user_id,
                       l.source_username,
                       l.source_origin,
                       l.target_user_id,
                       COALESCE(NULLIF(tu.friendly_name, ''), tu.username, l.target_user_id) AS target_name,
                       l.matched_by,
                       (SELECT COUNT(*) FROM playback_sessions ps WHERE ps.raw_user_id = l.source_user_id) AS sess_cnt,
                       l.created_at,
                       COALESCE(l.via_user_id, l.target_user_id)
                FROM user_identity_links l
                LEFT JOIN users tu ON tu.user_id = l.target_user_id
                ORDER BY sess_cnt DESC, l.created_at DESC
                ",
            )?;
            let rows = stmt.query_map([], |row| {
                let dt_str: String = row.get(7)?;
                Ok(UserIdentityLink {
                    source_user_id: row.get(0)?,
                    source_username: row.get(1)?,
                    source_origin: row.get(2)?,
                    target_user_id: row.get(3)?,
                    target_username: row.get(4)?,
                    matched_by: row.get(5)?,
                    linked_sessions: row.get(6)?,
                    parent_user_id: row.get(8)?,
                    created_at: parse_dt_opt(&dt_str).unwrap_or_else(Utc::now),
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Lists identity links specifically pointing to `target_user_id`.
    pub fn list_links_for_target(&self, target_user_id: &str) -> Result<Vec<UserIdentityLink>> {
        let all = self.list_user_identity_links()?;
        Ok(all
            .into_iter()
            .filter(|l| l.target_user_id == target_user_id)
            .collect())
    }

    /// Generates smart matching suggestions comparing unmatched imported users (Plex/Tautulli, Jellystat, etc.)
    /// against current server / canonical users by exact handle, friendly name, normalized handle, or email prefix.
    pub fn suggest_user_matches(&self) -> Result<Vec<UserMatchSuggestion>> {
        let all_users = self.list_all_users()?;
        let session_stats = self.with_conn(|conn| {
            let mut map = std::collections::HashMap::<String, (i64, i64)>::new();
            let mut stmt = conn.prepare(
                "SELECT raw_user_id, COUNT(*), COALESCE(SUM(duration_secs), 0) FROM playback_sessions GROUP BY raw_user_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
            })?;
            for r in rows {
                let (uid, cnt, secs) = r?;
                map.insert(uid, (cnt, secs));
            }
            Ok(map)
        })?;

        // Candidate targets: users with merged_into == None AND (is_current_server_user OR origin in ferrofin/jellyfin/local/demo)
        let mut targets: Vec<&TrackedUser> = all_users
            .iter()
            .filter(|u| {
                u.merged_into.is_none()
                    && (u.is_current_server_user
                        || matches!(
                            u.origin.as_str(),
                            "ferrofin" | "jellyfin" | "plex" | "local" | "demo"
                        ))
            })
            .collect();

        // If the user hasn't synced a live server yet, any unmerged user can be a target for other unmerged users
        if targets.is_empty() {
            targets = all_users
                .iter()
                .filter(|u| u.merged_into.is_none())
                .collect();
        }

        let mut suggestions = Vec::new();
        for src in &all_users {
            if src.merged_into.is_some() || src.is_current_server_user {
                continue;
            }
            let (cnt, secs) = session_stats.get(&src.user_id).copied().unwrap_or((0, 0));

            let mut best: Option<(&TrackedUser, u8, String)> = None;
            for tgt in &targets {
                if tgt.user_id == src.user_id {
                    continue;
                }
                if let Some((score, reason)) = score_user_similarity(src, tgt)
                    && best.as_ref().is_none_or(|(_, b_score, _)| score > *b_score)
                {
                    best = Some((tgt, score, reason));
                }
            }

            suggestions.push(UserMatchSuggestion {
                source_user: src.clone(),
                source_session_count: cnt,
                source_watch_secs: secs,
                suggested_target_id: best.as_ref().map(|(t, _, _)| t.user_id.clone()),
                suggested_target_name: best.as_ref().map(|(t, _, _)| t.display_name().to_string()),
                match_reason: best.map(|(_, _, r)| r),
            });
        }

        suggestions.sort_by(|a, b| {
            b.suggested_target_id
                .is_some()
                .cmp(&a.suggested_target_id.is_some())
                .then_with(|| b.source_session_count.cmp(&a.source_session_count))
        });

        Ok(suggestions)
    }

    /// Automatically links all high-confidence matches (exact username / friendly_name / email prefix match)
    /// against current users. Returns `(users_matched, sessions_reassigned)`.
    pub fn auto_match_imported_users(&self) -> Result<(usize, usize)> {
        let suggestions = self.suggest_user_matches()?;
        let mut users_matched = 0usize;
        let mut sessions_reassigned = 0usize;

        for s in suggestions {
            if let (Some(target_id), Some(reason)) = (&s.suggested_target_id, &s.match_reason)
                && (reason.starts_with("Exact") || reason.starts_with("Normalized"))
                && let Ok(updated) =
                    self.link_user_identity(&s.source_user.user_id, target_id, "auto_username")
            {
                users_matched += 1;
                sessions_reassigned += updated;
            }
        }
        Ok((users_matched, sessions_reassigned))
    }

    /// Promotes an existing imported account into a Current Server / Canonical target account.
    pub fn promote_user_to_current(&self, user_id: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE users SET is_current_server_user = 1, merged_into = NULL WHERE user_id = ?1",
                params![user_id],
            )?;
            Ok(())
        })
    }

    /// Applies an entire batch of wire connections and disconnections from the visual drag-line GUI.
    pub fn apply_batch_identity_changes(
        &self,
        changes: &BatchIdentityChanges,
    ) -> Result<(usize, usize, usize)> {
        let mut unlinked_cnt = 0usize;
        let mut linked_cnt = 0usize;
        let mut sessions_affected = 0usize;

        for src_id in &changes.unlinks {
            let clean = src_id.trim();
            if !clean.is_empty() {
                sessions_affected += self.unlink_user_identity(clean)?;
                unlinked_cnt += 1;
            }
        }

        // Release every account being moved first, so the order of the new links doesn't matter.
        for pair in &changes.links {
            self.unlink_user_identity(pair.source_user_id.trim())?;
        }

        for pair in &changes.links {
            let src = pair.source_user_id.trim();
            let tgt = pair.target_user_id.trim();
            if !src.is_empty() && !tgt.is_empty() && src != tgt {
                sessions_affected += self.link_user_identity(src, tgt, "visual_patchbay")?;
                linked_cnt += 1;
            }
        }

        Ok((linked_cnt, unlinked_cnt, sessions_affected))
    }

    /// Builds the multi-column account matrix for the visual drag-line Identity Patchbay GUI.
    /// Each distinct import source / historical server appears as its own column of account rows,
    /// alongside the right-hand Current Users target column, with active links and smart suggestions.
    pub fn identity_patchbay_data(&self) -> Result<IdentityPatchbayData> {
        let all_users = self.list_all_users()?;
        let active_links = self.list_user_identity_links()?;
        let suggestions = self.suggest_user_matches()?;

        let suggestion_map: std::collections::HashMap<String, (Option<String>, Option<String>)> =
            suggestions
                .into_iter()
                .map(|s| {
                    (
                        s.source_user.user_id,
                        (s.suggested_target_id, s.match_reason),
                    )
                })
                .collect();

        let (raw_stats, unified_stats) = self.with_conn(|conn| {
            let mut r_map = std::collections::HashMap::<String, (i64, i64)>::new();
            let mut stmt = conn.prepare(
                "SELECT raw_user_id, COUNT(*), COALESCE(SUM(duration_secs), 0) FROM playback_sessions GROUP BY raw_user_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
            })?;
            for r in rows {
                let (uid, c, s) = r?;
                r_map.insert(uid, (c, s));
            }

            let mut u_map = std::collections::HashMap::<String, (i64, i64)>::new();
            let mut stmt2 = conn.prepare(
                "SELECT user_id, COUNT(*), COALESCE(SUM(duration_secs), 0) FROM playback_sessions GROUP BY user_id",
            )?;
            let rows2 = stmt2.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
            })?;
            for r in rows2 {
                let (uid, c, s) = r?;
                u_map.insert(uid, (c, s));
            }
            Ok((r_map, u_map))
        })?;

        // Count distinct server_ids per origin so multiple Jellystat or Tautulli imports get distinct column titles
        let mut server_ids_per_origin: std::collections::HashMap<
            String,
            std::collections::BTreeSet<String>,
        > = std::collections::HashMap::new();
        for u in &all_users {
            if !u.is_current_server_user {
                server_ids_per_origin
                    .entry(u.origin.clone())
                    .or_default()
                    .insert(u.server_id.clone());
            }
        }

        let mut import_groups: std::collections::BTreeMap<(u8, String, String), Vec<PatchbayNode>> =
            std::collections::BTreeMap::new();
        let mut target_nodes: Vec<PatchbayNode> = Vec::new();

        for u in all_users {
            let (raw_cnt, raw_secs) = raw_stats.get(&u.user_id).copied().unwrap_or((0, 0));
            let (uni_cnt, uni_secs) = unified_stats.get(&u.user_id).copied().unwrap_or((0, 0));
            let (sug_id, sug_reason) = suggestion_map
                .get(&u.user_id)
                .cloned()
                .unwrap_or((None, None));

            let node = PatchbayNode {
                user_id: u.user_id.clone(),
                display_name: u.display_name().to_string(),
                raw_username: u.username.clone(),
                origin_badge: u.origin_badge().to_string(),
                is_current_server_user: u.is_current_server_user,
                raw_session_count: raw_cnt,
                raw_watch_secs: raw_secs,
                unified_session_count: uni_cnt,
                unified_watch_secs: uni_secs,
                merged_into: u.merged_into.clone(),
                suggested_target_id: sug_id,
                suggestion_reason: sug_reason,
            };

            if u.is_current_server_user {
                target_nodes.push(node);
            } else {
                let multi_servers = server_ids_per_origin
                    .get(&u.origin)
                    .is_some_and(|set| set.len() > 1);
                let short_srv: String = u.server_id.chars().take(10).collect();
                let (order_rank, col_key, col_title) = match u.origin.as_str() {
                    "tautulli_plex" | "plex" | "tautulli" => (
                        1u8,
                        format!("tautulli:{}", u.server_id),
                        if multi_servers {
                            format!("Tautulli / Plex · {short_srv}")
                        } else {
                            "Tautulli / Plex Import".to_string()
                        },
                    ),
                    "jellystat" => (
                        2u8,
                        format!("jellystat:{}", u.server_id),
                        if multi_servers {
                            format!("Jellystat · {short_srv}")
                        } else {
                            "Jellystat Import".to_string()
                        },
                    ),
                    other => (
                        3u8,
                        format!("{other}:{}", u.server_id),
                        if multi_servers {
                            format!("{} · {short_srv}", u.origin_badge())
                        } else {
                            format!("{} Accounts", u.origin_badge())
                        },
                    ),
                };
                import_groups
                    .entry((order_rank, col_key, col_title))
                    .or_default()
                    .push(node);
            }
        }

        let mut columns = Vec::new();
        for ((rank, col_key, title), mut nodes) in import_groups {
            nodes.sort_by(|a, b| {
                b.raw_watch_secs.cmp(&a.raw_watch_secs).then_with(|| {
                    a.display_name
                        .to_lowercase()
                        .cmp(&b.display_name.to_lowercase())
                })
            });
            let total_plays: i64 = nodes.iter().map(|n| n.raw_session_count).sum();
            let badge_style = match rank {
                1 => "amber",
                2 => "violet",
                _ => "slate",
            }
            .to_string();
            columns.push(PatchbayColumn {
                column_id: col_key,
                title,
                subtitle: format!("{} accounts · {} plays", nodes.len(), total_plays),
                badge_style,
                is_target_column: false,
                nodes,
            });
        }

        target_nodes.sort_by(|a, b| {
            b.unified_watch_secs
                .cmp(&a.unified_watch_secs)
                .then_with(|| {
                    a.display_name
                        .to_lowercase()
                        .cmp(&b.display_name.to_lowercase())
                })
        });
        let independent = target_nodes
            .iter()
            .filter(|n| n.merged_into.is_none())
            .count();
        let target_plays: i64 = target_nodes.iter().map(|n| n.unified_session_count).sum();
        columns.push(PatchbayColumn {
            column_id: "current_targets".to_string(),
            title: "Current Server Users".to_string(),
            subtitle: format!(
                "{} canonical profiles · {} unified plays",
                independent, target_plays
            ),
            badge_style: "cyan".to_string(),
            is_target_column: true,
            nodes: target_nodes,
        });

        Ok(IdentityPatchbayData {
            columns,
            active_links,
        })
    }
}

/// Makes `user_id` independent again, along with every account linked through it.
fn detach_user_tx(conn: &Connection, user_id: &str) -> Result<usize> {
    conn.execute(
        "DELETE FROM user_identity_links WHERE source_user_id = ?1",
        params![user_id],
    )?;
    conn.execute(
        "UPDATE users SET merged_into = NULL WHERE user_id = ?1",
        params![user_id],
    )?;

    let display: String = conn
        .query_row(
            "SELECT COALESCE(NULLIF(friendly_name, ''), username) FROM users WHERE user_id = ?1",
            params![user_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| user_id.to_string());

    // `via_user_id` is the account a link was first made to, so the links form a tree.
    let linked: Vec<String> = conn
        .prepare(
            "
            WITH RECURSIVE linked(id) AS (
                SELECT source_user_id FROM user_identity_links WHERE via_user_id = ?1
                UNION
                SELECT l.source_user_id FROM user_identity_links l JOIN linked ON l.via_user_id = linked.id
            )
            SELECT id FROM linked
            ",
        )?
        .query_map(params![user_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;

    for id in &linked {
        conn.execute(
            "UPDATE user_identity_links SET target_user_id = ?2, via_user_id = NULLIF(via_user_id, ?2) WHERE source_user_id = ?1",
            params![id, user_id],
        )?;
        conn.execute(
            "UPDATE users SET merged_into = ?2 WHERE user_id = ?1",
            params![id, user_id],
        )?;
    }

    let mut restored = 0;
    for id in linked.iter().map(String::as_str).chain([user_id]) {
        restored += conn.execute(
            "UPDATE playback_sessions SET user_id = ?2, username = COALESCE(NULLIF(?3, ''), raw_username) WHERE raw_user_id = ?1",
            params![id, user_id, display],
        )?;
    }
    Ok(restored)
}

fn normalize_handle(s: &str) -> String {
    let lower = s.trim().to_ascii_lowercase();
    let stripped = lower
        .trim_end_matches("_plex")
        .trim_end_matches("-plex")
        .trim_end_matches("_jf")
        .trim_end_matches("_old")
        .trim_start_matches("plex_");
    stripped
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn score_user_similarity(src: &TrackedUser, tgt: &TrackedUser) -> Option<(u8, String)> {
    let src_u = src.username.trim().to_ascii_lowercase();
    let tgt_u = tgt.username.trim().to_ascii_lowercase();
    let src_f = src
        .friendly_name
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let tgt_f = tgt
        .friendly_name
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if !src_u.is_empty() && src_u == tgt_u {
        return Some((100, "Exact username match".to_string()));
    }
    if !src_f.is_empty() && (src_f == tgt_u || src_f == tgt_f) {
        return Some((95, "Exact friendly name match".to_string()));
    }
    if !tgt_f.is_empty() && src_u == tgt_f {
        return Some((95, "Exact display name match".to_string()));
    }

    if let Some(email) = &src.email
        && let Some((prefix, _)) = email.split_once('@')
    {
        let p = prefix.trim().to_ascii_lowercase();
        if !p.is_empty() && (p == tgt_u || p == tgt_f) {
            return Some((90, "Exact email handle match".to_string()));
        }
    }

    let norm_src_u = normalize_handle(&src.username);
    let norm_tgt_u = normalize_handle(&tgt.username);
    if norm_src_u.len() >= 3 && norm_src_u == norm_tgt_u {
        return Some((85, "Normalized handle match".to_string()));
    }

    let norm_src_f = normalize_handle(&src_f);
    let norm_tgt_f = normalize_handle(&tgt_f);
    if norm_src_f.len() >= 3 && (norm_src_f == norm_tgt_u || norm_src_f == norm_tgt_f) {
        return Some((82, "Normalized friendly name match".to_string()));
    }

    // Prefix / substring similarity (suggestion only, not auto-applied)
    if norm_src_u.len() >= 4
        && norm_tgt_u.len() >= 4
        && (norm_src_u.starts_with(&norm_tgt_u) || norm_tgt_u.starts_with(&norm_src_u))
    {
        return Some((65, "Similar handle prefix".to_string()));
    }

    None
}

pub(crate) fn map_tracked_user(row: &rusqlite::Row<'_>) -> rusqlite::Result<TrackedUser> {
    let created_str: String = row.get(10)?;
    let last_seen_str: Option<String> = row.get(11)?;
    Ok(TrackedUser {
        user_id: row.get(0)?,
        server_id: row.get(1)?,
        username: row.get(2)?,
        friendly_name: row.get(3)?,
        email: row.get(4)?,
        origin: row.get(5)?,
        is_current_server_user: row.get::<_, i64>(6)? != 0,
        is_admin: row.get::<_, i64>(7)? != 0,
        is_active: row.get::<_, i64>(8)? != 0,
        merged_into: row.get(9)?,
        created_at: parse_dt_opt(&created_str).unwrap_or_else(Utc::now),
        last_seen_at: last_seen_str.as_deref().and_then(parse_dt_opt),
        is_demo: row.get::<_, i64>(12)? != 0,
    })
}
