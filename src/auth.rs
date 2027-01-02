use anyhow::{Result, bail};
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};
use axum::{
    extract::{Query, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{Html, IntoResponse, Redirect, Response},
};
use chrono::{Duration, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db::{Database, parse_dt_opt};
use crate::ui::overview::url_enc;
use crate::web::AppState;

pub const SESSION_COOKIE_NAME: &str = "octistat_session";
/// Ties a sign-in at plex.tv to the browser that started it.
pub const PLEX_COOKIE_NAME: &str = "octistat_plex";
pub const SETTING_ALLOW_VIEWER_LOGIN: &str = "allow_viewer_login";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthRole {
    Admin,
    Viewer,
}

impl AuthRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Viewer => "viewer",
        }
    }

    pub fn from_db(s: &str) -> Self {
        if s.eq_ignore_ascii_case("viewer") {
            Self::Viewer
        } else {
            Self::Admin
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthPrincipal {
    pub username: String,
    pub role: AuthRole,
    pub scoped_user_id: Option<String>,
    pub auth_provider: String,
    /// The account that signed in, before combining.
    pub account_user_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiTokenRecord {
    pub id: i64,
    pub label: String,
    pub token_prefix: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

pub fn hash_password(plain: &str) -> Result<String> {
    if plain.len() < crate::security::MIN_PASSWORD_LEN {
        bail!(
            "Password must be at least {} characters",
            crate::security::MIN_PASSWORD_LEN
        );
    }
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();
    let hash = argon2
        .hash_password(plain.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("Password hashing failed: {e}"))?
        .to_string();
    Ok(hash)
}

pub fn verify_password(plain: &str, phc_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(plain.as_bytes(), &parsed)
        .is_ok()
}

fn hash_token(raw_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw_token.as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) fn generate_random_token(prefix: &str) -> String {
    let u1 = uuid::Uuid::new_v4().simple().to_string();
    let u2 = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}_{u1}{u2}")
}

fn url_decode_simple(raw: &str) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let src = raw.as_bytes();
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'%'
            && i + 2 < src.len()
            && let Ok(hex_str) = std::str::from_utf8(&src[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex_str, 16)
        {
            bytes.push(b);
            i += 3;
            continue;
        }
        bytes.push(src[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Servers that finish `/setup` by themselves. Plex sign-in depends on plex.tv, so a Plex-only
/// install still needs a local administrator from `/setup`.
const COUNT_SIGN_IN_SERVERS: &str = "SELECT COUNT(*) FROM media_servers
     WHERE NOT (kind = 'plex' OR (kind = 'auto' AND COALESCE(detected_product, '') LIKE '%plex%'))";

impl Database {
    /// Returns true once either a local admin account OR a Jellyfin/Ferrofin server has been initialized via `/setup`.
    pub fn has_admin_account(&self) -> Result<bool> {
        self.with_conn(|conn| {
            let admins: i64 =
                conn.query_row("SELECT COUNT(*) FROM admin_accounts", [], |r| r.get(0))?;
            let servers: i64 = conn.query_row(COUNT_SIGN_IN_SERVERS, [], |r| r.get(0))?;
            Ok(admins > 0 || servers > 0)
        })
    }

    /// Creates a local admin account during `/setup`. Fails if setup was already completed.
    pub fn create_initial_admin(&self, username: &str, password: &str) -> Result<String> {
        let clean_user = username.trim();
        if clean_user.is_empty() {
            bail!("Admin username cannot be empty");
        }
        let pw_hash = hash_password(password)?;
        let raw_session = generate_random_token("ocs");
        let token_hash = hash_token(&raw_session);
        let now = Utc::now();
        let expires = now + Duration::days(30);

        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            let existing_admins: i64 =
                tx.query_row("SELECT COUNT(*) FROM admin_accounts", [], |r| r.get(0))?;
            let existing_servers: i64 =
                tx.query_row(COUNT_SIGN_IN_SERVERS, [], |r| r.get(0))?;
            if existing_admins > 0 || existing_servers > 0 {
                bail!("Initial setup has already been completed");
            }
            tx.execute(
                "INSERT INTO admin_accounts (username, password_hash, created_at, last_login_at) VALUES (?1, ?2, ?3, ?3)",
                params![clean_user, pw_hash, now.to_rfc3339()],
            )?;
            let admin_id = tx.last_insert_rowid();
            tx.execute(
                "
                INSERT INTO auth_sessions (
                    token_hash, admin_id, username, role, scoped_user_id, auth_provider, created_at, expires_at
                ) VALUES (?1, ?2, ?3, 'admin', NULL, 'local', ?4, ?5)
                ",
                params![token_hash, admin_id, clean_user, now.to_rfc3339(), expires.to_rfc3339()],
            )?;
            tx.commit()?;
            Ok(raw_session)
        })
    }

    /// Creates a session token after a Jellyfin or Ferrofin server (`/Users/AuthenticateByName`) or
    /// plex.tv confirmed a user. Administrators receive `AuthRole::Admin`; non-admin media users
    /// receive `AuthRole::Viewer` scoped strictly to their own user ID. The account's own ID is stored,
    /// and `validate_session_principal` resolves its unified profile on each request, so linking or
    /// unlinking accounts takes effect on open sessions.
    pub fn create_media_sso_session(
        &self,
        username: &str,
        media_user_id: &str,
        is_admin: bool,
        provider_label: &str,
    ) -> Result<String> {
        let raw_session = generate_random_token("ocs");
        let token_hash = hash_token(&raw_session);
        let now = Utc::now();
        let expires = now + Duration::days(30);
        let role = if is_admin {
            AuthRole::Admin
        } else {
            AuthRole::Viewer
        };

        let scoped_id = (!is_admin).then_some(media_user_id);

        self.with_conn(|conn| {
            conn.execute(
                "
                INSERT INTO auth_sessions (
                    token_hash, admin_id, username, role, scoped_user_id, auth_provider, created_at, expires_at, account_user_id
                ) VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                ",
                params![
                    token_hash,
                    username,
                    role.as_str(),
                    scoped_id,
                    provider_label,
                    now.to_rfc3339(),
                    expires.to_rfc3339(),
                    media_user_id,
                ],
            )?;
            conn.execute(
                "DELETE FROM auth_sessions WHERE expires_at < ?1",
                params![now.to_rfc3339()],
            )?;
            Ok(())
        })?;

        Ok(raw_session)
    }

    pub fn authenticate_local_admin(
        &self,
        username: &str,
        password: &str,
    ) -> Result<Option<String>> {
        let clean = username.trim();
        let row: Option<(i64, String, String)> = self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT id, username, password_hash FROM admin_accounts WHERE LOWER(username) = LOWER(?1)",
                    params![clean],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?)
        })?;

        let Some((admin_id, stored_user, pw_hash)) = row else {
            return Ok(None);
        };
        if !verify_password(password, &pw_hash) {
            return Ok(None);
        }

        let raw_session = generate_random_token("ocs");
        let token_hash = hash_token(&raw_session);
        let now = Utc::now();
        let expires = now + Duration::days(30);

        self.with_conn(|conn| {
            conn.execute(
                "UPDATE admin_accounts SET last_login_at = ?2 WHERE id = ?1",
                params![admin_id, now.to_rfc3339()],
            )?;
            conn.execute(
                "
                INSERT INTO auth_sessions (
                    token_hash, admin_id, username, role, scoped_user_id, auth_provider, created_at, expires_at
                ) VALUES (?1, ?2, ?3, 'admin', NULL, 'local', ?4, ?5)
                ",
                params![
                    token_hash,
                    admin_id,
                    stored_user,
                    now.to_rfc3339(),
                    expires.to_rfc3339()
                ],
            )?;
            conn.execute(
                "DELETE FROM auth_sessions WHERE expires_at < ?1",
                params![now.to_rfc3339()],
            )?;
            Ok(())
        })?;

        Ok(Some(raw_session))
    }

    /// Resolves a session cookie. Sessions are rejected once their account may no longer sign in.
    /// Viewer sessions are also rejected while viewer sign-in is disabled or
    /// when they have no user to be scoped to.
    pub fn validate_session_principal(&self, raw_token: &str) -> Result<Option<AuthPrincipal>> {
        let token_hash = hash_token(raw_token.trim());
        let now = Utc::now();
        let principal = self.with_conn(|conn| {
            let row: Option<(AuthPrincipal, String)> = conn
                .query_row(
                    "
                    SELECT s.username, s.role, COALESCE(u.merged_into, s.scoped_user_id),
                           s.auth_provider, COALESCE(s.account_user_id, s.scoped_user_id), s.expires_at
                    FROM auth_sessions s
                    LEFT JOIN users u ON u.user_id = s.scoped_user_id
                    LEFT JOIN users a ON a.user_id = COALESCE(s.account_user_id, s.scoped_user_id)
                    WHERE s.token_hash = ?1 AND COALESCE(a.sign_in_allowed, 1) = 1
                    ",
                    params![token_hash],
                    |r| {
                        let principal = AuthPrincipal {
                            username: r.get(0)?,
                            role: AuthRole::from_db(&r.get::<_, String>(1)?),
                            scoped_user_id: r.get(2)?,
                            auth_provider: r.get(3)?,
                            account_user_id: r.get(4)?,
                        };
                        Ok((principal, r.get(5)?))
                    },
                )
                .optional()?;
            Ok(row
                .filter(|(_, expires)| parse_dt_opt(expires).is_some_and(|at| at > now))
                .map(|(principal, _)| principal))
        })?;

        if let Some(p) = &principal
            && p.role == AuthRole::Viewer
            && (p
                .scoped_user_id
                .as_deref()
                .is_none_or(|id| id.trim().is_empty())
                || !self.allow_viewer_login()?)
        {
            return Ok(None);
        }
        Ok(principal)
    }

    pub fn revoke_session_token(&self, raw_token: &str) -> Result<()> {
        let token_hash = hash_token(raw_token.trim());
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM auth_sessions WHERE token_hash = ?1",
                params![token_hash],
            )?;
            Ok(())
        })
    }

    /// On unless an administrator has turned it off.
    pub fn allow_viewer_login(&self) -> Result<bool> {
        self.get_setting_bool(SETTING_ALLOW_VIEWER_LOGIN, true)
    }

    pub fn set_allow_viewer_login(&self, allow: bool) -> Result<()> {
        self.set_setting_bool(SETTING_ALLOW_VIEWER_LOGIN, allow)
    }

    pub fn create_api_token(&self, label: &str) -> Result<String> {
        let clean = if label.trim().is_empty() {
            "API Key"
        } else {
            label.trim()
        };
        let raw_key = generate_random_token("ock");
        let prefix = raw_key[..12].to_string();
        let key_hash = hash_token(&raw_key);
        let now = Utc::now().to_rfc3339();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO api_tokens (label, token_prefix, token_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![clean, prefix, key_hash, now],
            )?;
            Ok(raw_key)
        })
    }

    pub fn validate_api_token(&self, raw_key: &str) -> Result<bool> {
        let key_hash = hash_token(raw_key.trim());
        let now = Utc::now().to_rfc3339();
        self.with_conn(|conn| {
            let id: Option<i64> = conn
                .query_row(
                    "SELECT id FROM api_tokens WHERE token_hash = ?1",
                    params![key_hash],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(tid) = id {
                let _ = conn.execute(
                    "UPDATE api_tokens SET last_used_at = ?2 WHERE id = ?1",
                    params![tid, now],
                );
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }

    pub fn list_api_tokens(&self) -> Result<Vec<ApiTokenRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, label, token_prefix, created_at, last_used_at FROM api_tokens ORDER BY id DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ApiTokenRecord {
                    id: r.get(0)?,
                    label: r.get(1)?,
                    token_prefix: r.get(2)?,
                    created_at: r.get(3)?,
                    last_used_at: r.get(4)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn delete_api_token(&self, id: i64) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM api_tokens WHERE id = ?1", params![id])?;
            Ok(())
        })
    }
}

pub fn extract_cookie(headers: &HeaderMap, cookie_name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=')
            && k.trim() == cookie_name
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

pub fn build_session_cookie(token: &str, max_age_secs: i64, secure: bool) -> String {
    let secure_flag = if secure { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax{secure_flag}; Max-Age={max_age_secs}"
    )
}

pub async fn auth_gate_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    if !state.require_auth {
        return next.run(req).await;
    }

    let path = req.uri().path().to_string();
    if path == "/api/v1/health" {
        return next.run(req).await;
    }

    let setup_done = state.db.has_admin_account().unwrap_or(false);
    if !setup_done {
        if path == "/setup" || path == "/setup/media-server" {
            return next.run(req).await;
        }
        if path.starts_with("/api/") {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(serde_json::json!({
                    "error": "setup_required",
                    "message": "Initial administrator setup has not been completed yet. Visit /setup in your browser."
                })),
            )
                .into_response();
        }
        return Redirect::to("/setup").into_response();
    }

    if path == "/setup" || path == "/setup/media-server" {
        return Redirect::to("/").into_response();
    }
    if matches!(
        path.as_str(),
        "/login" | "/login/plex" | "/login/plex/return" | "/logout"
    ) {
        return next.run(req).await;
    }

    // 1. Check session cookie (Admin OR media server Viewer!)
    if let Some(tok) = extract_cookie(req.headers(), SESSION_COOKIE_NAME)
        && let Some(principal) = state.db.validate_session_principal(&tok).ok().flatten()
    {
        if principal.role == AuthRole::Admin {
            req.extensions_mut().insert(principal);
            return next.run(req).await;
        }

        // Scoped Viewer role: their own `/users/{their_id}` profile, plus the history pages,
        // exports and posters, whose handlers restrict every query to the principal's user ID, and
        // `/settings`, which shows them only Appearance.
        let my_uid = principal.scoped_user_id.clone().unwrap_or_default();
        let my_profile_url = format!("/users/{}", url_enc(&my_uid));

        if req.method() == Method::GET {
            if matches!(
                path.as_str(),
                "/history"
                    | "/settings"
                    | "/api/v1/export/history.csv"
                    | "/api/v1/export/history.json"
                    | "/api/v1/poster"
            ) {
                req.extensions_mut().insert(principal);
                return next.run(req).await;
            }
            // Title pages cover every viewer, so title links open the viewer's own sessions instead.
            if path == "/media"
                && let Ok(Query(params)) =
                    Query::<std::collections::HashMap<String, String>>::try_from_uri(req.uri())
                && let Some(title) = params.get("title")
            {
                let mut href = format!("/history?q={}", url_enc(title));
                if let Some(range) = params.get("range") {
                    href.push_str(&format!("&range={}", url_enc(range)));
                }
                return Redirect::to(&href).into_response();
            }
            if let Some(req_uid_enc) = path.strip_prefix("/users/") {
                let req_uid = url_decode_simple(req_uid_enc);
                if req_uid == my_uid {
                    req.extensions_mut().insert(principal);
                    return next.run(req).await;
                }
            }
            if let Some(req_uid_enc) = path.strip_prefix("/api/v1/users/") {
                let req_uid = url_decode_simple(req_uid_enc);
                if req_uid == my_uid {
                    req.extensions_mut().insert(principal);
                    return next.run(req).await;
                }
            }
            if !path.starts_with("/api/") {
                return Redirect::to(&my_profile_url).into_response();
            }
        }

        return (
            StatusCode::FORBIDDEN,
            Html(format!(
                "<h2>Administrator Privileges Required</h2><p>Signed in as viewer. <a href=\"{my_profile_url}\">Return to your data</a></p>"
            )),
        )
            .into_response();
    }

    // 2. Check API key header (`X-Octistat-Key` or `Authorization: Bearer ock_...`)
    if let Some(api_key) = req
        .headers()
        .get("x-octistat-key")
        .or_else(|| req.headers().get("x-statfin-key"))
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            req.headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
        })
        && state.db.validate_api_token(api_key).unwrap_or(false)
    {
        return next.run(req).await;
    }

    if path.starts_with("/api/") {
        (
            StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response()
    } else {
        Redirect::to("/login").into_response()
    }
}
